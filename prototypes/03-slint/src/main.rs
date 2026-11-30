//! Prototype 3: Slint 1.19 (with native Qt QStyle on Linux/KDE, Fluent on
//! Windows, Cupertino on macOS).

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, time::Duration};

use slint::{Image, Model as _, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};

slint::include_modules!();

const FORMATS: [&str; 4] = ["JPEG", "PNG", "WebP", "TIFF"];

fn make_photo_image(index: usize) -> Image {
    let (w, h) = (160_u32, 120_u32);
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let hue = (index * 37) % 256;
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 220 / w) as usize + hue / 3).min(255) as u8;
            let g = ((y * 200 / h) as usize + (255 - hue) / 3).min(255) as u8;
            let b = (80 + (hue * 2 / 3)).min(255) as u8;
            buf.make_mut_slice()[(y * w + x) as usize] = Rgba8Pixel::new(r, g, b, 255);
        }
    }
    Image::from_rgba8(buf)
}

fn make_map_image() -> Image {
    let (w, h) = (640_u32, 400_u32);
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let grid = x % 40 == 0 || y % 40 == 0;
            let (r, g, b) = if grid {
                (46, 62, 82)
            } else if ((x as i32 - 320).pow(2) + (y as i32 - 200).pow(2)) < 90_i32.pow(2) {
                (54, 108, 72)
            } else {
                (22, 34, 48)
            };
            buf.make_mut_slice()[(y * w + x) as usize] = Rgba8Pixel::new(r, g, b, 255);
        }
    }
    Image::from_rgba8(buf)
}

fn build_rows(photos: &[PhotoItem]) -> ModelRc<PhotoRow> {
    let blank = PhotoItem {
        index: -1,
        name: "".into(),
        image: Image::default(),
        selected: false,
        developed: false,
    };
    let rows: Vec<PhotoRow> = photos
        .chunks(4)
        .map(|chunk| PhotoRow {
            c0: chunk.first().cloned().unwrap_or_else(|| blank.clone()),
            has0: !chunk.is_empty(),
            c1: chunk.get(1).cloned().unwrap_or_else(|| blank.clone()),
            has1: chunk.len() > 1,
            c2: chunk.get(2).cloned().unwrap_or_else(|| blank.clone()),
            has2: chunk.len() > 2,
            c3: chunk.get(3).cloned().unwrap_or_else(|| blank.clone()),
            has3: chunk.len() > 3,
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    ui.set_map_image(make_map_image());

    let albums_data = vec![
        AlbumItem { name: "▸ 2025".into(), depth: 0, count: 18, selected: false },
        AlbumItem { name: "▾ 2026".into(), depth: 0, count: 60, selected: false },
        AlbumItem { name: "Visegrád".into(), depth: 1, count: 60, selected: true },
        AlbumItem { name: "Alpok túra".into(), depth: 1, count: 42, selected: false },
        AlbumItem { name: "Ázsia 2026".into(), depth: 1, count: 95, selected: false },
    ];
    let albums_model = Rc::new(VecModel::from(albums_data));
    ui.set_albums(ModelRc::from(albums_model.clone()));

    let selected = Rc::new(RefCell::new(BTreeSet::from([0_usize, 1])));
    let anchor = Rc::new(RefCell::new(Some(0_usize)));
    let photos = Rc::new(RefCell::new(
        (0..60_usize)
            .map(|i| PhotoItem {
                index: i as i32,
                name: format!("IMG_{:04}.CR3", 1400 + i).into(),
                image: make_photo_image(i),
                selected: i < 2,
                developed: i % 3 == 0,
            })
            .collect::<Vec<_>>(),
    ));
    ui.set_photo_rows(build_rows(&photos.borrow()));

    // Album selection
    {
        let ui_weak = ui.as_weak();
        let albums_model = albums_model.clone();
        ui.on_select_album(move |idx| {
            let idx = idx as usize;
            for i in 0..albums_model.row_count() {
                if let Some(mut item) = albums_model.row_data(i) {
                    item.selected = i == idx;
                    if i == idx
                        && let Some(ui) = ui_weak.upgrade()
                    {
                        ui.set_current_album(item.name.clone());
                    }
                    albums_model.set_row_data(i, item);
                }
            }
        });
    }

    // Photo click (with Shift / Ctrl multi-selection)
    {
        let ui_weak = ui.as_weak();
        let photos = photos.clone();
        let selected = selected.clone();
        let anchor = anchor.clone();
        ui.on_click_photo(move |idx, shift, ctrl| {
            let idx = idx as usize;
            let mut sel = selected.borrow_mut();
            let mut anc = anchor.borrow_mut();
            if shift && let Some(a) = *anc {
                let (lo, hi) = if a <= idx { (a, idx) } else { (idx, a) };
                *sel = (lo..=hi).collect();
            } else if ctrl {
                if !sel.remove(&idx) {
                    sel.insert(idx);
                }
                *anc = Some(idx);
            } else {
                sel.clear();
                sel.insert(idx);
                *anc = Some(idx);
            }
            let mut list = photos.borrow_mut();
            for (i, item) in list.iter_mut().enumerate() {
                item.selected = sel.contains(&i);
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_selected_count(sel.len() as i32);
                ui.set_photo_rows(build_rows(&list));
            }
        });
    }

    // Right-click preserves multi-selection if tile is already selected
    {
        let ui_weak = ui.as_weak();
        let photos = photos.clone();
        let selected = selected.clone();
        let anchor = anchor.clone();
        ui.on_right_click_photo(move |idx| {
            let idx = idx as usize;
            let mut sel = selected.borrow_mut();
            if !sel.contains(&idx) {
                sel.clear();
                sel.insert(idx);
                *anchor.borrow_mut() = Some(idx);
                let mut list = photos.borrow_mut();
                for (i, item) in list.iter_mut().enumerate() {
                    item.selected = sel.contains(&i);
                }
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_selected_count(sel.len() as i32);
                    ui.set_photo_rows(build_rows(&list));
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_open_export_selected(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let n = ui.get_selected_count().max(1);
                ui.set_export_count(n);
                ui.set_show_export(true);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_open_export_all(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_export_count(ui.get_photo_count());
                ui.set_show_export(true);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_copy_path(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_text("Copied path to clipboard".into());
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let timer = Rc::new(Timer::default());
        ui.on_start_export(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let total = ui.get_export_count().max(1);
            let dest = ui.get_export_dest().to_string();
            let fmt = FORMATS
                .get(ui.get_export_format_index() as usize)
                .copied()
                .unwrap_or("JPEG");
            ui.set_show_export(false);
            ui.set_export_running(true);
            ui.set_export_progress(0.0);
            let done = Rc::new(RefCell::new(0_i32));
            let ui_weak_tick = ui_weak.clone();
            let timer_stop = timer.clone();
            timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
                let Some(ui) = ui_weak_tick.upgrade() else {
                    timer_stop.stop();
                    return;
                };
                let mut d = done.borrow_mut();
                *d += 1;
                ui.set_export_progress(*d as f32 / total as f32);
                if *d >= total {
                    timer_stop.stop();
                    ui.set_export_running(false);
                    ui.set_status_text(
                        format!("Exported {total} photos to {dest} ({fmt})").into(),
                    );
                } else {
                    ui.set_status_text(format!("Exporting… {}/{total} photos", *d).into());
                }
            });
        });
    }
    ui.on_quit_app(|| {
        let _ = slint::quit_event_loop();
    });

    ui.run()
}
