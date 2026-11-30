//! Prototype 1: Pure GPUI 0.2.2 (matching Rekesz's current stack).
//!
//! Representative mini-Rekesz layout:
//! - Menu bar (native on macOS, in-window on Linux/Windows)
//! - Header bar with album breadcrumb, photo count, Grid/Map switcher, Developed toggle
//! - Left album tree (expand/collapse + right-click menu)
//! - Main virtualized thumbnail grid (60 synthetic photo tiles, multi-select, right-click menu)
//! - Modal Export dialog (text inputs, format selector, quality presets, resize checkbox, preview)
//! - Bottom status bar with simulated background export progress + details panel

use std::{
    collections::BTreeSet,
    ops::Range,
    sync::Arc,
    time::Duration,
};

use gpui::{
    AnyElement, App, Application, Bounds, BoxShadow, ClickEvent, Context, FocusHandle, FontWeight,
    KeyDownEvent, ListSizingBehavior, Menu, MenuItem, MouseButton, MouseDownEvent, RenderImage,
    SystemMenuType, TitlebarOptions, UniformListScrollHandle, Window, WindowBounds, WindowOptions,
    actions, div, img, point, prelude::*, px, relative, rgb, rgba, size, uniform_list,
};
use image::{Frame, RgbaImage};
use smallvec::smallvec;

actions!(proto_pure_gpui, [OpenExport, ToggleDeveloped, ToggleDetails, Quit]);

const USE_IN_WINDOW_MENU: bool = !cfg!(target_os = "macos");

// Shared dark tokens matching Rekesz's src/ui.rs
const CANVAS_DEEP: u32 = 0x0b0d10;
const CANVAS: u32 = 0x101318;
const PANEL: u32 = 0x171b22;
const PANEL_SUNK: u32 = 0x14171d;
const DIALOG: u32 = 0x252932;
const DIALOG_BORDER: u32 = 0x4a5260;
const BORDER_STRONG: u32 = 0x2c3340;
const ROW_DIVIDER: u32 = 0x30343d;
const TEXT: u32 = 0xcdd3dc;
const TEXT_DIM: u32 = 0x8b93a0;
const TEXT_EMPHASIS: u32 = 0xeef2f8;
const ACCENT: u32 = 0x4f7cd9;
const ACCENT_SURFACE: u32 = 0x243045;
const PRIMARY_SURFACE: u32 = 0x2c4a7c;
const PRIMARY_BORDER: u32 = 0x3c5f9e;
const PRIMARY_HOVER: u32 = 0x35568c;
const DEFAULT_SURFACE: u32 = 0x1d222b;
const DEFAULT_HOVER: u32 = 0x252b35;
const MENU_HOVER: u32 = 0x3b4658;
const SUCCESS: u32 = 0x3e7d4f;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Grid,
    Map,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportField {
    Destination,
    Prefix,
    Quality,
}

#[derive(Clone)]
struct AlbumNode {
    name: &'static str,
    depth: usize,
    is_folder: bool,
    count: usize,
}

struct ContextMenu {
    position: (f32, f32),
    label: String,
    count: usize,
}

struct PureGpuiProto {
    main_focus: FocusHandle,
    albums: Vec<AlbumNode>,
    expanded_2026: bool,
    selected_album: usize,
    view_mode: ViewMode,
    developed: bool,
    thumbs: Vec<(String, Arc<RenderImage>)>,
    map_image: Arc<RenderImage>,
    selected_indices: BTreeSet<usize>,
    anchor_index: Option<usize>,
    grid_scroll: UniformListScrollHandle,
    grid_columns: usize,
    show_file_menu: bool,
    show_view_menu: bool,
    context_menu: Option<ContextMenu>,
    // Export dialog state
    show_export: bool,
    export_count: usize,
    export_focus: FocusHandle,
    active_field: Option<ExportField>,
    dest_path: String,
    prefix: String,
    format_index: usize,
    quality_text: String,
    apply_develop: bool,
    resize_enabled: bool,
    // Simulated background export
    export_running: bool,
    export_done: usize,
    export_total: usize,
    show_details: bool,
    status_note: Option<String>,
}

