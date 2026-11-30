//! Prototype 2: GPUI Kit (`gpui-kit` 0.11 / `gpui-component` 0.11).
//!
//! Uses `gpui-component` for all standard desktop chrome & form widgets
//! (AppMenuBar, ContextMenu, Dialog, Input w/ real double-click/drag/IME,
//! Select dropdown, Slider, Checkbox, Button, Progress, Theme) while keeping
//! Rekesz's custom virtualized `uniform_list` thumbnail grid and album tree.

use std::{
    collections::BTreeSet,
    ops::Range,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, GlobalState, IndexPath, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogButtonProps,
        input::{Input, InputState},
        menu::{AppMenuBar, ContextMenuExt as _},
        progress::Progress,
        select::{Select, SelectState},
        slider::{Slider, SliderState},
        theme::Theme,
    },
    prelude::FluentBuilder as _,
    *,
};
use image::{Frame, RgbaImage};
use smallvec::smallvec;

gpui_kit::actions!(
    proto_gpui_kit,
    [OpenExport, ExportAll, CopyPath, ToggleDeveloped, ToggleDetails, Quit]
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Grid,
    Map,
}

#[derive(Clone)]
struct AlbumNode {
    name: &'static str,
    depth: usize,
    is_folder: bool,
    count: usize,
}

struct GpuiKitProto {
    main_focus: FocusHandle,
    menu_bar: Entity<AppMenuBar>,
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
    // Persistent gpui-component widget states for Export dialog
    dest_input: Entity<InputState>,
    prefix_input: Entity<InputState>,
    format_select: Entity<SelectState<Vec<&'static str>>>,
    quality_slider: Entity<SliderState>,
    apply_develop: bool,
    resize_enabled: bool,
    // Simulated background export
    export_running: bool,
    export_done: usize,
    export_total: usize,
    show_details: bool,
    status_note: Option<String>,
}

