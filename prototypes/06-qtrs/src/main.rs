//! Prototype 6: `qtrs 0.5.9` (Pure Rust builder API over native Qt 6 Widgets).
//!
//! No QML, no `.ui` files, no `build.rs` in the app crate — everything is real
//! Qt 6 Widgets (`QMainWindow`, `QMenuBar`, `QFrame`, `QSplitter`,
//! `QTreeWidget`, `QScrollArea`, `QDialog`, `QFormLayout`, `QLineEdit`,
//! `QComboBox`, `QSlider`, `QCheckBox`, `QStatusBar`, `QProgressBar`, `QTimer`).

use std::{
    cell::RefCell,
    collections::BTreeSet,
    rc::Rc,
};

use qtrs::prelude::*;

const PHOTO_COUNT: usize = 60;

/// Thin adapter so widgets held in `Rc<RefCell<T>>` (for callback updates) can
/// also be added to `qtrs` layouts while keeping one shared owner.
struct Shared<T: AsWidget>(Rc<RefCell<T>>);

impl<T: AsWidget> AsWidget for Shared<T> {
    fn widget_ptr(&self) -> *mut qtrs::ffi::QWidget {
        self.0.borrow().widget_ptr()
    }

    fn set_has_parent(&mut self) {
        self.0.borrow_mut().set_has_parent();
    }
}

struct AppState {
    current_album: String,
    developed: bool,
    selected: BTreeSet<usize>,
    show_details: bool,
    // Export settings remembered across dialog runs
    dest_path: String,
    prefix: String,
    format_index: i32,
    quality: i32,
    apply_develop: bool,
    resize_enabled: bool,
    // Simulated background export job
    export_running: bool,
    export_done: i32,
    export_total: i32,
    last_summary: String,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            current_album: "Visegrád".to_owned(),
            developed: true,
            selected: BTreeSet::from([0, 1]),
            show_details: false,
            dest_path: "/home/user/Pictures/Rekesz Exports".to_owned(),
            prefix: "visegrad".to_owned(),
            format_index: 0,
            quality: 90,
            apply_develop: true,
            resize_enabled: false,
            export_running: false,
            export_done: 0,
            export_total: 0,
            last_summary: "No background jobs yet. Trigger Export to test.".to_owned(),
        }
    }
}

fn tile_label(index: usize, developed: bool) -> String {
    if developed && index % 3 == 0 {
        format!("IMG_{:04}.CR3   [D]", 1400 + index)
    } else {
        format!("IMG_{:04}.CR3", 1400 + index)
    }
}

fn tile_stylesheet(index: usize, selected: bool) -> String {
    let hue1 = (index * 37) % 360;
    let hue2 = (hue1 + 90) % 360;
    let border = if selected {
        "2px solid #4f7cd9"
    } else {
        "1px solid #2c3340"
    };
    let bg_bottom = if selected { "#243045" } else { "#171b22" };
    format!(
        "QPushButton {{ \
            text-align: bottom left; \
            padding: 8px; \
            color: #eef2f8; \
            font-size: 11px; \
            border: {border}; \
            border-radius: 6px; \
            background: qlineargradient(x1:0, y1:0, x2:0, y2:1, \
                stop:0 hsl({hue1}, 55%, 34%), \
                stop:0.74 hsl({hue2}, 45%, 22%), \
                stop:0.75 {bg_bottom}, \
                stop:1 {bg_bottom}); \
        }} \
        QPushButton:hover {{ \
            border: 2px solid #6b93e6; \
        }}"
    )
}

fn set_widget_css(w: &dyn AsWidget, css: &str) {
    let c_css = std::ffi::CString::new(css).unwrap_or_default();
    let s = c_css.to_string_lossy();
    cxx::let_cxx_string!(q_css = s.as_ref());
    unsafe {
        qtrs::ffi::QWidget_setStyleSheet(w.widget_ptr(), &q_css);
    }
}

fn set_widget_visible(w: &dyn AsWidget, visible: bool) {
    unsafe {
        qtrs::ffi::QWidget_setVisible(w.widget_ptr(), visible);
    }
}