impl PureGpuiProto {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let main_focus = cx.focus_handle();
        main_focus.focus(window);
        let thumbs = (0..60)
            .map(|i| (format!("IMG_{:04}.CR3", 1400 + i), make_photo_thumb(i)))
            .collect();
        Self {
            main_focus,
            albums: vec![
                AlbumNode { name: "2025", depth: 0, is_folder: true, count: 18 },
                AlbumNode { name: "2026", depth: 0, is_folder: true, count: 60 },
                AlbumNode { name: "Visegrád", depth: 1, is_folder: false, count: 60 },
                AlbumNode { name: "Alpok túra", depth: 1, is_folder: false, count: 42 },
                AlbumNode { name: "Ázsia 2026", depth: 1, is_folder: false, count: 95 },
            ],
            expanded_2026: true,
            selected_album: 2,
            view_mode: ViewMode::Grid,
            developed: true,
            thumbs,
            map_image: make_map_preview(),
            selected_indices: BTreeSet::from([0, 1]),
            anchor_index: Some(0),
            grid_scroll: UniformListScrollHandle::new(),
            grid_columns: 4,
            show_file_menu: false,
            show_view_menu: false,
            context_menu: None,
            show_export: false,
            export_count: 2,
            export_focus: cx.focus_handle(),
            active_field: Some(ExportField::Destination),
            dest_path: "/home/user/Pictures/Rekesz Exports".to_owned(),
            prefix: "visegrad".to_owned(),
            format_index: 0,
            quality_text: "90".to_owned(),
            apply_develop: true,
            resize_enabled: false,
            export_running: false,
            export_done: 0,
            export_total: 0,
            show_details: false,
            status_note: None,
        }
    }

    fn open_export(&mut self, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.show_file_menu = false;
        self.export_count = count.max(1);
        self.show_export = true;
        self.active_field = Some(ExportField::Destination);
        self.export_focus.focus(window);
        cx.notify();
    }

    fn start_simulated_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let total = self.export_count.max(1);
        self.show_export = false;
        self.main_focus.focus(window);
        self.export_running = true;
        self.export_done = 0;
        self.export_total = total;
        self.status_note = None;
        cx.notify();

        let timer_exec = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            for step in 1..=total {
                timer_exec.timer(Duration::from_millis(120)).await;
                let cont = this
                    .update(cx, |this, cx| {
                        if !this.export_running {
                            return false;
                        }
                        this.export_done = step;
                        if step == total {
                            this.export_running = false;
                            this.status_note = Some(format!(
                                "Exported {total} photos to {} ({})",
                                this.dest_path,
                                FORMATS[this.format_index]
                            ));
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !cont {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_export_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.show_export = false;
                self.main_focus.focus(window);
                cx.notify();
                return;
            }
            "enter" => {
                self.start_simulated_export(window, cx);
                return;
            }
            "tab" => {
                self.active_field = Some(match self.active_field {
                    Some(ExportField::Destination) => ExportField::Prefix,
                    Some(ExportField::Prefix) => ExportField::Quality,
                    _ => ExportField::Destination,
                });
                cx.notify();
                return;
            }
            _ => {}
        }
        let target = match self.active_field {
            Some(ExportField::Destination) => &mut self.dest_path,
            Some(ExportField::Prefix) => &mut self.prefix,
            Some(ExportField::Quality) => &mut self.quality_text,
            None => return,
        };
        if event.keystroke.key == "backspace" {
            target.pop();
            cx.notify();
        } else if !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
            && let Some(ch) = &event.keystroke.key_char
            && !ch.chars().any(char::is_control)
        {
            target.push_str(ch);
            cx.notify();
        }
    }

    fn render_grid_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let cols = self.grid_columns.max(1);
        range
            .map(|row| {
                let mut row_div = div().h(px(196.0)).flex().gap_3().px_3().pt_3();
                for col in 0..cols {
                    let idx = row * cols + col;
                    let Some((name, image)) = self.thumbs.get(idx) else {
                        break;
                    };
                    let selected = self.selected_indices.contains(&idx);
                    row_div = row_div.child(
                        div()
                            .id(("tile", idx))
                            .w(px(184.0))
                            .h(px(182.0))
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if selected { ACCENT } else { BORDER_STRONG }))
                            .bg(rgb(if selected { ACCENT_SURFACE } else { PANEL }))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .cursor_pointer()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .rounded_sm()
                                    .overflow_hidden()
                                    .bg(rgb(CANVAS_DEEP))
                                    .child(img(image.clone()).size_full()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .child(div().truncate().child(name.clone()))
                                    .when(self.developed && idx % 3 == 0, |d| {
                                        d.child(
                                            div()
                                                .px_1()
                                                .rounded_xs()
                                                .bg(rgb(PRIMARY_SURFACE))
                                                .text_color(rgb(TEXT_EMPHASIS))
                                                .child("D"),
                                        )
                                    }),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                let mods = window.modifiers();
                                if mods.shift
                                    && let Some(anchor) = this.anchor_index
                                {
                                    let (lo, hi) = if anchor <= idx {
                                        (anchor, idx)
                                    } else {
                                        (idx, anchor)
                                    };
                                    this.selected_indices = (lo..=hi).collect();
                                } else if mods.secondary() {
                                    if !this.selected_indices.remove(&idx) {
                                        this.selected_indices.insert(idx);
                                    }
                                    this.anchor_index = Some(idx);
                                } else {
                                    this.selected_indices.clear();
                                    this.selected_indices.insert(idx);
                                    this.anchor_index = Some(idx);
                                }
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    if !this.selected_indices.contains(&idx) {
                                        this.selected_indices.clear();
                                        this.selected_indices.insert(idx);
                                        this.anchor_index = Some(idx);
                                    }
                                    let n = this.selected_indices.len();
                                    this.context_menu = Some(ContextMenu {
                                        position: (
                                            f32::from(event.position.x),
                                            f32::from(event.position.y),
                                        ),
                                        label: if n == 1 {
                                            "Export photo…".to_owned()
                                        } else {
                                            format!("Export {n} selected photos…")
                                        },
                                        count: n,
                                    });
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ),
                    );
                }
                row_div.into_any_element()
            })
            .collect()
    }
}

