//! Prototype 8: `winio 0.12` (Async Elm-style Rust over real native OS backends).
//!
//! Backends used automatically per OS:
//! - Linux: real Qt 6 Widgets (`winio-ui-qt` — native on KDE!)
//! - macOS: real Cocoa / AppKit (`winio-ui-app-kit`)
//! - Windows: real Win32 with dark mode (`winio-ui-win32` + `windows-dark-mode`)
//!
//! Honest note on `winio 0.12` gaps demonstrated here:
//! - No native MenuBar yet (coming in `0.13-beta`), no TreeView (uses `ListBox`),
//!   no Splitter, no modal custom Dialog (uses a secondary native `Window`),
//!   and no native context-menu popup widget.

use std::{collections::BTreeSet, thread, time::Duration};

use winio::prelude::*;

const PHOTO_COUNT: usize = 60;
const TILE_W: f64 = 184.0;
const TILE_H: f64 = 182.0;
const TILE_GAP: f64 = 12.0;
const GRID_PAD: f64 = 12.0;

const ALBUMS: [&str; 5] = [
    "▸ 2025 (18)",
    "▾ 2026 (60)",
    "    Visegrád (60)",
    "    Alpok túra (42)",
    "    Ázsia 2026 (95)",
];

const FORMATS: [&str; 4] = ["JPEG", "PNG", "WebP", "TIFF"];

fn hsl_color(h_deg: f64, s: f64, l: f64) -> Color {
    let h = (h_deg % 360.0) / 360.0;
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue2rgb = |mut t: f64| -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    Color::new(
        (hue2rgb(h + 1.0 / 3.0) * 255.0).round() as u8,
        (hue2rgb(h) * 255.0).round() as u8,
        (hue2rgb(h - 1.0 / 3.0) * 255.0).round() as u8,
        255,
    )
}

fn grid_cols(width: f64) -> usize {
    let usable = (width - GRID_PAD * 2.0 + TILE_GAP).max(TILE_W + TILE_GAP);
    (usable / (TILE_W + TILE_GAP)).floor().max(1.0) as usize
}

fn grid_max_scroll(size: Size) -> f64 {
    let cols = grid_cols(size.width);
    let rows = PHOTO_COUNT.div_ceil(cols) as f64;
    let content_h = GRID_PAD * 2.0 + rows * (TILE_H + TILE_GAP) - TILE_GAP;
    (content_h - size.height).max(0.0)
}

fn hit_test_tile(canvas_size: Size, scroll_y: f64, pos: Point) -> Option<usize> {
    let vx = pos.x - GRID_PAD;
    let vy = pos.y + scroll_y - GRID_PAD;
    if vx < 0.0 || vy < 0.0 {
        return None;
    }
    let step_x = TILE_W + TILE_GAP;
    let step_y = TILE_H + TILE_GAP;
    let col = (vx / step_x).floor() as usize;
    let row = (vy / step_y).floor() as usize;
    let in_x = vx % step_x;
    let in_y = vy % step_y;
    if in_x > TILE_W || in_y > TILE_H {
        return None;
    }
    let cols = grid_cols(canvas_size.width);
    if col >= cols {
        return None;
    }
    let idx = row * cols + col;
    (idx < PHOTO_COUNT).then_some(idx)
}

/// Main application model.
///
/// NOTE: On Qt, child widgets must drop BEFORE their parent `Window`, so
/// `export_window` and `window` are placed at the very end of the struct!
struct MainModel {
    // App state
    map_mode: bool,
    developed: bool,
    show_details: bool,
    selected: BTreeSet<usize>,
    mouse_pos: Point,
    scroll_y: f64,
    export_open: bool,
    export_count: usize,
    export_job_id: u64,
    export_running: bool,
    export_dest: String,
    export_format: String,
    // Main window widgets
    breadcrumb_lbl: Child<Label>,
    stats_lbl: Child<Label>,
    grid_btn: Child<Button>,
    map_btn: Child<Button>,
    dev_chk: Child<CheckBox>,
    export_btn: Child<Button>,
    album_list: Child<ListBox>,
    canvas: Child<Canvas>,
    details_lbl: Child<Label>,
    status_lbl: Child<Label>,
    progress: Child<Progress>,
    details_btn: Child<Button>,
    // Export dialog window widgets (dropped before `export_window`)
    exp_intro_lbl: Child<Label>,
    exp_dest_lbl: Child<Label>,
    exp_dest_edit: Child<Edit>,
    exp_prefix_lbl: Child<Label>,
    exp_prefix_edit: Child<Edit>,
    exp_fmt_lbl: Child<Label>,
    exp_fmt_combo: Child<ComboBox>,
    exp_qual_lbl: Child<Label>,
    exp_qual_slider: Child<Slider>,
    exp_qual_val_lbl: Child<Label>,
    exp_dev_chk: Child<CheckBox>,
    exp_resize_chk: Child<CheckBox>,
    exp_cancel_btn: Child<Button>,
    exp_ok_btn: Child<Button>,
    // Parent windows LAST for safe Qt drop order
    export_window: Child<Window>,
    window: Child<Window>,
}