fn open_export_dialog(
    parent_win: &MainWindow,
    count: usize,
    state: &Rc<RefCell<AppState>>,
    status_label: &Rc<RefCell<Label>>,
    details_body: &Rc<RefCell<Label>>,
    progress_bar: &Rc<RefCell<ProgressBar>>,
    export_timer: &Rc<Timer>,
) {
    let count = count.max(1);
    let snapshot = {
        let s = state.borrow();
        (
            s.dest_path.clone(),
            s.prefix.clone(),
            s.format_index,
            s.quality,
            s.apply_develop,
            s.resize_enabled,
        )
    };

    // Note: qtrs::Dialog::build drops its temporary empty layout when returning,
    // so we attach our own VBoxLayout::with_parent(&*dlg) that stays alive for
    // the entire modal dlg.exec() call.
    let dlg = Rc::new(
        Dialog::new()
            .parent(parent_win)
            .title(format!("Export {count} photos (qtrs)"))
            .modal(true)
            .size(520, 340)
            .build(|_| {}),
    );
    let mut dlg_vbox = VBoxLayout::with_parent(&*dlg);
    dlg_vbox.set_contents_margins(18, 16, 18, 16);
    dlg_vbox.set_spacing(12);

    let intro = Label::new(
        "Native modal QDialog (Qt 6 Widgets) — try double-click, drag-select, Ctrl/Cmd+A/C/V, and Tab.",
    )
    .parent(&*dlg)
    .build();
    dlg_vbox.add(intro);

    // Two-column FormLayout inside a host widget
    let form_host = Widget::new().parent(&*dlg).build();
    let mut form = FormLayout::with_parent(&form_host);
    form.set_spacing(10);

    let dest_edit = Rc::new(RefCell::new(
        LineEdit::new(snapshot.0).parent(&form_host).build(),
    ));
    let prefix_edit = Rc::new(RefCell::new(
        LineEdit::new(snapshot.1).parent(&form_host).build(),
    ));
    let format_combo = Rc::new(RefCell::new(
        ComboBox::new()
            .items(&["JPEG", "PNG", "WebP", "TIFF"])
            .parent(&form_host)
            .build(),
    ));
    format_combo.borrow().set_current_index(snapshot.2);

    let qual_row_host = Widget::new().parent(&form_host).build();
    let mut qual_row = HBoxLayout::with_parent(&qual_row_host);
    qual_row.set_contents_margins(0, 0, 0, 0);
    qual_row.set_spacing(8);

    let qual_label = Rc::new(RefCell::new(
        Label::new(format!("{}%", snapshot.3))
            .parent(&qual_row_host)
            .build(),
    ));
    qual_label.borrow().set_fixed_width(42);

    let qual_label_for_slider = Rc::clone(&qual_label);
    let qual_slider = Rc::new(RefCell::new(
        Slider::horizontal()
            .range(1, 100)
            .parent(&qual_row_host)
            .on_value_changed(move |v| {
                qual_label_for_slider.borrow_mut().set_text(format!("{v}%"));
            })
            .build(),
    ));
    qual_slider.borrow().set_value(snapshot.3);

    qual_row.add(Shared(Rc::clone(&qual_slider)));
    qual_row.add(Shared(Rc::clone(&qual_label)));

    form.add_row("Destination:", Shared(Rc::clone(&dest_edit)));
    form.add_row("Filename prefix:", Shared(Rc::clone(&prefix_edit)));
    form.add_row("Format:", Shared(Rc::clone(&format_combo)));
    form.add_row("JPEG Quality:", qual_row_host);

    dlg_vbox.add(form_host);

    let apply_dev_cb = Rc::new(RefCell::new(
        CheckBox::new("Apply develop edits")
            .checked(snapshot.4)
            .parent(&*dlg)
            .build(),
    ));
    let resize_cb = Rc::new(RefCell::new(
        CheckBox::new("Resize to 2048 px long edge")
            .checked(snapshot.5)
            .parent(&*dlg)
            .build(),
    ));
    dlg_vbox.add(Shared(Rc::clone(&apply_dev_cb)));
    dlg_vbox.add(Shared(Rc::clone(&resize_cb)));

    // Action buttons row
    let accepted = Rc::new(RefCell::new(false));
    let btn_row_host = Widget::new().parent(&*dlg).build();
    let mut btn_row = HBoxLayout::with_parent(&btn_row_host);
    btn_row.set_contents_margins(0, 8, 0, 0);
    btn_row.set_spacing(8);
    btn_row.add_spacer(Spacer::horizontal_expanding());

    let dlg_cancel = Rc::clone(&dlg);
    let cancel_btn = PushButton::new("Cancel")
        .parent(&btn_row_host)
        .on_clicked(move || {
            dlg_cancel.reject();
        })
        .build();

    let dlg_ok = Rc::clone(&dlg);
    let accepted_ok = Rc::clone(&accepted);
    let ok_btn = PushButton::new(format!("Export {count}"))
        .default(true)
        .parent(&btn_row_host)
        .on_clicked(move || {
            *accepted_ok.borrow_mut() = true;
            dlg_ok.accept();
        })
        .build();

    btn_row.add(cancel_btn);
    btn_row.add(ok_btn);
    dlg_vbox.add(btn_row_host);

    // Block modally until Cancel / Export / Escape / window close.
    dlg.exec();

    if *accepted.borrow() {
        dest_edit.borrow_mut().refresh_text();
        prefix_edit.borrow_mut().refresh_text();
        let dest = dest_edit.borrow().text().to_owned();
        let prefix = prefix_edit.borrow().text().to_owned();
        let format_text = format_combo.borrow().current_text();
        let format_index = match format_text.as_str() {
            "PNG" => 1,
            "WebP" => 2,
            "TIFF" => 3,
            _ => 0,
        };
        let quality = qual_slider.borrow().value();
        let apply_develop = apply_dev_cb.borrow().is_checked();
        let resize_enabled = resize_cb.borrow().is_checked();

        let total = count as i32;
        let msg = format!("Exporting 0/{total} ({format_text} {quality}%) → {dest}");
        {
            let mut s = state.borrow_mut();
            s.dest_path = dest;
            s.prefix = prefix;
            s.format_index = format_index;
            s.quality = quality;
            s.apply_develop = apply_develop;
            s.resize_enabled = resize_enabled;
            s.export_running = true;
            s.export_done = 0;
            s.export_total = total;
            s.last_summary = msg.clone();
        }

        status_label.borrow_mut().set_text(msg.clone());
        details_body.borrow_mut().set_text(msg);
        {
            let pb = progress_bar.borrow();
            pb.set_range(0, total);
            pb.set_value(0);
            set_widget_visible(&*pb, true);
        }
        export_timer.start(120);
    }

    // Drop layouts in safe reverse order before `dlg` drops.
    drop(btn_row);
    drop(qual_row);
    drop(form);
    drop(dlg_vbox);
}