const FORMATS: [&str; 4] = ["JPEG", "PNG", "WebP", "TIFF"];

impl Render for PureGpuiProto {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let grid_w = (f32::from(viewport.width) - 240.0).max(220.0);
        self.grid_columns = ((grid_w - 24.0) / 196.0).floor().max(1.0) as usize;
        let row_count = self.thumbs.len().div_ceil(self.grid_columns);
        let album_name = self.albums[self.selected_album].name;

        let menu_bar = div()
            .h(px(28.0))
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .bg(rgb(PANEL_SUNK))
            .border_b_1()
            .border_color(rgb(BORDER_STRONG))
            .child(
                div()
                    .id("file-btn")
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(DEFAULT_HOVER)))
                    .child("File")
                    .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_file_menu = !this.show_file_menu;
                        this.show_view_menu = false;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("view-btn")
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(DEFAULT_HOVER)))
                    .child("View")
                    .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_view_menu = !this.show_view_menu;
                        this.show_file_menu = false;
                        cx.notify();
                    })),
            );

        let header = div()
            .h(px(44.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER_STRONG))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_EMPHASIS))
                            .child(format!("Pictures › 2026 › {album_name}")),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgb(DEFAULT_SURFACE))
                            .border_1()
                            .border_color(rgb(BORDER_STRONG))
                            .text_xs()
                            .text_color(rgb(TEXT_DIM))
                            .child(format!("{} photos", self.thumbs.len())),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgb(ACCENT_SURFACE))
                            .text_xs()
                            .text_color(rgb(TEXT_EMPHASIS))
                            .child(format!("{} selected", self.selected_indices.len())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .p(px(2.0))
                            .rounded_md()
                            .bg(rgb(PANEL_SUNK))
                            .border_1()
                            .border_color(rgb(BORDER_STRONG))
                            .child(seg_btn("mode-grid", "Grid", self.view_mode == ViewMode::Grid).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.view_mode = ViewMode::Grid;
                                    cx.notify();
                                }),
                            ))
                            .child(seg_btn("mode-map", "Map", self.view_mode == ViewMode::Map).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.view_mode = ViewMode::Map;
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .id("dev-toggle")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if self.developed { PRIMARY_BORDER } else { BORDER_STRONG }))
                            .bg(rgb(if self.developed { ACCENT_SURFACE } else { DEFAULT_SURFACE }))
                            .text_sm()
                            .cursor_pointer()
                            .child(if self.developed { "Developed" } else { "Baseline" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.developed = !this.developed;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("header-export")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(PRIMARY_SURFACE))
                            .border_1()
                            .border_color(rgb(PRIMARY_BORDER))
                            .hover(|s| s.bg(rgb(PRIMARY_HOVER)))
                            .text_sm()
                            .text_color(rgb(TEXT_EMPHASIS))
                            .cursor_pointer()
                            .child("Export…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let n = this.selected_indices.len().max(this.thumbs.len());
                                this.open_export(n, window, cx);
                            })),
                    ),
            );

        let mut sidebar = div()
            .w(px(220.0))
            .flex_none()
            .h_full()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER_STRONG))
            .p_2()
            .flex()
            .flex_col()
            .gap_1();
        for (i, album) in self.albums.iter().enumerate() {
            if album.depth > 0 && !self.expanded_2026 {
                continue;
            }
            let active = self.selected_album == i;
            let prefix = if album.is_folder {
                if i == 1 && self.expanded_2026 { "▾ " } else { "▸ " }
            } else {
                "  "
            };
            sidebar = sidebar.child(
                div()
                    .id(("album-row", i))
                    .pl(px(8.0 + album.depth as f32 * 14.0))
                    .pr_2()
                    .py_1()
                    .rounded_sm()
                    .text_sm()
                    .cursor_pointer()
                    .bg(rgb(if active { ACCENT_SURFACE } else { PANEL }))
                    .hover(|s| s.bg(rgb(DEFAULT_HOVER)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(format!("{prefix}{}", album.name))
                    .child(div().text_xs().text_color(rgb(TEXT_DIM)).child(album.count.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if i == 1 {
                            this.expanded_2026 = !this.expanded_2026;
                        }
                        this.selected_album = i;
                        cx.notify();
                    })),
            );
        }

        let main_area = match self.view_mode {
            ViewMode::Grid => div()
                .id("grid-surface")
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(rgb(CANVAS_DEEP))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        let n = this.thumbs.len();
                        this.context_menu = Some(ContextMenu {
                            position: (f32::from(event.position.x), f32::from(event.position.y)),
                            label: format!("Export all {n} photos…"),
                            count: n,
                        });
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(
                    uniform_list("thumb-rows", row_count, cx.processor(Self::render_grid_rows))
                        .size_full()
                        .track_scroll(self.grid_scroll.clone())
                        .with_sizing_behavior(ListSizingBehavior::Auto),
                )
                .into_any_element(),
            ViewMode::Map => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(rgb(CANVAS_DEEP))
                .flex()
                .items_center()
                .justify_center()
                .child(img(self.map_image.clone()).size_full())
                .into_any_element(),
        };

        let status_bar = div()
            .h(px(28.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .bg(rgb(PANEL_SUNK))
            .border_t_1()
            .border_color(rgb(BORDER_STRONG))
            .text_xs()
            .child(if self.export_running {
                format!("Exporting… {}/{} photos", self.export_done, self.export_total)
            } else if let Some(note) = &self.status_note {
                note.clone()
            } else {
                "Pure GPUI 0.2.2 · Right-click tiles or background to export".to_owned()
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(self.export_running, |d| {
                        let frac = self.export_done as f32 / self.export_total.max(1) as f32;
                        d.child(
                            div()
                                .w(px(120.0))
                                .h(px(6.0))
                                .rounded_sm()
                                .bg(rgb(BORDER_STRONG))
                                .child(div().h_full().w(relative(frac)).rounded_sm().bg(rgb(ACCENT))),
                        )
                    })
                    .child(
                        div()
                            .id("details-toggle")
                            .px_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(DEFAULT_HOVER)))
                            .text_color(rgb(TEXT_DIM))
                            .child(if self.show_details { "details ▾" } else { "details ▴" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_details = !this.show_details;
                                cx.notify();
                            })),
                    ),
            );

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .track_focus(&self.main_focus)
            .bg(rgb(CANVAS))
            .text_color(rgb(TEXT))
            .on_action(cx.listener(|this, _: &OpenExport, window, cx| {
                let n = this.selected_indices.len().max(this.thumbs.len());
                this.open_export(n, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDeveloped, _, cx| {
                this.developed = !this.developed;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleDetails, _, cx| {
                this.show_details = !this.show_details;
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &Quit, _, cx| cx.quit()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.show_file_menu = false;
                    this.show_view_menu = false;
                    this.context_menu = None;
                    cx.notify();
                }),
            )
            .when(USE_IN_WINDOW_MENU, |d| d.child(menu_bar))
            .child(header)
            .child(div().flex_1().min_h_0().flex().child(sidebar).child(main_area))
            .child(status_bar)
            .when(USE_IN_WINDOW_MENU && self.show_file_menu, |d| {
                d.child(
                    popup_box(8.0, 28.0, 200.0)
                        .child(menu_row("m-export", "Export…").on_click(cx.listener(
                            |this, _, window, cx| {
                                let n = this.selected_indices.len().max(this.thumbs.len());
                                this.open_export(n, window, cx);
                            },
                        )))
                        .child(menu_row("m-quit", "Quit").on_click(cx.listener(|_, _, _, cx| cx.quit()))),
                )
            })
            .when(USE_IN_WINDOW_MENU && self.show_view_menu, |d| {
                d.child(
                    popup_box(50.0, 28.0, 200.0)
                        .child(
                            menu_row(
                                "m-dev",
                                if self.developed { "✓ Developed" } else { "Developed" },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.developed = !this.developed;
                                this.show_view_menu = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            menu_row("m-details", "Toggle Details").on_click(cx.listener(|this, _, _, cx| {
                                this.show_details = !this.show_details;
                                this.show_view_menu = false;
                                cx.notify();
                            })),
                        ),
                )
            })
            .when_some(self.context_menu.as_ref(), |d, menu| {
                let count = menu.count;
                d.child(
                    popup_box(menu.position.0, menu.position.1, 230.0)
                        .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
                        .child(
                            menu_row("ctx-export", &menu.label).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    this.open_export(count, window, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                        )
                        .child(menu_row("ctx-copy", "Copy Absolute Path").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.context_menu = None;
                                this.status_note = Some("Copied path to clipboard".to_owned());
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )),
                )
            })
            .when(self.show_details, |d| {
                d.child(
                    div()
                        .absolute()
                        .right_4()
                        .bottom(px(34.0))
                        .w(px(360.0))
                        .p_3()
                        .rounded_lg()
                        .bg(rgb(DIALOG))
                        .border_1()
                        .border_color(rgb(DIALOG_BORDER))
                        .occlude()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_EMPHASIS))
                                .mb_2()
                                .child("Activity Details"),
                        )
                        .child(div().text_xs().text_color(rgb(TEXT_DIM)).child(if self.export_running {
                            format!(
                                "Export job running: {}/{} photos to {}",
                                self.export_done, self.export_total, self.dest_path
                            )
                        } else if self.export_total > 0 {
                            format!("Last export finished: {} photos", self.export_total)
                        } else {
                            "No background jobs yet. Trigger Export to test.".to_owned()
                        })),
                )
            })
            .when(self.show_export, |d| d.child(self.render_export_dialog(cx)))
    }
}

