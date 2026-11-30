//! Prototype 7: `wxDragon 0.9` (Rust bindings to wxWidgets 3.3 — real OS widgets).
//!
//! Real OS-native widgets everywhere (Win32 on Windows, AppKit on macOS, GTK 3 on Linux):
//! - Native OS MenuBar (`File` / `View`) with accelerators and macOS App menu integration
//! - Clean header bar with left breadcrumb/stats and right-aligned controls
//! - Native `SplitterWindow` with hierarchical `TreeCtrl` on the left
//! - Real virtualized custom-painted 60-photo thumbnail grid (`ScrolledWindow` +
//!   `AutoBufferedPaintDC`) with Shift/Ctrl multi-select and native OS right-click `popup_menu`
//! - Non-modal collapsible Activity Details drawer above the bottom status bar + `Gauge`
//! - Real OS modal Export `Dialog` (`TextCtrl`, `Choice`, `Slider`, `CheckBox`,
//!   `StdDialogButtonSizer`)

use std::{
    cell::RefCell,
    collections::BTreeSet,
    rc::Rc,
};

use wxdragon::dc::{AutoBufferedPaintDC, GradientDirection, Rect as DcRect};
use wxdragon::prelude::*;
use wxdragon::timer::Timer;
use wxdragon::widgets::scrolled_window::ScrollBarConfig;
use wxdragon::widgets::simplebook::SimpleBook;

const PHOTO_COUNT: usize = 60;
const TILE_W: i32 = 184;
const TILE_H: i32 = 182;
const TILE_GAP: i32 = 12;
const GRID_PAD: i32 = 12;
const SCROLL_UNIT_Y: i32 = 20;

const ID_EXPORT_SELECTED: Id = ID_HIGHEST + 1;
const ID_EXPORT_ALL: Id = ID_HIGHEST + 2;
const ID_TOGGLE_DEVELOPED: Id = ID_HIGHEST + 3;
const ID_TOGGLE_DETAILS: Id = ID_HIGHEST + 4;
const ID_CTX_EXPORT_SEL: Id = ID_HIGHEST + 10;
const ID_CTX_COPY_PATH: Id = ID_HIGHEST + 11;
const ID_CTX_EXPORT_ALL: Id = ID_HIGHEST + 12;

const FORMATS: [&str; 4] = ["JPEG", "PNG", "WebP", "TIFF"];