impl GpuiKitProto {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let main_focus = cx.focus_handle();
        main_focus.focus(window, cx);
        Theme::sync_system_appearance(Some(window), cx);
        cx.observe_window_appearance(window, |_, window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        })
        .detach();
        let menu_bar = AppMenuBar::new(cx);
        let dest_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("/home/user/Pictures/Rekesz Exports")
                .placeholder("/path/to/export")
        });
        let prefix_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("visegrad")
                .placeholder("filename prefix")
        });
        let format_select = cx.new(|cx| {
            SelectState::new(
                vec!["JPEG", "PNG", "WebP", "TIFF"],
                Some(IndexPath::default()),
                window,
                cx,
            )
        });
        let quality_slider = cx.new(|_| {
            SliderState::new()
                .min(1.0)
                .max(100.0)
                .step(1.0)
                .default_value(90.0)
        });

        let thumbs = (0..60)
            .map(|i| (format!("IMG_{:04}.CR3", 1400 + i), make_photo_thumb(i)))
            .collect();

        Self {
            main_focus,
            menu_bar,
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
            dest_input,
            prefix_input,
            format_select,
            quality_slider,
            apply_develop: true,
            resize_enabled: false,
            export_running: false,
            export_done: 0,
            export_total: 0,
            show_details: false,
            status_note: None,
        }
    }

    fn open_export_dialog(&mut self, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let count = count.max(1);
        let this_entity = cx.entity().clone();
        let dest_input = self.dest_input.clone();
        let prefix_input = self.prefix_input.clone();
        let format_select = self.format_select.clone();
        let quality_slider = self.quality_slider.clone();

        window.open_dialog(cx, move |dialog, _window, cx| {
            let quality = quality_slider.read(cx).value().start().round() as i32;
            let (apply_dev, resize_en) = {
                let state = this_entity.read(cx);
                (state.apply_develop, state.resize_enabled)
            };
            let entity_dev = this_entity.clone();
            let entity_res = this_entity.clone();
            let entity_ok = this_entity.clone();

            dialog
                .title(format!("Export {count} photos (gpui-kit)"))
                .w(px(540.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Try double-clicking, triple-clicking, drag-selecting, Ctrl+A/C/V, and Tab inside these gpui-component Inputs."),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("Destination directory"))
                                .child(Input::new(&dest_input)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_xs().text_color(cx.theme().muted_foreground).child("Filename prefix"))
                                .child(Input::new(&prefix_input)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(div().text_sm().child("Format"))
                                .child(div().w(px(180.0)).child(Select::new(&format_select))),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .justify_between()
                                        .text_sm()
                                        .child("JPEG Quality")
                                        .child(format!("{quality}%")),
                                )
                                .child(Slider::new(&quality_slider)),
                        )
                        .child(
                            Checkbox::new("gk-apply-dev")
                                .label("Apply develop edits")
                                .checked(apply_dev)
                                .on_click(move |checked, _, cx| {
                                    entity_dev.update(cx, |this, cx| {
                                        this.apply_develop = *checked;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Checkbox::new("gk-resize")
                                .label("Resize to 2048 px long edge")
                                .checked(resize_en)
                                .on_click(move |checked, _, cx| {
                                    entity_res.update(cx, |this, cx| {
                                        this.resize_enabled = *checked;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(format!("Export {count}"))
                        .cancel_text("Cancel")
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    entity_ok.update(cx, |this, cx| {
                        this.start_simulated_export(count, cx);
                    });
                    true
                })
        });
    }

    fn start_simulated_export(&mut self, total: usize, cx: &mut Context<Self>) {
        self.export_running = true;
        self.export_done = 0;
        self.export_total = total.max(1);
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
                            let dest = this.dest_input.read(cx).value();
                            let fmt = this
                                .format_select
                                .read(cx)
                                .selected_value()
                                .copied()
                                .unwrap_or("JPEG");
                            this.status_note = Some(format!(
                                "Exported {total} photos to {dest} ({fmt})"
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

    fn render_grid_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let cols = self.grid_columns.max(1);
        let theme = cx.theme().clone();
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
                            .border_color(if selected { theme.primary } else { theme.border })
                            .bg(if selected { theme.accent } else { theme.secondary })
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
                                    .bg(rgb(0x0b0d10))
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
                                                .bg(theme.primary)
                                                .text_color(theme.primary_foreground)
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
                                } else if mods.secondary(cx) {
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
                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    if !this.selected_indices.contains(&idx) {
                                        this.selected_indices.clear();
                                        this.selected_indices.insert(idx);
                                        this.anchor_index = Some(idx);
                                        cx.notify();
                                    }
                                }),
                            )
                            .context_menu({
                                let n = self.selected_indices.len().max(1);
                                move |menu, _, _| {
                                    let label = if n == 1 {
                                        "Export photo…".to_owned()
                                    } else {
                                        format!("Export {n} selected photos…")
                                    };
                                    menu.menu(label, Box::new(OpenExport))
                                        .separator()
                                        .menu("Copy Absolute Path", Box::new(CopyPath))
                                }
                            }),
                    );
                }
                row_div.into_any_element()
            })
            .collect()
    }
}

impl Render for GpuiKitProto {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let grid_w = (f32::from(viewport.width) - 240.0).max(220.0);
        self.grid_columns = ((grid_w - 24.0) / 196.0).floor().max(1.0) as usize;
        let row_count = self.thumbs.len().div_ceil(self.grid_columns);
        let album_name = self.albums[self.selected_album].name;
        let theme = cx.theme().clone();

        let header = div()
            .h(px(44.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .bg(theme.secondary)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Pictures › 2026 › {album_name}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{} photos · {} selected",
                                self.thumbs.len(),
                                self.selected_indices.len()
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("mode-grid")
                            .label("Grid")
                            .when(self.view_mode == ViewMode::Grid, |b| b.primary())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.view_mode = ViewMode::Grid;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("mode-map")
                            .label("Map")
                            .when(self.view_mode == ViewMode::Map, |b| b.primary())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.view_mode = ViewMode::Map;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("dev-toggle")
                            .label(if self.developed { "Developed" } else { "Baseline" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.developed = !this.developed;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("hdr-export")
                            .primary()
                            .label("Export…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let n = this.selected_indices.len().max(1);
                                this.open_export_dialog(n, window, cx);
                            })),
                    ),
            );

        let mut sidebar = div()
            .w(px(220.0))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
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
                    .id(("album", i))
                    .pl(px(8.0 + album.depth as f32 * 14.0))
                    .pr_2()
                    .py_1()
                    .rounded_sm()
                    .text_sm()
                    .cursor_pointer()
                    .bg(if active { theme.sidebar_accent } else { theme.sidebar })
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(format!("{prefix}{}", album.name))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(album.count.to_string()),
                    )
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
                .bg(rgb(0x0b0d10))
                .context_menu({
                    let total = self.thumbs.len();
                    move |menu, _, _| {
                        menu.menu(format!("Export all {total} photos…"), Box::new(ExportAll))
                    }
                })
                .child(
                    uniform_list("thumb-rows", row_count, cx.processor(Self::render_grid_rows))
                        .size_full()
                        .track_scroll(&self.grid_scroll)
                        .with_sizing_behavior(ListSizingBehavior::Auto),
                )
                .into_any_element(),
            ViewMode::Map => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(rgb(0x0b0d10))
                .child(img(self.map_image.clone()).size_full())
                .into_any_element(),
        };

        let status_bar = div()
            .h(px(30.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .bg(theme.secondary)
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .child(if self.export_running {
                format!("Exporting… {}/{} photos", self.export_done, self.export_total)
            } else if let Some(note) = &self.status_note {
                note.clone()
            } else {
                "gpui-kit 0.11 · Right-click tiles or background to export".to_owned()
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(self.export_running, |d| {
                        let pct = (self.export_done as f32 / self.export_total.max(1) as f32) * 100.0;
                        d.child(div().w(px(120.0)).child(Progress::new("exp-prog").value(pct)))
                    })
                    .child(
                        Button::new("details-btn")
                            .ghost()
                            .label(if self.show_details { "details ▾" } else { "details ▴" })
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
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &OpenExport, window, cx| {
                let n = this.selected_indices.len().max(1);
                this.open_export_dialog(n, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExportAll, window, cx| {
                let n = this.thumbs.len();
                this.open_export_dialog(n, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| {
                this.status_note = Some("Copied path to clipboard".to_owned());
                cx.notify();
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
            .when(!cfg!(target_os = "macos"), |d| {
                d.child(
                    div()
                        .flex_none()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(self.menu_bar.clone()),
                )
            })
            .child(header)
            .child(div().flex_1().min_h_0().flex().child(sidebar).child(main_area))
            .child(status_bar)
            .when(self.show_details, |d| {
                d.child(
                    div()
                        .absolute()
                        .right_4()
                        .bottom(px(36.0))
                        .w(px(360.0))
                        .p_3()
                        .rounded_lg()
                        .bg(theme.popover)
                        .text_color(theme.popover_foreground)
                        .border_1()
                        .border_color(theme.border)
                        .occlude()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .mb_2()
                                .child("Activity Details"),
                        )
                        .child(div().text_xs().text_color(theme.muted_foreground).child(
                            if self.export_running {
                                format!(
                                    "Export job running: {}/{} photos",
                                    self.export_done, self.export_total
                                )
                            } else if self.export_total > 0 {
                                format!("Last export finished: {} photos", self.export_total)
                            } else {
                                "No background jobs yet.".to_owned()
                            },
                        )),
                )
            })
    }
}

fn make_photo_thumb(index: usize) -> Arc<RenderImage> {
    let (w, h) = (160_u32, 120_u32);
    let mut img = RgbaImage::new(w, h);
    let hue = (index * 37) % 256;
    for (x, y, px_out) in img.enumerate_pixels_mut() {
        let r = ((x * 220 / w) as usize + hue / 3).min(255) as u8;
        let g = ((y * 200 / h) as usize + (255 - hue) / 3).min(255) as u8;
        let b = (80 + (hue * 2 / 3)).min(255) as u8;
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
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let build_app_menus = || {
                vec![
                    Menu {
                        name: "File".into(),
                        items: vec![
                            MenuItem::action("Export Selected…", OpenExport),
                            MenuItem::action("Export All…", ExportAll),
                            MenuItem::action("Quit", Quit),
                        ],
                        disabled: false,
                    },
                    Menu {
                        name: "View".into(),
                        items: vec![
                            MenuItem::action("Developed / Baseline", ToggleDeveloped),
                            MenuItem::action("Activity Details", ToggleDetails),
                        ],
                        disabled: false,
                    },
                ]
            };
            GlobalState::global_mut(cx)
                .set_app_menus(build_app_menus().into_iter().map(Menu::owned).collect());
            let mut os_menus = Vec::new();
            if cfg!(target_os = "macos") {
                os_menus.push(Menu {
                    name: "Rekesz Proto".into(),
                    items: vec![
                        MenuItem::os_submenu("Services", SystemMenuType::Services),
                        MenuItem::separator(),
                        MenuItem::action("Quit Rekesz Proto", Quit),
                    ],
                    disabled: false,
                });
            }
            os_menus.extend(build_app_menus());
            cx.set_menus(os_menus);
            let bounds = Bounds::centered(None, size(px(1040.0), px(680.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Rekesz Prototype — gpui-kit 0.11".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| GpuiKitProto::new(window, cx)),
            )
            .expect("open window");
            cx.activate(true);
        });
}