impl PureGpuiProto {
    fn render_export_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let field_box = |id: &'static str, field: ExportField, value: &str, cx: &mut Context<Self>| {
            let focused = self.active_field == Some(field);
            div()
                .id(id)
                .h(px(32.0))
                .px_2()
                .rounded_sm()
                .border_1()
                .border_color(rgb(if focused { ACCENT } else { BORDER_STRONG }))
                .bg(rgb(CANVAS_DEEP))
                .text_sm()
                .text_color(rgb(TEXT_EMPHASIS))
                .cursor_text()
                .flex()
                .items_center()
                .child(value.to_owned())
                .when(focused, |row| {
                    row.child(div().w(px(2.0)).h(px(15.0)).ml(px(1.0)).bg(rgb(TEXT_EMPHASIS)))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.active_field = Some(field);
                        window.focus(&this.export_focus);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
        };

        let mut format_track = div()
            .flex()
            .p(px(2.0))
            .rounded_md()
            .bg(rgb(PANEL_SUNK))
            .border_1()
            .border_color(rgb(BORDER_STRONG));
        for (i, label) in FORMATS.iter().enumerate() {
            format_track = format_track.child(
                seg_btn(
                    match i {
                        0 => "fmt-0",
                        1 => "fmt-1",
                        2 => "fmt-2",
                        _ => "fmt-3",
                    },
                    label,
                    self.format_index == i,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.format_index = i;
                    cx.notify();
                })),
            );
        }

        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x000000aa))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.export_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_export_key(event, window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .w(px(540.0))
                    .p_5()
                    .rounded_lg()
                    .bg(rgb(DIALOG))
                    .border_1()
                    .border_color(rgb(DIALOG_BORDER))
                    .shadow(vec![BoxShadow {
                        color: rgba(0x000000cc).into(),
                        offset: point(px(0.0), px(12.0)),
                        blur_radius: px(28.0),
                        spread_radius: px(0.0),
                    }])
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_EMPHASIS))
                            .child(format!("Export {} photos (Pure GPUI)", self.export_count)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_DIM))
                            .child("Try double-clicking, dragging to select, or pressing Ctrl+A inside these hand-rolled inputs."),
                    )
                    .child(div().text_xs().text_color(rgb(TEXT_DIM)).child("Destination directory"))
                    .child(field_box("f-dest", ExportField::Destination, &self.dest_path, cx))
                    .child(div().text_xs().text_color(rgb(TEXT_DIM)).child("Filename prefix"))
                    .child(field_box("f-prefix", ExportField::Prefix, &self.prefix, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child("Format")
                            .child(format_track),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child("JPEG Quality (%)")
                            .child(field_box("f-qual", ExportField::Quality, &self.quality_text, cx).w(px(90.0))),
                    )
                    .child(
                        div()
                            .id("chk-dev")
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .child(check_square(self.apply_develop))
                            .child("Apply develop edits")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_develop = !this.apply_develop;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("chk-resize")
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .child(check_square(self.resize_enabled))
                            .child("Resize to 2048 px long edge")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.resize_enabled = !this.resize_enabled;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .pt_3()
                            .border_t_1()
                            .border_color(rgb(ROW_DIVIDER))
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("exp-cancel")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(DEFAULT_SURFACE))
                                    .border_1()
                                    .border_color(rgb(BORDER_STRONG))
                                    .cursor_pointer()
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_export = false;
                                        this.main_focus.focus(window);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("exp-go")
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(PRIMARY_SURFACE))
                                    .border_1()
                                    .border_color(rgb(PRIMARY_BORDER))
                                    .text_color(rgb(TEXT_EMPHASIS))
                                    .cursor_pointer()
                                    .child("Export")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_simulated_export(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn seg_btn(id: &'static str, label: &'static str, selected: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_sm()
        .text_sm()
        .cursor_pointer()
        .text_color(rgb(if selected { TEXT_EMPHASIS } else { TEXT_DIM }))
        .when(selected, |d| d.bg(rgb(ACCENT_SURFACE)))
        .child(label)
}

fn check_square(checked: bool) -> gpui::Div {
    div()
        .size(px(16.0))
        .rounded_xs()
        .border_1()
        .border_color(rgb(if checked { ACCENT } else { DIALOG_BORDER }))
        .bg(rgb(if checked { ACCENT } else { CANVAS_DEEP }))
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(rgb(TEXT_EMPHASIS))
        .when(checked, |d| d.child("✓"))
}

fn popup_box(left: f32, top: f32, width: f32) -> gpui::Div {
    div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .p_1()
        .occlude()
        .rounded_md()
        .bg(rgb(DIALOG))
        .border_1()
        .border_color(rgb(DIALOG_BORDER))
}

fn menu_row(id: &'static str, label: &str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(28.0))
        .px_2()
        .flex()
        .items_center()
        .rounded_sm()
        .text_sm()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(MENU_HOVER)))
        .child(label.to_owned())
}