struct AppState {
    current_album: String,
    developed: bool,
    show_details: bool,
    selected: BTreeSet<usize>,
    anchor_index: Option<usize>,
    // Remembered export dialog settings
    dest_path: String,
    prefix: String,
    format_index: u32,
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
            show_details: false,
            selected: BTreeSet::from([0, 1]),
            anchor_index: Some(0),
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

/// Convert HSL (hue 0..360, sat 0..1, light 0..1) into an RGB `Colour`.
fn hsl_colour(h_deg: f32, s: f32, l: f32) -> Colour {
    let h = (h_deg % 360.0) / 360.0;
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue2rgb = |mut t: f32| -> f32 {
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
    Colour::new(
        (hue2rgb(h + 1.0 / 3.0) * 255.0).round() as u8,
        (hue2rgb(h) * 255.0).round() as u8,
        (hue2rgb(h - 1.0 / 3.0) * 255.0).round() as u8,
        255,
    )
}

fn grid_columns_for_width(width: i32) -> usize {
    let usable = (width - GRID_PAD * 2 + TILE_GAP).max(TILE_W + TILE_GAP);
    (usable / (TILE_W + TILE_GAP)).max(1) as usize
}

fn update_grid_scrollbars(grid_view: ScrolledWindow) {
    let client = grid_view.get_client_size();
    let cols = grid_columns_for_width(client.width);
    let rows = PHOTO_COUNT.div_ceil(cols) as i32;
    let total_h = GRID_PAD * 2 + rows * (TILE_H + TILE_GAP) - TILE_GAP;
    let units_y = (total_h + SCROLL_UNIT_Y - 1) / SCROLL_UNIT_Y;
    let (_, cur_y) = grid_view.get_view_start();
    grid_view.set_scrollbars(ScrollBarConfig {
        pixels_per_unit_x: 0,
        pixels_per_unit_y: SCROLL_UNIT_Y,
        no_units_x: 0,
        no_units_y: units_y.max(1),
        x_pos: 0,
        y_pos: cur_y.min(units_y.max(0)),
        no_refresh: false,
    });
}

fn hit_test_tile(grid_view: ScrolledWindow, client_pos: Point) -> Option<usize> {
    let (_, view_y) = grid_view.get_view_start();
    let (_, ppu_y) = grid_view.get_scroll_pixels_per_unit();
    let scroll_y = view_y * ppu_y.max(SCROLL_UNIT_Y);
    let vx = client_pos.x - GRID_PAD;
    let vy = client_pos.y + scroll_y - GRID_PAD;
    if vx < 0 || vy < 0 {
        return None;
    }
    let step_x = TILE_W + TILE_GAP;
    let step_y = TILE_H + TILE_GAP;
    let col = (vx / step_x) as usize;
    let row = (vy / step_y) as usize;
    let in_x = vx % step_x;
    let in_y = vy % step_y;
    if in_x > TILE_W || in_y > TILE_H {
        return None;
    }
    let cols = grid_columns_for_width(grid_view.get_client_size().width);
    if col >= cols {
        return None;
    }
    let idx = row * cols + col;
    (idx < PHOTO_COUNT).then_some(idx)
}

fn open_export_dialog(
    frame: Frame,
    count: usize,
    state: &Rc<RefCell<AppState>>,
    status_label: StaticText,
    details_body: StaticText,
    gauge: Gauge,
    status_panel: Panel,
    export_timer: &Rc<Timer<Frame>>,
) {
    let count = count.max(1);
    let snap = {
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

    let dlg = Dialog::builder(&frame, &format!("Export {count} photos (wxDragon)"))
        .with_style(DialogStyle::DefaultDialogStyle | DialogStyle::ResizeBorder)
        .with_size(520, 360)
        .build();

    let root_sizer = BoxSizer::builder(Orientation::Vertical).build();

    let intro = StaticText::builder(&dlg)
        .with_label("Native OS modal wxDialog — try double-click, drag-select, Ctrl/Cmd+A/C/V, and Tab.")
        .build();
    root_sizer.add(&intro, 0, SizerFlag::Expand | SizerFlag::All, 14);

    let form = FlexGridSizer::builder(0, 2)
        .with_vgap(10)
        .with_hgap(12)
        .build();
    form.add_growable_col(1, 1);

    let dest_lbl = StaticText::builder(&dlg).with_label("Destination:").build();
    let dest_ctrl = TextCtrl::builder(&dlg).with_value(&snap.0).build();

    let prefix_lbl = StaticText::builder(&dlg).with_label("Filename prefix:").build();
    let prefix_ctrl = TextCtrl::builder(&dlg).with_value(&snap.1).build();

    let fmt_lbl = StaticText::builder(&dlg).with_label("Format:").build();
    let fmt_choice = Choice::builder(&dlg)
        .with_choices(FORMATS.iter().map(|s| (*s).to_owned()).collect())
        .with_selection(Some(snap.2))
        .build();

    let qual_lbl = StaticText::builder(&dlg).with_label("JPEG Quality:").build();
    let qual_row = BoxSizer::builder(Orientation::Horizontal).build();
    let qual_slider = Slider::builder(&dlg)
        .with_min_value(1)
        .with_max_value(100)
        .with_value(snap.3)
        .build();
    let qual_val_lbl = StaticText::builder(&dlg)
        .with_label(&format!("{}%", snap.3))
        .build();
    qual_val_lbl.set_min_size(Size::new(42, -1));
    qual_slider.on_slider(move |evt| {
        qual_val_lbl.set_label(&format!("{}%", evt.get_value()));
    });
    qual_row.add(&qual_slider, 1, SizerFlag::AlignCenterVertical | SizerFlag::Right, 8);
    qual_row.add(&qual_val_lbl, 0, SizerFlag::AlignCenterVertical, 0);

    form.add(&dest_lbl, 0, SizerFlag::AlignCenterVertical, 0);
    form.add(&dest_ctrl, 1, SizerFlag::Expand, 0);
    form.add(&prefix_lbl, 0, SizerFlag::AlignCenterVertical, 0);
    form.add(&prefix_ctrl, 1, SizerFlag::Expand, 0);
    form.add(&fmt_lbl, 0, SizerFlag::AlignCenterVertical, 0);
    form.add(&fmt_choice, 1, SizerFlag::Expand, 0);
    form.add(&qual_lbl, 0, SizerFlag::AlignCenterVertical, 0);
    form.add_sizer(&qual_row, 1, SizerFlag::Expand, 0);

    root_sizer.add_sizer(
        &form,
        0,
        SizerFlag::Expand | SizerFlag::Left | SizerFlag::Right,
        14,
    );

    let dev_chk = CheckBox::builder(&dlg)
        .with_label("Apply develop edits")
        .with_value(snap.4)
        .build();
    let resize_chk = CheckBox::builder(&dlg)
        .with_label("Resize to 2048 px long edge")
        .with_value(snap.5)
        .build();
    root_sizer.add(&dev_chk, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 14);
    root_sizer.add(&resize_chk, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 8);
    root_sizer.add_stretch_spacer(1);

    // Native OS-ordered OK/Cancel button bar (Escape cancels, Enter submits)
    let btn_sizer = StdDialogButtonSizerBuilder::new().build();
    let ok_btn = Button::builder(&dlg)
        .with_id(ID_OK)
        .with_label(&format!("Export {count}"))
        .build();
    ok_btn.set_default();
    let cancel_btn = Button::builder(&dlg)
        .with_id(ID_CANCEL)
        .with_label("Cancel")
        .build();
    btn_sizer.add_button(&ok_btn);
    btn_sizer.add_button(&cancel_btn);
    btn_sizer.realize();

    ok_btn.on_click(move |_| dlg.end_modal(ID_OK));
    cancel_btn.on_click(move |_| dlg.end_modal(ID_CANCEL));

    root_sizer.add_sizer(&btn_sizer, 0, SizerFlag::Expand | SizerFlag::All, 14);

    dlg.set_sizer(root_sizer, true);
    dlg.layout();

    let result = dlg.show_modal();
    if result == ID_OK {
        let dest = dest_ctrl.get_value();
        let prefix = prefix_ctrl.get_value();
        let fmt_idx = fmt_choice.get_selection().unwrap_or(0);
        let fmt_name = FORMATS.get(fmt_idx as usize).copied().unwrap_or("JPEG");
        let quality = qual_slider.value();
        let apply_dev = dev_chk.is_checked();
        let resize_en = resize_chk.is_checked();

        let total = count as i32;
        let msg = format!("Exporting 0/{total} ({fmt_name} {quality}%) → {dest}");
        {
            let mut s = state.borrow_mut();
            s.dest_path = dest;
            s.prefix = prefix;
            s.format_index = fmt_idx;
            s.quality = quality;
            s.apply_develop = apply_dev;
            s.resize_enabled = resize_en;
            s.export_running = true;
            s.export_done = 0;
            s.export_total = total;
            s.last_summary = msg.clone();
        }
        status_label.set_label(&msg);
        details_body.set_label(&msg);
        gauge.set_range(total);
        gauge.set_value(0);
        gauge.show(true);
        status_panel.layout();
        export_timer.start(120, false);
    }

    dlg.destroy();
}

fn main() {
    wxdragon::main(|app| {
        // Enable native dark/light mode following OS settings (Win11, macOS, GTK/KDE)
        set_appearance(Appearance::System);

        let state = Rc::new(RefCell::new(AppState::default()));

        let frame = Frame::builder()
            .with_title("Rekesz Prototype — wxDragon 0.9 (Real OS Widgets)")
            .with_size(Size::new(1040, 680))
            .build();

        // Native OS menu bar
        let file_menu = Menu::builder()
            .append_item(ID_EXPORT_SELECTED, "&Export Selected…\tCtrl+Shift+E", "Export selected photos")
            .append_item(ID_EXPORT_ALL, "Export &All…", "Export all photos in current view")
            .append_separator()
            .append_item(ID_EXIT, "&Quit\tCtrl+Q", "Quit the application")
            .build();

        let view_menu = Menu::builder()
            .append_check_item(ID_TOGGLE_DEVELOPED, "&Developed", "Toggle developed preview badges")
            .append_check_item(ID_TOGGLE_DETAILS, "Activity &Details", "Toggle activity details drawer")
            .build();
        view_menu.check_item(ID_TOGGLE_DEVELOPED, true);

        let menubar = MenuBar::builder()
            .append(file_menu, "&File")
            .append(view_menu, "&View")
            .build();
        frame.set_menu_bar(menubar);

        // Root panel + vertical layout: header bar, divider, splitter, non-modal details drawer, status bar
        let root_panel = Panel::builder(&frame).build();
        let root_vbox = BoxSizer::builder(Orientation::Vertical).build();

        // Header bar (breadcrumb & stats on left, view/export controls right-aligned)
        let header_panel = Panel::builder(&root_panel).build();
        let header_hbox = BoxSizer::builder(Orientation::Horizontal).build();

        let breadcrumb_lbl = StaticText::builder(&header_panel)
            .with_label("Pictures › 2026 › Visegrád")
            .build();
        let stats_lbl = StaticText::builder(&header_panel)
            .with_label("60 photos · 2 selected")
            .build();

        let grid_btn = Button::builder(&header_panel).with_label("Grid").build();
        let map_btn = Button::builder(&header_panel).with_label("Map").build();
        let dev_chk = CheckBox::builder(&header_panel)
            .with_label("Developed")
            .with_value(true)
            .build();
        let export_btn = Button::builder(&header_panel).with_label("Export…").build();

        header_hbox.add(&breadcrumb_lbl, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 12);
        header_hbox.add(&stats_lbl, 0, SizerFlag::AlignCenterVertical, 0);
        header_hbox.add_stretch_spacer(1);
        header_hbox.add(&grid_btn, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 6);
        header_hbox.add(&map_btn, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 12);
        header_hbox.add(&dev_chk, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 12);
        header_hbox.add(&export_btn, 0, SizerFlag::AlignCenterVertical, 0);

        let header_outer = BoxSizer::builder(Orientation::Vertical).build();
        header_outer.add_sizer(&header_hbox, 1, SizerFlag::Expand | SizerFlag::All, 8);
        header_panel.set_sizer(header_outer, true);

        let header_line = StaticLine::builder(&root_panel).build();

        // Main horizontal SplitterWindow
        let splitter = SplitterWindow::builder(&root_panel)
            .with_style(SplitterWindowStyle::LiveUpdate | SplitterWindowStyle::Default)
            .build();

        // Left: real hierarchical TreeCtrl
        let album_tree = TreeCtrl::builder(&splitter)
            .with_style(TreeCtrlStyle::HideRoot | TreeCtrlStyle::HasButtons | TreeCtrlStyle::LinesAtRoot)
            .build();
        if let Some(root_node) = album_tree.add_root("Pictures", None, None) {
            let _y2025 = album_tree.append_item(&root_node, "2025 (18)", None, None);
            if let Some(y2026) = album_tree.append_item(&root_node, "2026 (60)", None, None) {
                if let Some(visegrad) = album_tree.append_item(&y2026, "Visegrád (60)", None, None) {
                    album_tree.select_item(&visegrad);
                }
                let _alpok = album_tree.append_item(&y2026, "Alpok túra (42)", None, None);
                let _azsia = album_tree.append_item(&y2026, "Ázsia 2026 (95)", None, None);
                album_tree.expand(&y2026);
            }
        }

        // Right: SimpleBook switching between virtualized photo grid and map view
        let workspace = SimpleBook::builder(&splitter).build();

        // Page 0: Virtualized custom-painted thumbnail grid on ScrolledWindow
        let grid_view = ScrolledWindow::builder(&workspace)
            .with_style(ScrolledWindowStyle::VScroll)
            .build();
        grid_view.set_background_style(BackgroundStyle::Paint);
        grid_view.enable_scrolling(false, true);
        update_grid_scrollbars(grid_view);

        // Page 1: Custom-painted Map placeholder panel
        let map_panel = Panel::builder(&workspace).build();
        map_panel.set_background_style(BackgroundStyle::Paint);
        map_panel.on_erase_background(|_| {});
        map_panel.on_paint(move |_| {
            let dc = AutoBufferedPaintDC::new(&map_panel);
            let sz = map_panel.get_client_size();
            dc.set_background(Colour::new(22, 34, 48, 255));
            dc.clear();
            dc.set_pen(Colour::new(46, 62, 82, 255), 1, PenStyle::Solid);
            let mut x = 0;
            while x < sz.width {
                dc.draw_line(x, 0, x, sz.height);
                x += 40;
            }
            let mut y = 0;
            while y < sz.height {
                dc.draw_line(0, y, sz.width, y);
                y += 40;
            }
            dc.set_pen(Colour::new(54, 108, 72, 255), 1, PenStyle::Solid);
            dc.set_brush(Colour::new(54, 108, 72, 255), BrushStyle::Solid);
            dc.draw_circle(sz.width / 2, sz.height / 2, 90);
            dc.set_text_foreground(Colour::new(238, 242, 248, 255));
            dc.draw_text("Map View (wxWidgets AutoBufferedPaintDC / wxGLCanvas)", 20, 20);
        });

        workspace.add_page(&grid_view, "Grid", true, None);
        workspace.add_page(&map_panel, "Map", false, None);

        splitter.split_vertically(&album_tree, &workspace, 220);

        // Non-modal inline Activity Details drawer docked directly above the status bar
        let details_panel = Panel::builder(&root_panel).build();
        let details_vbox = BoxSizer::builder(Orientation::Vertical).build();
        let details_top_line = StaticLine::builder(&details_panel).build();
        let details_hdr = BoxSizer::builder(Orientation::Horizontal).build();
        let details_title = StaticText::builder(&details_panel)
            .with_label("Activity Details")
            .build();
        let details_close = Button::builder(&details_panel)
            .with_label("×")
            .with_size(Size::new(28, 24))
            .build();
        details_hdr.add(&details_title, 0, SizerFlag::AlignCenterVertical, 0);
        details_hdr.add_stretch_spacer(1);
        details_hdr.add(&details_close, 0, SizerFlag::AlignCenterVertical, 0);

        let details_body = StaticText::builder(&details_panel)
            .with_label("No background jobs yet. Trigger Export to test.")
            .build();

        details_vbox.add(&details_top_line, 0, SizerFlag::Expand, 0);
        details_vbox.add_sizer(
            &details_hdr,
            0,
            SizerFlag::Expand | SizerFlag::Left | SizerFlag::Right | SizerFlag::Top,
            10,
        );
        details_vbox.add(
            &details_body,
            0,
            SizerFlag::Expand | SizerFlag::Left | SizerFlag::Right | SizerFlag::Bottom | SizerFlag::Top,
            10,
        );
        details_panel.set_sizer(details_vbox, true);
        details_panel.show(false);

        // Bottom status bar panel (status text + Gauge + details toggle button)
        let status_line = StaticLine::builder(&root_panel).build();
        let status_panel = Panel::builder(&root_panel).build();
        let status_hbox = BoxSizer::builder(Orientation::Horizontal).build();

        let status_lbl = StaticText::builder(&status_panel)
            .with_label("Ready · 60 photos · 2 selected")
            .build();
        let gauge = Gauge::builder(&status_panel)
            .with_range(100)
            .with_size(Size::new(140, 16))
            .build();
        gauge.show(false);
        let details_btn = Button::builder(&status_panel)
            .with_label("details ▴")
            .build();

        status_hbox.add(&status_lbl, 1, SizerFlag::AlignCenterVertical | SizerFlag::Right, 10);
        status_hbox.add(&gauge, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 10);
        status_hbox.add(&details_btn, 0, SizerFlag::AlignCenterVertical, 0);

        let status_outer = BoxSizer::builder(Orientation::Vertical).build();
        status_outer.add_sizer(
            &status_hbox,
            1,
            SizerFlag::Expand | SizerFlag::Left | SizerFlag::Right | SizerFlag::Top | SizerFlag::Bottom,
            6,
        );
        status_panel.set_sizer(status_outer, true);

        root_vbox.add(&header_panel, 0, SizerFlag::Expand, 0);
        root_vbox.add(&header_line, 0, SizerFlag::Expand, 0);
        root_vbox.add(&splitter, 1, SizerFlag::Expand, 0);
        root_vbox.add(&details_panel, 0, SizerFlag::Expand, 0);
        root_vbox.add(&status_line, 0, SizerFlag::Expand, 0);
        root_vbox.add(&status_panel, 0, SizerFlag::Expand, 0);
        root_panel.set_sizer(root_vbox, true);

        // Background export simulation timer
        let export_timer = Rc::new(Timer::new(&frame));
        {
            let st = Rc::clone(&state);
            let t = Rc::clone(&export_timer);
            export_timer.on_tick(move |_| {
                let mut s = st.borrow_mut();
                if !s.export_running {
                    t.stop();
                    return;
                }
                s.export_done += 1;
                let done = s.export_done;
                let total = s.export_total.max(1);
                if done >= total {
                    s.export_running = false;
                    t.stop();
                    let fmt = FORMATS.get(s.format_index as usize).copied().unwrap_or("JPEG");
                    let msg = format!("Exported {total} photos to {} ({fmt})", s.dest_path);
                    s.last_summary = msg.clone();
                    status_lbl.set_label(&msg);
                    details_body.set_label(&msg);
                    gauge.set_value(total);
                    gauge.show(false);
                    status_panel.layout();
                } else {
                    let msg = format!("Exporting {done}/{total}…");
                    s.last_summary = msg.clone();
                    status_lbl.set_label(&msg);
                    details_body.set_label(&format!(
                        "Export job running: {done}/{total} photos to {}",
                        s.dest_path
                    ));
                    gauge.set_value(done);
                }
            });
        }

        // Keep timer alive for the lifetime of the frame
        let timer_keeper = Rc::clone(&export_timer);

        // Toggle non-modal details drawer helper
        let toggle_details: Rc<dyn Fn()> = {
            let st = Rc::clone(&state);
            Rc::new(move || {
                let show = {
                    let mut s = st.borrow_mut();
                    s.show_details = !s.show_details;
                    s.show_details
                };
                details_panel.show(show);
                details_btn.set_label(if show { "details ▾" } else { "details ▴" });
                root_panel.layout();
            })
        };

        // Virtualized thumbnail grid paint + resize + click + right-click native context menu
        grid_view.on_erase_background(|_| {});
        grid_view.on_size(move |evt| {
            update_grid_scrollbars(grid_view);
            grid_view.refresh(false, None);
            evt.skip(true);
        });
        {
            let st = Rc::clone(&state);
            grid_view.on_paint(move |_| {
                let dc = AutoBufferedPaintDC::new(&grid_view);
                let client = grid_view.get_client_size();
                dc.set_background(Colour::new(11, 13, 16, 255));
                dc.clear();

                let (_, view_y) = grid_view.get_view_start();
                let (_, ppu_y) = grid_view.get_scroll_pixels_per_unit();
                let scroll_y = view_y * ppu_y.max(SCROLL_UNIT_Y);

                let cols = grid_columns_for_width(client.width);
                let step_x = TILE_W + TILE_GAP;
                let step_y = TILE_H + TILE_GAP;
                let first_row = ((scroll_y - GRID_PAD).max(0) / step_y) as usize;
                let last_row = (((scroll_y + client.height - GRID_PAD).max(0) / step_y) + 1) as usize;
                let total_rows = PHOTO_COUNT.div_ceil(cols);

                let s = st.borrow();
                for row in first_row..=last_row.min(total_rows.saturating_sub(1)) {
                    for col in 0..cols {
                        let idx = row * cols + col;
                        if idx >= PHOTO_COUNT {
                            break;
                        }
                        let x = GRID_PAD + (col as i32) * step_x;
                        let y = GRID_PAD + (row as i32) * step_y - scroll_y;
                        let selected = s.selected.contains(&idx);

                        let card_bg = if selected {
                            Colour::new(36, 48, 69, 255)
                        } else {
                            Colour::new(23, 27, 34, 255)
                        };
                        let border_col = if selected {
                            Colour::new(79, 124, 217, 255)
                        } else {
                            Colour::new(44, 51, 64, 255)
                        };
                        dc.set_pen(border_col, if selected { 2 } else { 1 }, PenStyle::Solid);
                        dc.set_brush(card_bg, BrushStyle::Solid);
                        dc.draw_rounded_rectangle(x, y, TILE_W, TILE_H, 6.0);

                        // Synthetic thumbnail gradient
                        let h1 = ((idx * 37) % 360) as f32;
                        let h2 = ((idx * 37 + 90) % 360) as f32;
                        dc.gradient_fill_linear(
                            DcRect::new(x + 8, y + 8, TILE_W - 16, TILE_H - 36),
                            hsl_colour(h1, 0.55, 0.36),
                            hsl_colour(h2, 0.45, 0.22),
                            GradientDirection::South,
                        );

                        // Filename label
                        dc.set_text_foreground(Colour::new(205, 211, 220, 255));
                        dc.draw_text(&format!("IMG_{:04}.CR3", 1400 + idx), x + 9, y + TILE_H - 22);

                        // Developed badge
                        if s.developed && idx % 3 == 0 {
                            dc.set_pen(Colour::new(44, 74, 124, 255), 1, PenStyle::Solid);
                            dc.set_brush(Colour::new(44, 74, 124, 255), BrushStyle::Solid);
                            dc.draw_rounded_rectangle(x + TILE_W - 26, y + TILE_H - 23, 18, 16, 3.0);
                            dc.set_text_foreground(Colour::new(238, 242, 248, 255));
                            dc.draw_text("D", x + TILE_W - 21, y + TILE_H - 22);
                        }
                    }
                }
            });
        }

        // Grid left-click: single select, Shift range select, Ctrl/Cmd toggle multi-select
        {
            let st = Rc::clone(&state);
            grid_view.on_mouse_left_down(move |evt| {
                let pos = match &evt {
                    WindowEventData::MouseButton(m) => m.event.get_position(),
                    _ => None,
                };
                if let Some(p) = pos
                    && let Some(idx) = hit_test_tile(grid_view, p)
                {
                    let shift = get_key_state(WXK_SHIFT);
                    let cmd = get_key_state(WXK_COMMAND);
                    let sel_count = {
                        let mut s = st.borrow_mut();
                        if shift
                            && let Some(anchor) = s.anchor_index
                        {
                            let (lo, hi) = if anchor <= idx { (anchor, idx) } else { (idx, anchor) };
                            s.selected = (lo..=hi).collect();
                        } else if cmd {
                            if !s.selected.remove(&idx) {
                                s.selected.insert(idx);
                            }
                            s.anchor_index = Some(idx);
                        } else {
                            s.selected.clear();
                            s.selected.insert(idx);
                            s.anchor_index = Some(idx);
                        }
                        s.selected.len()
                    };
                    stats_lbl.set_label(&format!("{PHOTO_COUNT} photos · {sel_count} selected"));
                    status_lbl.set_label(&format!("Ready · {PHOTO_COUNT} photos · {sel_count} selected"));
                    grid_view.refresh(false, None);
                }
                evt.skip(true);
            });
        }

        // Grid right-click: preserve multi-selection on selected tile, or export all on background
        {
            let st = Rc::clone(&state);
            grid_view.on_mouse_right_down(move |evt| {
                let pos = match &evt {
                    WindowEventData::MouseButton(m) => m.event.get_position(),
                    _ => None,
                };
                if let Some(p) = pos {
                    if let Some(idx) = hit_test_tile(grid_view, p) {
                        let sel_count = {
                            let mut s = st.borrow_mut();
                            if !s.selected.contains(&idx) {
                                s.selected.clear();
                                s.selected.insert(idx);
                                s.anchor_index = Some(idx);
                            }
                            s.selected.len()
                        };
                        stats_lbl.set_label(&format!("{PHOTO_COUNT} photos · {sel_count} selected"));
                        grid_view.refresh(false, None);

                        let label = if sel_count == 1 {
                            "Export photo…".to_owned()
                        } else {
                            format!("Export {sel_count} selected photos…")
                        };
                        let mut menu = Menu::builder()
                            .append_item(ID_CTX_EXPORT_SEL, &label, "")
                            .append_separator()
                            .append_item(ID_CTX_COPY_PATH, "Copy Absolute Path", "")
                            .build();
                        grid_view.popup_menu(&mut menu, Some(p));
                    } else {
                        let mut menu = Menu::builder()
                            .append_item(
                                ID_CTX_EXPORT_ALL,
                                &format!("Export all {PHOTO_COUNT} photos…"),
                                "",
                            )
                            .build();
                        grid_view.popup_menu(&mut menu, Some(p));
                    }
                }
            });
        }

        // Tree selection updates breadcrumb & status bar
        {
            let st = Rc::clone(&state);
            album_tree.on_selection_changed(move |evt| {
                if let Some(item) = evt.get_item()
                    && let Some(raw) = album_tree.get_item_text(&item)
                {
                    let clean = raw.split(" (").next().unwrap_or(&raw).to_owned();
                    let sel = {
                        let mut s = st.borrow_mut();
                        s.current_album = clean.clone();
                        s.selected.len()
                    };
                    breadcrumb_lbl.set_label(&format!("Pictures › 2026 › {clean}"));
                    status_lbl.set_label(&format!("Album: {clean} · {PHOTO_COUNT} photos · {sel} selected"));
                    header_panel.layout();
                }
            });
        }

        // Header bar buttons
        grid_btn.on_click(move |_| {
            workspace.set_selection(0);
        });
        map_btn.on_click(move |_| {
            workspace.set_selection(1);
        });
        {
            let st = Rc::clone(&state);
            dev_chk.on_toggled(move |evt| {
                st.borrow_mut().developed = evt.is_checked();
                grid_view.refresh(false, None);
            });
        }
        {
            let st = Rc::clone(&state);
            let t = Rc::clone(&export_timer);
            export_btn.on_click(move |_| {
                let count = st.borrow().selected.len().max(1);
                open_export_dialog(
                    frame,
                    count,
                    &st,
                    status_lbl,
                    details_body,
                    gauge,
                    status_panel,
                    &t,
                );
            });
        }

        // Non-modal Activity Details toggles
        {
            let toggle = Rc::clone(&toggle_details);
            details_btn.on_click(move |_| toggle());
        }
        {
            let toggle = Rc::clone(&toggle_details);
            details_close.on_click(move |_| toggle());
        }

        // Menu bar + popup menu command dispatch
        {
            let st = Rc::clone(&state);
            let t = Rc::clone(&export_timer);
            let toggle = Rc::clone(&toggle_details);
            frame.on_menu_selected(move |evt| match evt.get_id() {
                ID_EXPORT_SELECTED | ID_CTX_EXPORT_SEL => {
                    let count = st.borrow().selected.len().max(1);
                    open_export_dialog(
                        frame,
                        count,
                        &st,
                        status_lbl,
                        details_body,
                        gauge,
                        status_panel,
                        &t,
                    );
                }
                ID_EXPORT_ALL | ID_CTX_EXPORT_ALL => {
                    open_export_dialog(
                        frame,
                        PHOTO_COUNT,
                        &st,
                        status_lbl,
                        details_body,
                        gauge,
                        status_panel,
                        &t,
                    );
                }
                ID_CTX_COPY_PATH => {
                    status_lbl.set_label("Copied path to clipboard");
                }
                ID_TOGGLE_DEVELOPED => {
                    let next = {
                        let mut s = st.borrow_mut();
                        s.developed = !s.developed;
                        s.developed
                    };
                    dev_chk.set_value(next);
                    grid_view.refresh(false, None);
                }
                ID_TOGGLE_DETAILS => {
                    toggle();
                }
                ID_EXIT => {
                    frame.close(true);
                }
                _ => {}
            });
        }

        // Keep `timer_keeper` alive until the window closes
        frame.on_destroy(move |_| {
            timer_keeper.stop();
        });

        app.set_top_window(&frame);
        frame.show(true);
    })
    .expect("wxDragon main loop");
}