enum MainMessage {
    Noop,
    Redraw,
    Close,
    ShowGrid,
    ShowMap,
    ToggleDeveloped,
    ToggleDetails,
    AlbumSelected,
    CanvasMove(Point),
    CanvasDown(MouseButton),
    CanvasWheel(Vector),
    OpenExportSelected,
    ExportSliderChanged,
    ExportCancel,
    ExportAccept,
    ExportTick {
        job_id: u64,
        done: usize,
        total: usize,
    },
}

impl Component for MainModel {
    type Error = Error;
    type Event = ();
    type Init<'a> = ();
    type Message = MainMessage;

    async fn init(_init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        init! {
            window: Window = (()) => {
                text: "Rekesz Prototype — winio 0.12 (Qt6 / AppKit / Win32)",
                size: Size::new(1040.0, 680.0),
            },
            breadcrumb_lbl: Label = (&window) => {
                text: "Pictures › 2026 › Visegrád",
            },
            stats_lbl: Label = (&window) => {
                text: "60 photos · 2 selected",
            },
            grid_btn: Button = (&window) => {
                text: "Grid",
            },
            map_btn: Button = (&window) => {
                text: "Map",
            },
            dev_chk: CheckBox = (&window) => {
                text: "Developed",
                checked: true,
            },
            export_btn: Button = (&window) => {
                text: "Export…",
            },
            album_list: ListBox = (&window),
            canvas: Canvas = (&window),
            details_lbl: Label = (&window) => {
                text: "Activity Details: No background jobs yet. Trigger Export to test.",
                visible: false,
            },
            status_lbl: Label = (&window) => {
                text: "Ready · 60 photos · 2 selected (scroll wheel to scroll grid, right-click to export)",
            },
            progress: Progress = (&window) => {
                minimum: 0,
                maximum: 100,
                pos: 0,
                visible: false,
            },
            details_btn: Button = (&window) => {
                text: "details ▴",
            },
            // Secondary native OS window for Export settings
            export_window: Window = (()) => {
                text: "Export 2 photos (winio)",
                size: Size::new(520.0, 350.0),
                visible: false,
            },
            exp_intro_lbl: Label = (&export_window) => {
                text: "Native OS secondary window (Qt6 on Linux, AppKit on macOS, Win32 on Windows) — try double-click & Ctrl/Cmd+A/C/V.",
            },
            exp_dest_lbl: Label = (&export_window) => {
                text: "Destination:",
            },
            exp_dest_edit: Edit = (&export_window) => {
                text: "/home/user/Pictures/Rekesz Exports",
            },
            exp_prefix_lbl: Label = (&export_window) => {
                text: "Filename prefix:",
            },
            exp_prefix_edit: Edit = (&export_window) => {
                text: "visegrad",
            },
            exp_fmt_lbl: Label = (&export_window) => {
                text: "Format:",
            },
            exp_fmt_combo: ComboBox = (&export_window) => {
                editable: false,
            },
            exp_qual_lbl: Label = (&export_window) => {
                text: "JPEG Quality:",
            },
            exp_qual_slider: Slider = (&export_window) => {
                orient: Orient::Horizontal,
                minimum: 1,
                maximum: 100,
                pos: 90,
            },
            exp_qual_val_lbl: Label = (&export_window) => {
                text: "90%",
            },
            exp_dev_chk: CheckBox = (&export_window) => {
                text: "Apply develop edits",
                checked: true,
            },
            exp_resize_chk: CheckBox = (&export_window) => {
                text: "Resize to 2048 px long edge",
                checked: false,
            },
            exp_cancel_btn: Button = (&export_window) => {
                text: "Cancel",
            },
            exp_ok_btn: Button = (&export_window) => {
                text: "Export 2",
            },
        }

        album_list.set_items(ALBUMS)?;
        album_list.set_selected(2, true)?;

        exp_fmt_combo.set_items(FORMATS)?;
        exp_fmt_combo.set_selection(0)?;

        window.show()?;

        Ok(Self {
            map_mode: false,
            developed: true,
            show_details: false,
            selected: BTreeSet::from([0, 1]),
            mouse_pos: Point::zero(),
            scroll_y: 0.0,
            export_open: false,
            export_count: 2,
            export_job_id: 0,
            export_running: false,
            export_dest: "/home/user/Pictures/Rekesz Exports".to_owned(),
            export_format: "JPEG".to_owned(),
            breadcrumb_lbl,
            stats_lbl,
            grid_btn,
            map_btn,
            dev_chk,
            export_btn,
            album_list,
            canvas,
            details_lbl,
            status_lbl,
            progress,
            details_btn,
            exp_intro_lbl,
            exp_dest_lbl,
            exp_dest_edit,
            exp_prefix_lbl,
            exp_prefix_edit,
            exp_fmt_lbl,
            exp_fmt_combo,
            exp_qual_lbl,
            exp_qual_slider,
            exp_qual_val_lbl,
            exp_dev_chk,
            exp_resize_chk,
            exp_cancel_btn,
            exp_ok_btn,
            export_window,
            window,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender, default: MainMessage::Noop,
            self.window => {
                WindowEvent::Close => MainMessage::Close,
                WindowEvent::Resize => MainMessage::Redraw,
                WindowEvent::ThemeChanged => MainMessage::Redraw,
            },
            self.export_window => {
                WindowEvent::Close => MainMessage::ExportCancel,
                WindowEvent::Resize => MainMessage::Redraw,
                WindowEvent::ThemeChanged => MainMessage::Redraw,
            },
            self.grid_btn => {
                ButtonEvent::Click => MainMessage::ShowGrid,
            },
            self.map_btn => {
                ButtonEvent::Click => MainMessage::ShowMap,
            },
            self.dev_chk => {
                CheckBoxEvent::Click => MainMessage::ToggleDeveloped,
            },
            self.export_btn => {
                ButtonEvent::Click => MainMessage::OpenExportSelected,
            },
            self.album_list => {
                ListBoxEvent::Select => MainMessage::AlbumSelected,
            },
            self.canvas => {
                CanvasEvent::MouseMove(p) => MainMessage::CanvasMove(p),
                CanvasEvent::MouseDown(b) => MainMessage::CanvasDown(b),
                CanvasEvent::MouseWheel(v) => MainMessage::CanvasWheel(v),
            },
            self.details_btn => {
                ButtonEvent::Click => MainMessage::ToggleDetails,
            },
            self.exp_qual_slider => {
                SliderEvent::Change => MainMessage::ExportSliderChanged,
            },
            self.exp_cancel_btn => {
                ButtonEvent::Click => MainMessage::ExportCancel,
            },
            self.exp_ok_btn => {
                ButtonEvent::Click => MainMessage::ExportAccept,
            },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.window,
            self.export_window,
            self.breadcrumb_lbl,
            self.stats_lbl,
            self.grid_btn,
            self.map_btn,
            self.dev_chk,
            self.export_btn,
            self.album_list,
            self.canvas,
            self.details_lbl,
            self.status_lbl,
            self.progress,
            self.details_btn,
            self.exp_intro_lbl,
            self.exp_dest_lbl,
            self.exp_dest_edit,
            self.exp_prefix_lbl,
            self.exp_prefix_edit,
            self.exp_fmt_lbl,
            self.exp_fmt_combo,
            self.exp_qual_lbl,
            self.exp_qual_slider,
            self.exp_qual_val_lbl,
            self.exp_dev_chk,
            self.exp_resize_chk,
            self.exp_cancel_btn,
            self.exp_ok_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            MainMessage::Noop => Ok(false),
            MainMessage::Redraw => Ok(true),
            MainMessage::Close => {
                sender.output(());
                Ok(false)
            }
            MainMessage::ShowGrid => {
                self.map_mode = false;
                Ok(true)
            }
            MainMessage::ShowMap => {
                self.map_mode = true;
                Ok(true)
            }
            MainMessage::ToggleDeveloped => {
                self.developed = self.dev_chk.is_checked()?;
                Ok(true)
            }
            MainMessage::ToggleDetails => {
                self.show_details = !self.show_details;
                self.details_lbl.set_visible(self.show_details)?;
                self.details_btn
                    .set_text(if self.show_details { "details ▾" } else { "details ▴" })?;
                Ok(true)
            }
            MainMessage::AlbumSelected => {
                for (i, raw) in ALBUMS.iter().enumerate() {
                    if self.album_list.is_selected(i)? {
                        let clean = raw.trim().split(" (").next().unwrap_or(raw.trim());
                        self.breadcrumb_lbl
                            .set_text(format!("Pictures › 2026 › {clean}"))?;
                        self.status_lbl.set_text(format!(
                            "Album: {clean} · {PHOTO_COUNT} photos · {} selected",
                            self.selected.len()
                        ))?;
                        break;
                    }
                }
                Ok(true)
            }
            MainMessage::CanvasMove(p) => {
                self.mouse_pos = p;
                Ok(false)
            }
            MainMessage::CanvasWheel(v) => {
                if !self.map_mode {
                    let size = self.canvas.size()?;
                    let max_s = grid_max_scroll(size);
                    self.scroll_y = (self.scroll_y - v.y * 40.0).clamp(0.0, max_s);
                    return Ok(true);
                }
                Ok(false)
            }
            MainMessage::CanvasDown(btn) => {
                if self.map_mode {
                    return Ok(false);
                }
                let size = self.canvas.size()?;
                let hit = hit_test_tile(size, self.scroll_y, self.mouse_pos);
                match btn {
                    MouseButton::Left => {
                        if let Some(idx) = hit {
                            if !self.selected.remove(&idx) {
                                self.selected.insert(idx);
                            }
                            let n = self.selected.len();
                            self.stats_lbl
                                .set_text(format!("{PHOTO_COUNT} photos · {n} selected"))?;
                            self.status_lbl
                                .set_text(format!("Ready · {PHOTO_COUNT} photos · {n} selected"))?;
                            return Ok(true);
                        }
                        Ok(false)
                    }
                    MouseButton::Right => {
                        let count = if let Some(idx) = hit {
                            if !self.selected.contains(&idx) {
                                self.selected.clear();
                                self.selected.insert(idx);
                            }
                            self.selected.len().max(1)
                        } else {
                            PHOTO_COUNT
                        };
                        let n = self.selected.len();
                        self.stats_lbl
                            .set_text(format!("{PHOTO_COUNT} photos · {n} selected"))?;
                        self.open_export_window(count)?;
                        Ok(true)
                    }
                    _ => Ok(false),
                }
            }
            MainMessage::OpenExportSelected => {
                let count = self.selected.len().max(1);
                self.open_export_window(count)?;
                Ok(true)
            }
            MainMessage::ExportSliderChanged => {
                let v = self.exp_qual_slider.pos()?;
                self.exp_qual_val_lbl.set_text(format!("{v}%"))?;
                Ok(true)
            }
            MainMessage::ExportCancel => {
                self.export_open = false;
                self.export_window.set_visible(false)?;
                Ok(true)
            }
            MainMessage::ExportAccept => {
                self.export_open = false;
                self.export_window.set_visible(false)?;

                let dest = self.exp_dest_edit.text()?;
                let fmt_idx = self.exp_fmt_combo.selection()?.unwrap_or(0);
                let fmt = FORMATS.get(fmt_idx).copied().unwrap_or("JPEG").to_owned();
                let quality = self.exp_qual_slider.pos()?;
                let total = self.export_count.max(1);

                self.export_job_id += 1;
                let job_id = self.export_job_id;
                self.export_running = true;
                self.export_dest = dest.clone();
                self.export_format = fmt.clone();

                let msg = format!("Exporting 0/{total} ({fmt} {quality}%) → {dest}");
                self.status_lbl.set_text(&msg)?;
                self.details_lbl.set_text(format!("Activity Details: {msg}"))?;
                self.progress.set_maximum(total)?;
                self.progress.set_pos(0)?;
                self.progress.set_visible(true)?;

                let bg_sender = sender.clone();
                thread::spawn(move || {
                    for done in 1..=total {
                        thread::sleep(Duration::from_millis(120));
                        bg_sender.post(MainMessage::ExportTick {
                            job_id,
                            done,
                            total,
                        });
                    }
                });
                Ok(true)
            }
            MainMessage::ExportTick {
                job_id,
                done,
                total,
            } => {
                if job_id != self.export_job_id || !self.export_running {
                    return Ok(false);
                }
                if done >= total {
                    self.export_running = false;
                    let msg = format!(
                        "Exported {total} photos to {} ({})",
                        self.export_dest, self.export_format
                    );
                    self.status_lbl.set_text(&msg)?;
                    self.details_lbl.set_text(format!("Activity Details: {msg}"))?;
                    self.progress.set_pos(total)?;
                    self.progress.set_visible(false)?;
                } else {
                    let msg = format!("Exporting {done}/{total}…");
                    self.status_lbl.set_text(&msg)?;
                    self.details_lbl.set_text(format!(
                        "Activity Details: Export job running ({done}/{total}) → {}",
                        self.export_dest
                    ))?;
                    self.progress.set_pos(done)?;
                }
                Ok(true)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        // 1. Layout main window
        let csize = self.window.client_size()?;
        let details_row = if self.show_details { "auto" } else { "0" };
        let row_spec = format!("auto,1*,{details_row},auto");
        {
            let mut header = layout! {
                Grid::from_str("auto,auto,1*,auto,auto,auto,auto", "auto").unwrap(),
                self.breadcrumb_lbl => { column: 0, valign: VAlign::Center, margin: Margin::new(0.0, 12.0, 0.0, 0.0) },
                self.stats_lbl => { column: 1, valign: VAlign::Center },
                self.grid_btn => { column: 3, valign: VAlign::Center, margin: Margin::new(0.0, 6.0, 0.0, 0.0) },
                self.map_btn => { column: 4, valign: VAlign::Center, margin: Margin::new(0.0, 12.0, 0.0, 0.0) },
                self.dev_chk => { column: 5, valign: VAlign::Center, margin: Margin::new(0.0, 12.0, 0.0, 0.0) },
                self.export_btn => { column: 6, valign: VAlign::Center },
            };
            let mut body = layout! {
                Grid::from_str("220,1*", "1*").unwrap(),
                self.album_list => { column: 0, margin: Margin::new(0.0, 6.0, 0.0, 0.0) },
                self.canvas => { column: 1 },
            };
            let mut status = layout! {
                Grid::from_str("1*,auto,auto", "auto").unwrap(),
                self.status_lbl => { column: 0, valign: VAlign::Center, margin: Margin::new(0.0, 10.0, 0.0, 0.0) },
                self.progress => { column: 1, width: 140.0, valign: VAlign::Center, margin: Margin::new(0.0, 10.0, 0.0, 0.0) },
                self.details_btn => { column: 2, valign: VAlign::Center },
            };
            let mut root = layout! {
                Grid::from_str("1*", row_spec).unwrap(),
                header => { row: 0, margin: Margin::new(8.0, 12.0, 8.0, 12.0) },
                body => { row: 1, margin: Margin::new(0.0, 8.0, 0.0, 8.0) },
                self.details_lbl => { row: 2, margin: Margin::new(6.0, 12.0, 6.0, 12.0) },
                status => { row: 3, margin: Margin::new(6.0, 12.0, 8.0, 12.0) },
            };
            let _ = root.set_size(csize);
        }

        // 2. Paint virtualized photo grid or map view on native Canvas
        self.paint_canvas()?;

        // 3. Layout secondary Export window when visible
        if self.export_open {
            let esize = self.export_window.client_size()?;
            let mut qual_row = layout! {
                Grid::from_str("1*,44", "auto").unwrap(),
                self.exp_qual_slider => { column: 0, valign: VAlign::Center, margin: Margin::new(0.0, 8.0, 0.0, 0.0) },
                self.exp_qual_val_lbl => { column: 1, valign: VAlign::Center },
            };
            let mut form = layout! {
                Grid::from_str("120,1*", "auto,auto,auto,auto").unwrap(),
                self.exp_dest_lbl => { column: 0, row: 0, valign: VAlign::Center, margin: Margin::new(4.0, 8.0, 4.0, 0.0) },
                self.exp_dest_edit => { column: 1, row: 0, margin: Margin::new(4.0, 0.0, 4.0, 0.0) },
                self.exp_prefix_lbl => { column: 0, row: 1, valign: VAlign::Center, margin: Margin::new(4.0, 8.0, 4.0, 0.0) },
                self.exp_prefix_edit => { column: 1, row: 1, margin: Margin::new(4.0, 0.0, 4.0, 0.0) },
                self.exp_fmt_lbl => { column: 0, row: 2, valign: VAlign::Center, margin: Margin::new(4.0, 8.0, 4.0, 0.0) },
                self.exp_fmt_combo => { column: 1, row: 2, margin: Margin::new(4.0, 0.0, 4.0, 0.0) },
                self.exp_qual_lbl => { column: 0, row: 3, valign: VAlign::Center, margin: Margin::new(4.0, 8.0, 4.0, 0.0) },
                qual_row => { column: 1, row: 3, margin: Margin::new(4.0, 0.0, 4.0, 0.0) },
            };
            let mut buttons = layout! {
                Grid::from_str("1*,auto,auto", "auto").unwrap(),
                self.exp_cancel_btn => { column: 1, margin: Margin::new(0.0, 8.0, 0.0, 0.0) },
                self.exp_ok_btn => { column: 2 },
            };
            let mut exp_root = layout! {
                Grid::from_str("1*", "auto,auto,auto,auto,1*,auto").unwrap(),
                self.exp_intro_lbl => { row: 0, margin: Margin::new(14.0, 16.0, 10.0, 16.0) },
                form => { row: 1, margin: Margin::new(0.0, 16.0, 8.0, 16.0) },
                self.exp_dev_chk => { row: 2, margin: Margin::new(4.0, 16.0, 4.0, 16.0) },
                self.exp_resize_chk => { row: 3, margin: Margin::new(4.0, 16.0, 4.0, 16.0) },
                buttons => { row: 5, margin: Margin::new(8.0, 16.0, 14.0, 16.0) },
            };
            let _ = exp_root.set_size(esize);
        }

        Ok(())
    }

    fn render_children(&mut self) -> Result<()> {
        self.window.render()?;
        if self.export_open {
            self.export_window.render()?;
        }
        Ok(())
    }
}

impl MainModel {
    fn open_export_window(&mut self, count: usize) -> Result<()> {
        self.export_count = count.max(1);
        self.export_open = true;
        self.export_window
            .set_text(format!("Export {} photos (winio)", self.export_count))?;
        self.exp_ok_btn
            .set_text(format!("Export {}", self.export_count))?;
        self.export_window.set_visible(true)?;
        Ok(())
    }

    fn paint_canvas(&mut self) -> Result<()> {
        let size = self.canvas.size()?;
        if size.width < 2.0 || size.height < 2.0 {
            return Ok(());
        }
        let max_s = grid_max_scroll(size);
        if self.scroll_y > max_s {
            self.scroll_y = max_s;
        }

        let mut ctx = self.canvas.context()?;
        let full = Rect::new(Point::zero(), size);

        if self.map_mode {
            ctx.fill_rect(SolidColorBrush::new(Color::new(22, 34, 48, 255)), full)?;
            let grid_pen = BrushPen::new(SolidColorBrush::new(Color::new(46, 62, 82, 255)), 1.0);
            let mut x = 0.0;
            while x < size.width {
                ctx.draw_line(
                    grid_pen.clone(),
                    Point::new(x, 0.0),
                    Point::new(x, size.height),
                )?;
                x += 40.0;
            }
            let mut y = 0.0;
            while y < size.height {
                ctx.draw_line(
                    grid_pen.clone(),
                    Point::new(0.0, y),
                    Point::new(size.width, y),
                )?;
                y += 40.0;
            }
            let cx = size.width / 2.0;
            let cy = size.height / 2.0;
            ctx.fill_ellipse(
                SolidColorBrush::new(Color::new(54, 108, 72, 255)),
                Rect::new(Point::new(cx - 90.0, cy - 90.0), Size::new(180.0, 180.0)),
            )?;
            let font = DrawingFont::builder().size(13.0).build();
            ctx.draw_str(
                SolidColorBrush::new(Color::new(238, 242, 248, 255)),
                font,
                Point::new(20.0, 20.0),
                "Map View (winio native 2D Canvas / WgpuCanvas)",
            )?;
            ctx.close()?;
            return Ok(());
        }

        // Virtualized thumbnail grid
        ctx.fill_rect(SolidColorBrush::new(Color::new(11, 13, 16, 255)), full)?;

        let cols = grid_cols(size.width);
        let step_x = TILE_W + TILE_GAP;
        let step_y = TILE_H + TILE_GAP;
        let total_rows = PHOTO_COUNT.div_ceil(cols);
        let first_row = ((self.scroll_y - GRID_PAD).max(0.0) / step_y).floor() as usize;
        let last_row =
            (((self.scroll_y + size.height - GRID_PAD).max(0.0) / step_y).floor() as usize) + 1;

        let name_font = DrawingFont::builder().size(11.0).build();
        let badge_font = DrawingFont::builder().size(10.0).bold(true).build();

        for row in first_row..=last_row.min(total_rows.saturating_sub(1)) {
            for col in 0..cols {
                let idx = row * cols + col;
                if idx >= PHOTO_COUNT {
                    break;
                }
                let x = GRID_PAD + (col as f64) * step_x;
                let y = GRID_PAD + (row as f64) * step_y - self.scroll_y;
                let sel = self.selected.contains(&idx);

                let card_rect = Rect::new(Point::new(x, y), Size::new(TILE_W, TILE_H));
                let card_bg = if sel {
                    Color::new(36, 48, 69, 255)
                } else {
                    Color::new(23, 27, 34, 255)
                };
                let border_col = if sel {
                    Color::new(79, 124, 217, 255)
                } else {
                    Color::new(44, 51, 64, 255)
                };
                ctx.fill_round_rect(SolidColorBrush::new(card_bg), card_rect, Size::new(6.0, 6.0))?;
                ctx.draw_round_rect(
                    BrushPen::new(SolidColorBrush::new(border_col), if sel { 2.0 } else { 1.0 }),
                    card_rect,
                    Size::new(6.0, 6.0),
                )?;

                // Synthetic thumbnail gradient
                let h1 = ((idx * 37) % 360) as f64;
                let h2 = ((idx * 37 + 90) % 360) as f64;
                let grad = LinearGradientBrush::new(
                    [
                        GradientStop::new(hsl_color(h1, 0.55, 0.36), 0.0),
                        GradientStop::new(hsl_color(h2, 0.45, 0.22), 1.0),
                    ],
                    RelativePoint::new(0.0, 0.0),
                    RelativePoint::new(0.0, 1.0),
                );
                ctx.fill_round_rect(
                    grad,
                    Rect::new(
                        Point::new(x + 8.0, y + 8.0),
                        Size::new(TILE_W - 16.0, TILE_H - 36.0),
                    ),
                    Size::new(4.0, 4.0),
                )?;

                ctx.draw_str(
                    SolidColorBrush::new(Color::new(205, 211, 220, 255)),
                    name_font.clone(),
                    Point::new(x + 9.0, y + TILE_H - 22.0),
                    format!("IMG_{:04}.CR3", 1400 + idx),
                )?;

                if self.developed && idx % 3 == 0 {
                    let badge_rect = Rect::new(
                        Point::new(x + TILE_W - 26.0, y + TILE_H - 23.0),
                        Size::new(18.0, 16.0),
                    );
                    ctx.fill_round_rect(
                        SolidColorBrush::new(Color::new(44, 74, 124, 255)),
                        badge_rect,
                        Size::new(3.0, 3.0),
                    )?;
                    ctx.draw_str(
                        SolidColorBrush::new(Color::new(238, 242, 248, 255)),
                        badge_font.clone(),
                        Point::new(x + TILE_W - 21.0, y + TILE_H - 22.0),
                        "D",
                    )?;
                }
            }
        }

        // Scroll thumb indicator
        if max_s > 0.0 {
            let content_h = max_s + size.height;
            let thumb_h = ((size.height / content_h) * size.height).max(28.0);
            let thumb_y = (self.scroll_y / max_s) * (size.height - thumb_h);
            ctx.fill_round_rect(
                SolidColorBrush::new(Color::new(120, 132, 150, 160)),
                Rect::new(
                    Point::new(size.width - 8.0, thumb_y + 2.0),
                    Size::new(5.0, (thumb_h - 4.0).max(16.0)),
                ),
                Size::new(2.5, 2.5),
            )?;
        }

        ctx.close()?;
        Ok(())
    }
}

fn main() -> Result<()> {
    App::builder()
        .name("com.rekesz.proto.winio")
        .build()?
        .block_on(MainModel::run_until_event(()))
}