fn make_photo_thumb(index: usize) -> Arc<RenderImage> {
    let (w, h) = (160_u32, 120_u32);
    let mut img = RgbaImage::new(w, h);
    let hue = (index * 37) % 256;
    for (x, y, px_out) in img.enumerate_pixels_mut() {
        let r = ((x * 220 / w) as usize + hue / 3).min(255) as u8;
        let g = ((y * 200 / h) as usize + (255 - hue) / 3).min(255) as u8;
        let b = (80 + (hue * 2 / 3)).min(255) as u8;
        // GPUI RenderImage expects BGRA.
        *px_out = image::Rgba([b, g, r, 255]);
    }
    Arc::new(RenderImage::new(smallvec![Frame::new(img)]))
}

fn make_map_preview() -> Arc<RenderImage> {
    let (w, h) = (640_u32, 400_u32);
    let mut img = RgbaImage::new(w, h);
    for (x, y, px_out) in img.enumerate_pixels_mut() {
        let grid = x % 40 == 0 || y % 40 == 0;
        let (r, g, b) = if grid {
            (46, 62, 82)
        } else if ((x as i32 - 320).pow(2) + (y as i32 - 200).pow(2)) < 90_i32.pow(2) {
            (54, 108, 72)
        } else {
            (22, 34, 48)
        };
        *px_out = image::Rgba([b, g, r, 255]);
    }
    Arc::new(RenderImage::new(smallvec![Frame::new(img)]))
}

fn main() {
    Application::new().run(|cx: &mut App| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let mut menus = Vec::new();
        if cfg!(target_os = "macos") {
            menus.push(Menu {
                name: "Rekesz Proto".into(),
                items: vec![
                    MenuItem::os_submenu("Services", SystemMenuType::Services),
                    MenuItem::separator(),
                    MenuItem::action("Quit Rekesz Proto", Quit),
                ],
            });
        }
        menus.push(Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("Export…", OpenExport),
                MenuItem::action("Quit", Quit),
            ],
        });
        menus.push(Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Developed / Baseline", ToggleDeveloped),
                MenuItem::action("Activity Details", ToggleDetails),
            ],
        });
        cx.set_menus(menus);
        let bounds = Bounds::centered(None, size(px(1040.0), px(680.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Rekesz Prototype — Pure GPUI 0.2.2".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| PureGpuiProto::new(window, cx)),
        )
        .expect("open window");
        cx.activate(true);
    });
    let _ = SUCCESS;
}