fn main() {
    let app = Application::new();
    let state = Rc::new(RefCell::new(AppState::default()));

    let window = Rc::new(
        MainWindow::new()
            .window_title("Rekesz Prototype — Qt 6 Widgets (qtrs 0.5)")
            .size(1040, 680)
            .build(),
    );

    // Central container: header bar + 1px divider + horizontal splitter + inline non-modal details drawer
    let central = Widget::new().parent(&*window).build();
    let mut central_vbox = VBoxLayout::with_parent(&central);
    central_vbox.set_contents_margins(0, 0, 0, 0);
    central_vbox.set_spacing(0);

    // Header bar (matching prototypes 1–5: breadcrumb/stats left, controls right)
    let header_bar = Frame::new()
        .set_frame_shape(qtrs::frame::NO_FRAME)
        .parent(&central)
        .build();
    header_bar.set_fixed_height(44);
    let mut header_hbox = HBoxLayout::with_parent(&header_bar);
    header_hbox.set_contents_margins(12, 6, 12, 6);
    header_hbox.set_spacing(10);

    let breadcrumb_label = Rc::new(RefCell::new(
        Label::new("Pictures › 2026 › Visegrád")
            .parent(&header_bar)
            .build(),
    ));
    set_widget_css(&*breadcrumb_label.borrow(), "font-weight: 600;");

    let stats_label = Rc::new(RefCell::new(
        Label::new("60 photos · 2 selected")
            .parent(&header_bar)
            .build(),
    ));
    set_widget_css(&*stats_label.borrow(), "color: palette(placeholder-text);");

    let header_divider = Frame::new()
        .set_frame_shape(qtrs::frame::H_LINE)
        .set_frame_shadow(qtrs::frame::SUNKEN)
        .parent(&central)
        .build();

    // Non-modal inline Activity Details panel docked directly above the status bar
    let details_panel = Rc::new(RefCell::new(
        Frame::new()
            .set_frame_shape(qtrs::frame::STYLED_PANEL)
            .set_frame_shadow(qtrs::frame::RAISED)
            .parent(&central)
            .build(),
    ));
    set_widget_visible(&*details_panel.borrow(), false);
    let mut details_vbox = VBoxLayout::with_parent(&*details_panel.borrow());
    details_vbox.set_contents_margins(14, 10, 14, 10);
    details_vbox.set_spacing(4);

    let details_hdr_row = Widget::new().parent(&*details_panel.borrow()).build();
    let mut details_hdr_hbox = HBoxLayout::with_parent(&details_hdr_row);
    details_hdr_hbox.set_contents_margins(0, 0, 0, 0);
    details_hdr_hbox.set_spacing(8);

    let details_title = Label::new("Activity Details")
        .parent(&details_hdr_row)
        .build();
    set_widget_css(&details_title, "font-weight: 600;");

    let details_body = Rc::new(RefCell::new(
        Label::new("No background jobs yet. Trigger Export to test.")
            .parent(&*details_panel.borrow())
            .build(),
    ));

    // Status bar widgets
    let status_bar = StatusBar::new().parent(&*window).build();
    let status_label = Rc::new(RefCell::new(
        Label::new("Ready · 60 photos · 2 selected")
            .parent(&status_bar)
            .build(),
    ));
    let progress_bar = Rc::new(RefCell::new(
        ProgressBar::new()
            .range(0, 100)
            .value(0)
            .parent(&status_bar)
            .build(),
    ));
    progress_bar.borrow().set_fixed_width(140);
    set_widget_visible(&*progress_bar.borrow(), false);

    let details_btn = Rc::new(RefCell::new(
        PushButton::new("details ▴")
            .flat(true)
            .parent(&status_bar)
            .build(),
    ));

    // Helper closure factory to toggle the non-modal details drawer cleanly
    let toggle_details = {
        let st = Rc::clone(&state);
        let panel = Rc::clone(&details_panel);
        let btn = Rc::clone(&details_btn);
        Rc::new(move || {
            let show = {
                let mut s = st.borrow_mut();
                s.show_details = !s.show_details;
                s.show_details
            };
            set_widget_visible(&*panel.borrow(), show);
            btn.borrow_mut()
                .set_text(if show { "details ▾" } else { "details ▴" });
        })
    };

    {
        let toggle = Rc::clone(&toggle_details);
        details_btn.borrow_mut().connect_clicked(move || toggle());
    }

    let details_close_btn = PushButton::new("×")
        .flat(true)
        .parent(&details_hdr_row)
        .on_clicked({
            let toggle = Rc::clone(&toggle_details);
            move || toggle()
        })
        .build();
    details_close_btn.set_fixed_width(24);

    details_hdr_hbox.add(details_title);
    details_hdr_hbox.add_spacer(Spacer::horizontal_expanding());
    details_hdr_hbox.add(details_close_btn);
    details_vbox.add(details_hdr_row);
    details_vbox.add(Shared(Rc::clone(&details_body)));

    status_bar.add_widget(&*status_label.borrow());
    status_bar.add_permanent_widget(&*progress_bar.borrow());
    status_bar.add_permanent_widget(&*details_btn.borrow());
    window.set_status_bar(&status_bar);

    // Background export simulation timer (stopped until an export begins)
    let timer_state = Rc::clone(&state);
    let timer_status = Rc::clone(&status_label);
    let timer_details = Rc::clone(&details_body);
    let timer_pb = Rc::clone(&progress_bar);
    let export_timer = Rc::new(
        Timer::new(120)
            .on_timeout(move || {
                let mut s = timer_state.borrow_mut();
                if !s.export_running {
                    return;
                }
                s.export_done += 1;
                let done = s.export_done;
                let total = s.export_total.max(1);
                if done >= total {
                    s.export_running = false;
                    let fmt = match s.format_index {
                        1 => "PNG",
                        2 => "WebP",
                        3 => "TIFF",
                        _ => "JPEG",
                    };
                    let msg = format!("Exported {total} photos to {} ({fmt})", s.dest_path);
                    s.last_summary = msg.clone();
                    timer_status.borrow_mut().set_text(msg.clone());
                    timer_details.borrow_mut().set_text(msg);
                    let pb = timer_pb.borrow();
                    pb.set_value(total);
                    set_widget_visible(&*pb, false);
                } else {
                    let msg = format!("Exporting {done}/{total}…");
                    s.last_summary = msg.clone();
                    timer_status.borrow_mut().set_text(msg.clone());
                    timer_details
                        .borrow_mut()
                        .set_text(format!("Export job running: {done}/{total} photos to {}", s.dest_path));
                    timer_pb.borrow().set_value(done);
                }
            })
            .build(),
    );
    export_timer.stop();

    // Central horizontal splitter
    let mut splitter = Splitter::new(qtrs::splitter::HORIZONTAL)
        .parent(&central)
        .build();

    // Left: album tree sidebar
    let tree_state = Rc::clone(&state);
    let tree_breadcrumb = Rc::clone(&breadcrumb_label);
    let tree_status = Rc::clone(&status_label);
    let album_tree = TreeWidget::new()
        .parent(&splitter)
        .on_item_clicked(move |text| {
            let clean = text.trim().split(" (").next().unwrap_or(text.trim()).to_owned();
            tree_state.borrow_mut().current_album = clean.clone();
            tree_breadcrumb
                .borrow_mut()
                .set_text(format!("Pictures › 2026 › {clean}"));
            let sel = tree_state.borrow().selected.len();
            tree_status
                .borrow_mut()
                .set_text(format!("Album: {clean} · {PHOTO_COUNT} photos · {sel} selected"));
        })
        .build();
    album_tree.set_header_label("Albums");
    for entry in [
        "▸ 2025 (18)",
        "▾ 2026 (60)",
        "    Visegrád (60)",
        "    Alpok túra (42)",
        "    Ázsia 2026 (95)",
    ] {
        album_tree.add_top_level_item(entry);
    }
    album_tree.set_current_item("    Visegrád (60)");

    // Right: stacked Grid / Map workspace
    let workspace = Rc::new(RefCell::new(StackedWidget::new().parent(&splitter).build()));

    // Page 0: ScrollArea + 4-column GridLayout of 60 selectable photo tiles
    let scroll = ScrollArea::new()
        .set_widget_resizable(true)
        .parent(&*workspace.borrow())
        .build();
    let grid_host = Widget::new().parent(&scroll).build();
    grid_host.set_style_sheet("background-color: #0b0d10;");
    let mut grid = GridLayout::with_parent(&grid_host);

    let tile_buttons: Rc<RefCell<Vec<Rc<RefCell<PushButton>>>>> = Rc::new(RefCell::new(Vec::new()));
    for i in 0..PHOTO_COUNT {
        let selected = state.borrow().selected.contains(&i);
        let btn = Rc::new(RefCell::new(
            PushButton::new(tile_label(i, true))
                .parent(&grid_host)
                .build(),
        ));
        btn.borrow().set_fixed_width(184);
        btn.borrow().set_fixed_height(182);
        set_widget_css(&*btn.borrow(), &tile_stylesheet(i, selected));

        let btn_self = Rc::clone(&btn);
        let st = Rc::clone(&state);
        let stats_lbl = Rc::clone(&stats_label);
        let status_lbl = Rc::clone(&status_label);
        btn.borrow_mut().connect_clicked(move || {
            let now_selected = {
                let mut s = st.borrow_mut();
                if !s.selected.remove(&i) {
                    s.selected.insert(i);
                }
                s.selected.contains(&i)
            };
            set_widget_css(&*btn_self.borrow(), &tile_stylesheet(i, now_selected));
            let count = st.borrow().selected.len();
            stats_lbl
                .borrow_mut()
                .set_text(format!("{PHOTO_COUNT} photos · {count} selected"));
            status_lbl
                .borrow_mut()
                .set_text(format!("Ready · {PHOTO_COUNT} photos · {count} selected"));
        });

        let row = (i / 4) as i32;
        let col = (i % 4) as i32;
        grid.add(Shared(Rc::clone(&btn)), row, col, 1, 1);
        tile_buttons.borrow_mut().push(btn);
    }
    scroll.set_widget(&grid_host);

    // Page 1: Map view placeholder
    let map_page = Widget::new().parent(&*workspace.borrow()).build();
    map_page.set_style_sheet("background-color: #162230; color: #eef2f8;");
    let mut map_layout = VBoxLayout::with_parent(&map_page);
    map_layout.set_contents_margins(24, 24, 24, 24);
    let map_title = Label::new("Map View (Qt 6 Widgets — QPainter / QOpenGLWidget / QtLocation)")
        .parent(&map_page)
        .build();
    let map_hint = Label::new(
        "Switch back to Grid to test multi-selection, or click Export… to open the native QDialog.",
    )
    .parent(&map_page)
    .build();
    map_layout.add(map_title);
    map_layout.add(map_hint);

    workspace.borrow_mut().add_widget(Box::new(scroll));
    workspace.borrow_mut().add_widget(Box::new(map_page));
    workspace.borrow().set_current_index(0);

    splitter.add(album_tree);
    splitter.add(Shared(Rc::clone(&workspace)));
    splitter.set_sizes(&[220, 820]);

    // Wire header bar controls (right-aligned after horizontal expanding spacer)
    let ws_grid = Rc::clone(&workspace);
    let grid_btn = PushButton::new("Grid")
        .parent(&header_bar)
        .on_clicked(move || ws_grid.borrow().set_current_index(0))
        .build();

    let ws_map = Rc::clone(&workspace);
    let map_btn = PushButton::new("Map")
        .parent(&header_bar)
        .on_clicked(move || ws_map.borrow().set_current_index(1))
        .build();

    let dev_state = Rc::clone(&state);
    let dev_tiles = Rc::clone(&tile_buttons);
    let dev_cb = Rc::new(RefCell::new(
        CheckBox::new("Developed")
            .checked(true)
            .parent(&header_bar)
            .on_toggled(move |checked| {
                dev_state.borrow_mut().developed = checked;
                for (i, tile) in dev_tiles.borrow().iter().enumerate() {
                    tile.borrow_mut().set_text(tile_label(i, checked));
                }
            })
            .build(),
    ));

    let exp_win = Rc::clone(&window);
    let exp_state = Rc::clone(&state);
    let exp_status = Rc::clone(&status_label);
    let exp_details = Rc::clone(&details_body);
    let exp_pb = Rc::clone(&progress_bar);
    let exp_timer = Rc::clone(&export_timer);
    let export_btn = PushButton::new("Export…")
        .parent(&header_bar)
        .on_clicked(move || {
            let count = exp_state.borrow().selected.len().max(1);
            open_export_dialog(
                &exp_win,
                count,
                &exp_state,
                &exp_status,
                &exp_details,
                &exp_pb,
                &exp_timer,
            );
        })
        .build();

    header_hbox.add(Shared(Rc::clone(&breadcrumb_label)));
    header_hbox.add(Shared(Rc::clone(&stats_label)));
    header_hbox.add_spacer(Spacer::horizontal_expanding());
    header_hbox.add(grid_btn);
    header_hbox.add(map_btn);
    header_hbox.add(Shared(Rc::clone(&dev_cb)));
    header_hbox.add(export_btn);

    central_vbox.add(header_bar);
    central_vbox.add(header_divider);
    central_vbox.add(splitter);
    central_vbox.add(Shared(Rc::clone(&details_panel)));
    window.set_central_widget(&central);

    // Native OS menu bar
    let m_sel_win = Rc::clone(&window);
    let m_sel_state = Rc::clone(&state);
    let m_sel_status = Rc::clone(&status_label);
    let m_sel_details = Rc::clone(&details_body);
    let m_sel_pb = Rc::clone(&progress_bar);
    let m_sel_timer = Rc::clone(&export_timer);

    let m_all_win = Rc::clone(&window);
    let m_all_state = Rc::clone(&state);
    let m_all_status = Rc::clone(&status_label);
    let m_all_details = Rc::clone(&details_body);
    let m_all_pb = Rc::clone(&progress_bar);
    let m_all_timer = Rc::clone(&export_timer);

    let quit_win = Rc::clone(&window);
    let file_menu = Menu::new("&File")
        .action("&Export Selected…", move || {
            let count = m_sel_state.borrow().selected.len().max(1);
            open_export_dialog(
                &m_sel_win,
                count,
                &m_sel_state,
                &m_sel_status,
                &m_sel_details,
                &m_sel_pb,
                &m_sel_timer,
            );
        })
        .action("Export &All…", move || {
            open_export_dialog(
                &m_all_win,
                PHOTO_COUNT,
                &m_all_state,
                &m_all_status,
                &m_all_details,
                &m_all_pb,
                &m_all_timer,
            );
        })
        .action("&Quit", move || {
            quit_win.close();
        })
        .build();

    let m_dev_cb = Rc::clone(&dev_cb);
    let m_toggle_details = Rc::clone(&toggle_details);
    let view_menu = Menu::new("&View")
        .action("Toggle &Developed", move || {
            let cur = m_dev_cb.borrow().is_checked();
            m_dev_cb.borrow().set_checked(!cur);
        })
        .action("Activity &Details", move || {
            m_toggle_details();
        })
        .build();

    let menubar = MenuBar::new()
        .parent(&*window)
        .add_menu(file_menu)
        .add_menu(view_menu)
        .build();
    window.set_menu_bar(&menubar);

    window.show();
    app.exec();

    // Drop layouts cleanly before parent widgets are destroyed.
    drop(map_layout);
    drop(grid);
    drop(grid_host);
    drop(details_hdr_hbox);
    drop(details_vbox);
    drop(header_hbox);
    drop(central_vbox);
}
