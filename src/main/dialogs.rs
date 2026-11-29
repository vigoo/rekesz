//! Modal dialogs: Settings, Cache Statistics, and Lightroom Import.

use super::*;
use std::sync::atomic::Ordering;

impl PictureBrowser {
    pub(crate) fn open_settings(
        &mut self,
        _: &OpenSettings,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A move card is modal: an accelerator behind it does nothing.
        if self.album_move.dialog.is_some() {
            return;
        }
        self.settings_draft = Some(self.settings.clone());
        self.show_cache_statistics = false;
        self.settings_status = None;
        self.settings_search.clear();
        self.show_file_menu = false;
        cx.notify();
    }

    pub(crate) fn open_cache_statistics(
        &mut self,
        _: &OpenCacheStatistics,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.album_move.dialog.is_some() {
            return;
        }
        self.show_cache_statistics(cx);
    }

    pub(crate) fn show_cache_statistics(&mut self, cx: &mut Context<Self>) {
        self.show_cache_statistics = true;
        self.settings_draft = None;
        self.show_file_menu = false;
        self.refresh_disk_cache_usage(cx);
    }

    pub(crate) fn refresh_disk_cache_usage(&mut self, cx: &mut Context<Self>) {
        self.cache_usage_generation = self.cache_usage_generation.wrapping_add(1);
        let generation = self.cache_usage_generation;
        self.cache_usage_loading = true;
        self.disk_cache_usage = None;
        cx.notify();
        let pipeline = self.render_pipeline.clone();
        let cache_root = self.settings.cache_root.clone();
        let map_usage_task = cx
            .background_executor()
            .spawn(async move { compute_map_cache_usage(&cache_root) });
        cx.spawn(async move |this, cx| {
            let map_usage = map_usage_task.await;
            this.update(cx, |this, cx| {
                if this.cache_usage_generation == generation {
                    this.cached_map_cache_usage = Some(map_usage);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        let usage = cx
            .background_executor()
            .spawn(async move { pipeline.disk_cache_usage().map_err(Arc::<str>::from) });
        cx.spawn(async move |this, cx| {
            let usage = usage.await;
            this.update(cx, |this, cx| {
                if this.cache_usage_generation == generation {
                    this.disk_cache_usage = Some(usage);
                    this.cache_usage_loading = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn map_cache_usage(&self) -> u64 {
        if let Some(usage) = self.cached_map_cache_usage {
            usage
        } else if self.cache_usage_loading {
            0
        } else {
            compute_map_cache_usage(&self.settings.cache_root)
        }
    }

    pub(crate) fn clear_map_cache(&mut self, cx: &mut Context<Self>) {
        if self.map_cache_clearing {
            return;
        }
        let path = self.settings.cache_root.join("map/ambient.sqlite3");
        let epoch = self.map_render_epoch.wrapping_add(1);
        self.map_render_epoch = epoch;
        self.map_render_generation.store(epoch, Ordering::Release);
        self.map_network_stats = Default::default();
        self.map_render = MapRenderState::Empty;
        self.map_job = None;
        self.map_cache_clearing = true;
        self.settings_status = Some("Clearing downloaded map tiles…".to_owned());
        cx.notify();
        let retry_executor = cx.background_executor().clone();
        let render_busy = Arc::clone(&self.map_render_busy);
        let clearing = cx.background_executor().spawn(async move {
            let _render_guard = loop {
                if render_busy
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    break AtomicFlagGuard(Arc::clone(&render_busy));
                }
                retry_executor.timer(Duration::from_millis(16)).await;
            };
            for candidate in [
                path.clone(),
                path.with_extension("sqlite3-wal"),
                path.with_extension("sqlite3-shm"),
            ] {
                match std::fs::remove_file(candidate) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(format!("Could not clear map cache: {error}")),
                }
            }
            Ok::<_, String>(())
        });
        cx.spawn(async move |this, cx| {
            let result = clearing.await;
            this.update(cx, |this, cx| {
                this.map_cache_clearing = false;
                if result.is_ok() {
                    this.cached_map_cache_usage = Some(0);
                }
                this.settings_status = Some(match result {
                    Ok(()) => "Downloaded map tiles cleared.".to_owned(),
                    Err(error) => error,
                });
                if this.show_cache_statistics {
                    this.refresh_disk_cache_usage(cx);
                }
                if this.directory_view_mode == DirectoryViewMode::Map {
                    this.request_map_render(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn clear_render_disk_cache(&mut self, cx: &mut Context<Self>) {
        let renderer = self.render_pipeline.clone();
        self.settings_status = Some("Clearing persistent image cache…".to_owned());
        cx.notify();
        let clearing = cx
            .background_executor()
            .spawn(async move { renderer.clear_disk_cache() });
        cx.spawn(async move |this, cx| {
            let result = clearing.await;
            this.update(cx, |this, cx| {
                this.settings_status = Some(match result {
                    Ok(()) => "Persistent image cache cleared.".to_owned(),
                    Err(error) => format!("Could not clear persistent image cache: {error}"),
                });
                if this.show_cache_statistics {
                    this.refresh_disk_cache_usage(cx);
                }
                cx.notify();
            })?;
            Ok::<_, anyhow::Error>(())
        })
        .detach();
    }

    pub(crate) fn save_settings(&mut self, cx: &mut Context<Self>) {
        let Some(mut draft) = self.settings_draft.clone() else {
            return;
        };
        if draft.raw_parallelism > draft.job_parallelism {
            draft.raw_parallelism = draft.job_parallelism;
        }
        if draft.face_workers > draft.job_parallelism {
            draft.face_workers = draft.job_parallelism;
        }
        match config::save(&self.settings_path, &draft) {
            Ok(()) => {
                let purge_face_crops = self.settings.face_crop_disk_cache
                    == config::FaceCropDiskCachePolicy::Disk
                    && draft.face_crop_disk_cache == config::FaceCropDiskCachePolicy::MemoryOnly;
                let cache_size_changed = draft.image_cache_size != self.settings.image_cache_size;
                // Publish the stricter policy before starting the purge. Any
                // scheduler work racing the clear immediately stops both disk
                // reads and writes for face crops and cannot repopulate it.
                self.face_crop_disk_cache_enabled.store(
                    draft.face_crop_disk_cache == config::FaceCropDiskCachePolicy::Disk,
                    Ordering::Release,
                );
                self.previews.set_capacity(draft.image_cache_size);
                self.raw_previews.set_capacity(draft.image_cache_size);
                self.thumbnails
                    .set_capacity(draft.image_cache_size.saturating_mul(16).max(64));
                self.render_pipeline
                    .set_source_cache_capacity(draft.image_cache_size);
                self.pair_preference = draft.pair_preference.into();
                self.settings = draft;
                self.settings_draft = None;
                self.settings_search.clear();
                self.settings_status = Some(if cache_size_changed {
                    "Settings saved. Image cache size applied immediately; restart Rekesz to apply service and library changes."
                } else {
                    "Settings saved. Restart Rekesz to apply service and library changes."
                }.into());
                if self.directory_view_mode == DirectoryViewMode::Map {
                    self.request_map_render(cx);
                }
                // Face-crop cache keys deliberately contain no separate privacy-policy
                // generation. Purge the shared derivative cache on the stricter
                // transition so a crop written under Disk can never be read later.
                if purge_face_crops {
                    self.clear_render_disk_cache(cx);
                }
            }
            Err(error) => {
                self.settings_status = Some(format!("Could not save settings: {error:#}"))
            }
        }
        cx.notify();
    }

    pub(crate) fn adjust_setting(
        &mut self,
        field: SettingsNumber,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = &mut self.settings_draft else {
            return;
        };
        let value = match field {
            SettingsNumber::ImageCacheSize => &mut draft.image_cache_size,
            SettingsNumber::JobParallelism => &mut draft.job_parallelism,
            SettingsNumber::RawParallelism => &mut draft.raw_parallelism,
            SettingsNumber::FaceWorkers => &mut draft.face_workers,
            SettingsNumber::FaceMemoryMiB => {
                let mib = 1024 * 1024;
                let current = draft.face_worker_memory_bytes.div_ceil(mib).max(64);
                draft.face_worker_memory_bytes =
                    current.saturating_add_signed(delta as i64).max(64) * mib;
                cx.notify();
                return;
            }
            SettingsNumber::MapCacheGiB => {
                let gib = 1024_u64.pow(3);
                let current = draft.map_cache_bytes.div_ceil(gib).max(1);
                draft.map_cache_bytes = current.saturating_add_signed(delta as i64).max(1) * gib;
                cx.notify();
                return;
            }
        };
        *value = value.saturating_add_signed(delta).max(1);
        if draft.raw_parallelism > draft.job_parallelism {
            draft.raw_parallelism = draft.job_parallelism;
        }
        if draft.face_workers > draft.job_parallelism {
            draft.face_workers = draft.job_parallelism;
        }
        cx.notify();
    }

    pub(crate) fn choose_settings_directory(&mut self, choose_root: bool, cx: &mut Context<Self>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                if choose_root {
                    "Choose picture library"
                } else {
                    "Choose cache directory"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let path = match selection.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            if let Some(path) = path {
                this.update(cx, |this, cx| {
                    if let Some(draft) = &mut this.settings_draft {
                        if choose_root {
                            draft.root = path;
                        } else {
                            draft.cache_root = path;
                        }
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn import_lightroom(
        &mut self,
        _: &ImportLightroom,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A move card is modal: an accelerator behind it does nothing.
        if self.album_move.dialog.is_some() || self.lightroom_import_in_flight {
            return;
        }
        self.lightroom_import_in_flight = true;
        self.show_file_menu = false;
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Lightroom catalog".into()),
        });
        let root = self.model.node(self.model.root()).path.to_path_buf();
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let catalog_path = match selection.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(catalog_path) = catalog_path else {
                this.update(cx, |this, cx| {
                    this.lightroom_import_in_flight = false;
                    cx.notify();
                })
                .ok();
                return;
            };
            let can_proceed = this
                .update(cx, |this, cx| {
                    if this.album_move.dialog.is_some() {
                        this.lightroom_import_in_flight = false;
                        cx.notify();
                        return false;
                    }
                    this.lightroom_import_dialog = Some(LightroomImportDialog {
                        path: catalog_path.clone(),
                        state: LightroomImportState::Running,
                    });
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !can_proceed {
                return;
            }
            let work = this
                .update(cx, |this, cx| {
                    let id = this.work.start(format!(
                        "Importing Lightroom catalog {}…",
                        path_display_name(&catalog_path)
                    ));
                    cx.notify();
                    id
                })
                .ok()
                .unwrap_or_default();
            let import_root = root.clone();
            let import_catalog = catalog_path.clone();
            let result = background
                .spawn(async move {
                    let report = catalog::import_lightroom(&import_root, &import_catalog)?;
                    let recipes = catalog::load_recipes(&import_root)?;
                    Ok::<_, anyhow::Error>((report, recipes))
                })
                .await;
            this.update(cx, |this, cx| {
                this.lightroom_import_in_flight = false;
                this.work.finish(work);
                match result {
                    Ok((report, recipes)) => {
                        this.recipes = Some(Arc::new(recipes));
                        this.lightroom_import_dialog = Some(LightroomImportDialog {
                            path: catalog_path.clone(),
                            state: LightroomImportState::Succeeded {
                                images: report.matched_files,
                                recipes: report.imported_recipes,
                                faces: report.imported_faces,
                            },
                        });
                        if this.directory_view_mode == DirectoryViewMode::People {
                            this.refresh_people_page(cx);
                        }
                        this.previews.clear();
                        this.raw_previews.clear();
                        this.thumbnails.clear();
                        if this.map_card.is_some() {
                            this.request_map_card_thumbnail(cx);
                        }
                    }
                    Err(error) => {
                        let message: Arc<str> = Arc::from(format!("{error:#}"));
                        eprintln!("cannot import Lightroom catalog: {message}");
                        this.lightroom_import_dialog = Some(LightroomImportDialog {
                            path: catalog_path.clone(),
                            state: LightroomImportState::Failed(message),
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn render_settings_dialog(
        &self,
        draft: AppSettings,
        status: Option<String>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let preference = draft.pair_preference;
        let visible = |category: &'static str, title: &'static str| -> bool {
            self.settings_row_visible(category, title)
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::rgba(ui::SCRIM))
            .flex()
            .flex_col()
            .p_4()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("settings-dialog-panel")
                            .debug_selector(|| "#settings-dialog-panel".to_owned())
                            .w(px(780.0))
                            .max_h(px(860.0))
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .p_5()
                            .rounded_md()
                            .bg(rgb(ui::DIALOG))
                            .text_color(rgb(ui::TEXT))
                            .border_1()
                            .border_color(rgb(ui::DIALOG_BORDER))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .mb_3()
                                    .child("Settings"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .gap_4()
                                    .min_w_0()
                                    .child({
                                        // Category sidebar (Stage 5): filters
                                        // the rows; search matches across
                                        // all pages.
                                        let categories: &[(&'static str, &'static str)] = &[
                                            ("library", "Library"),
                                            ("performance", "Performance"),
                                            ("faces", "Faces"),
                                            ("map", "Map"),
                                            ("import", "Import"),
                                        ];
                                        let mut sidebar = div()
                                            .w(px(170.0))
                                            .flex_none()
                                            .h_full()
                                            .flex()
                                            .flex_col()
                                            .gap_1();
                                        for (category_index, (name, label)) in
                                            categories.iter().enumerate()
                                        {
                                            let active = self.settings_category == *name;
                                            sidebar = sidebar.child(
                                                div()
                                                    .id(("settings-category", category_index))
                                                    .debug_selector(move || {
                                                        format!("#settings-category-{name}")
                                                    })
                                                    .px_2()
                                                    .py_1()
                                                    .rounded_sm()
                                                    .text_sm()
                                                    .cursor_pointer()
                                                    .when(active, |this| {
                                                        this.bg(rgb(ui::ACCENT_SURFACE))
                                                    })
                                                    .when(!active, |this| {
                                                        this.hover(|this| {
                                                            this.bg(rgb(ui::DEFAULT_SURFACE))
                                                        })
                                                    })
                                                    .text_color(rgb(if active {
                                                        ui::TEXT_EMPHASIS
                                                    } else {
                                                        ui::TEXT_DIM
                                                    }))
                                                    .child(*label)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.settings_category = *name;
                                                            cx.notify();
                                                        },
                                                    )),
                                            );
                                        }
                                        sidebar = sidebar.child(
                                            div()
                                                .id("settings-search")
                                                .debug_selector(|| {
                                                    "#settings-search".to_owned()
                                                })
                                                .mt_3()
                                                .px_2()
                                                .py_1()
                                                .rounded_sm()
                                                .text_sm()
                                                .bg(rgb(ui::DEFAULT_SURFACE))
                                                .border_1()
                                                .border_color(rgb(ui::BORDER_STRONG))
                                                .cursor_text()
                                                .track_focus(&self.settings_search_focus)
                                                .on_click(cx.listener(
                                                    |this, _, window, cx| {
                                                        window.focus(
                                                            &this.settings_search_focus,
                                                        );
                                                        cx.notify();
                                                    },
                                                ))
                                                .on_key_down(cx.listener(
                                                    |this,
                                                     event: &gpui::KeyDownEvent,
                                                     _window,
                                                     cx| {
                                                        let key =
                                                            event.keystroke.key.as_str();
                                                        match key {
                                                            "backspace" => {
                                                                this.settings_search.pop();
                                                            }
                                                            "space" => {
                                                                this.settings_search
                                                                    .push(' ');
                                                            }
                                                            key if key.chars().count() == 1
                                                                && !event
                                                                    .keystroke
                                                                    .modifiers
                                                                    .control
                                                                && !event
                                                                    .keystroke
                                                                    .modifiers
                                                                    .alt
                                                                && !event
                                                                    .keystroke
                                                                    .modifiers
                                                                    .platform =>
                                                            {
                                                                this.settings_search
                                                                    .push_str(key);
                                                            }
                                                            _ => {
                                                                return;
                                                            }
                                                        }
                                                        // Consumed before the
                                                        // root plain-letter
                                                        // shortcuts see it.
                                                        cx.stop_propagation();
                                                        cx.notify();
                                                    },
                                                ))
                                                .child(if self.settings_search.is_empty() {
                                                    div()
                                                        .text_color(rgb(ui::TEXT_FAINT))
                                                        .child("Search settings…")
                                                } else {
                                                    div()
                                                        .truncate()
                                                        .child(self.settings_search.clone())
                                                }),
                                        );
                                        sidebar
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .min_h_0()
                                            .relative()
                                            .child(
                                                div()
                                                    .id("settings-rows")
                                                    .debug_selector(|| {
                                                        "#settings-rows".to_owned()
                                                    })
                                                    .size_full()
                                                    .overflow_y_scroll()
                                                    .track_scroll(&self.settings_scroll)
                                                    .pr_3()
                                            .when(
                                                visible("library", "Picture library"),
                                                |rows| {
                                                    rows.child(
                                                        div()
                                                            .py_2()
                                                            .border_b_1()
                                                            .border_color(rgb(ui::ROW_DIVIDER))
                                                            .child("Picture library")
                                                            .child(
                                                                div()
                                                                    .mt_1()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .mr_2()
                                                                            .truncate()
                                                                            .text_sm()
                                                                            .text_color(rgb(ui::CHIP_TEXT))
                                                                            .child(
                                                                                draft.root.to_string_lossy().into_owned(),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .id("settings-browse-root")
                                                                            .debug_selector(|| {
                                                                                "#settings-browse-root".to_owned()
                                                                            })
                                                                            .px_3()
                                                                            .py_1()
                                                                            .rounded_sm()
                                                                            .bg(rgb(ui::CONTROL_SURFACE))
                                                                            .hover(|this| this.bg(rgb(ui::CONTROL_HOVER)))
                                                                            .cursor_pointer()
                                                                            .child("Browse…")
                                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                                this.choose_settings_directory(true, cx);
                                                                            })),
                                                                    ),
                                                            ),
                                                    )
                                                },
                                            )

                                            .when(
                                                visible("performance", "Image cache entries"),
                                                |rows| {
                                                    rows.child(settings_number_row(
                                                        "image-cache-size",
                                                        "Image cache entries",
                                                        draft.image_cache_size,
                                                        SettingsNumber::ImageCacheSize,
                                                        cx,
                                                    ))
                                                },
                                            )

                                            .when(
                                                visible("performance", "Worker threads"),
                                                |rows| {
                                                    rows.child(settings_number_row(
                                                        "job-parallelism",
                                                        "Worker threads",
                                                        draft.job_parallelism,
                                                        SettingsNumber::JobParallelism,
                                                        cx,
                                                    ))
                                                },
                                            )

                                            .when(
                                                visible("performance", "RAW worker threads"),
                                                |rows| {
                                                    rows.child(settings_number_row(
                                                        "raw-parallelism",
                                                        "RAW worker threads",
                                                        draft.raw_parallelism,
                                                        SettingsNumber::RawParallelism,
                                                        cx,
                                                    ))
                                                },
                                            )

                                            .when(
                                                visible("faces", "Face-analysis workers"),
                                                |rows| {
                                                    rows.child(settings_number_row(
                                                        "face-workers",
                                                        "Face-analysis workers",
                                                        draft.face_workers,
                                                        SettingsNumber::FaceWorkers,
                                                        cx,
                                                    ))
                                                },
                                            )

                                            .when(
                                                visible(
                                                    "faces",
                                                    "Face worker memory allowance (MiB)",
                                                ),
                                                |rows| {
                                                    rows.child(settings_number_row(
                                                        "face-memory-mib",
                                                        "Face worker memory allowance (MiB)",
                                                        draft.face_worker_memory_bytes
                                                            .div_ceil(1024 * 1024)
                                                            as usize,
                                                        SettingsNumber::FaceMemoryMiB,
                                                        cx,
                                                    ))
                                                },
                                            )

                                            .when(
                                                visible("faces", "Automatic face analysis"),
                                                |rows| {
                                                    let enabled = draft.automatic_face_analysis;
                                                    rows.child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .py_2()
                                                            .border_b_1()
                                                            .border_color(rgb(ui::ROW_DIVIDER))
                                                            .child("Automatic face analysis")
                                                            .child(
                                                                ui::segmented_track(
                                                                    "settings-automatic-face-analysis",
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-automatic-face-analysis-enabled",
                                                                        "Enabled",
                                                                        enabled,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.automatic_face_analysis = true;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-automatic-face-analysis-disabled",
                                                                        "Disabled",
                                                                        !enabled,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.automatic_face_analysis = false;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                ),
                                                            ),
                                                    )
                                                },
                                            )

                                            .when(
                                                visible("faces", "Face-crop disk cache"),
                                                |rows| {
                                                    let memory_only = draft.face_crop_disk_cache
                                                        == config::FaceCropDiskCachePolicy::MemoryOnly;
                                                    rows.child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .py_2()
                                                            .border_b_1()
                                                            .border_color(rgb(ui::ROW_DIVIDER))
                                                            .child("Face-crop disk cache")
                                                            .child(
                                                                ui::segmented_track(
                                                                    "settings-face-crop-disk-cache",
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-face-crop-disk-cache-memory",
                                                                        "Memory only",
                                                                        memory_only,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.face_crop_disk_cache =
                                                                                    config::FaceCropDiskCachePolicy::MemoryOnly;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-face-crop-disk-cache-disk",
                                                                        "Local disk",
                                                                        !memory_only,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.face_crop_disk_cache =
                                                                                    config::FaceCropDiskCachePolicy::Disk;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                ),
                                                            ),
                                                    )
                                                },
                                            )

                                            .when(
                                                visible("map", "Downloaded map cache (GiB)"),
                                                |rows| {
                                                    rows.child(settings_number_row(
                                                        "map-cache-gib",
                                                        "Downloaded map cache (GiB)",
                                                        draft.map_cache_bytes.div_ceil(1024_u64.pow(3)) as usize,
                                                        SettingsNumber::MapCacheGiB,
                                                        cx,
                                                    ))
                                                },
                                            )

                                            .when(
                                                visible("map", "Online map detail"),
                                                |rows| {
                                                    let enabled = draft.online_map_permission
                                                        == config::OnlineMapPermission::Enabled;
                                                    let disabled = draft.online_map_permission
                                                        == config::OnlineMapPermission::Disabled;
                                                    rows.child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .py_2()
                                                            .border_b_1()
                                                            .border_color(rgb(ui::ROW_DIVIDER))
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .pr_3()
                                                                    .child("Online map detail")
                                                                    .child(
                                                                        div()
                                                                            .mt_1()
                                                                            .text_xs()
                                                                            .text_color(rgb(ui::STATUS_TEXT))
                                                                            .child("When enabled, only visible tile coordinates are sent to OpenFreeMap. Photos and metadata never leave Rekesz."),
                                                                    ),
                                                            )
                                                            .child(
                                                                ui::segmented_track(
                                                                    "settings-online-map",
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-online-map-offline",
                                                                        "Keep offline",
                                                                        disabled,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.online_map_permission =
                                                                                    config::OnlineMapPermission::Disabled;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-online-map-enabled",
                                                                        "Enabled",
                                                                        enabled,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.online_map_permission =
                                                                                    config::OnlineMapPermission::Enabled;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                ),
                                                            ),
                                                    )
                                                },
                                            )

                                            .when(
                                                visible("map", "Grid/Map switcher"),
                                                |rows| {
                                                    let in_header = draft.map_switcher_placement
                                                        == config::MapSwitcherPlacement::Header;
                                                    rows.child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .py_2()
                                                            .border_b_1()
                                                            .border_color(rgb(ui::ROW_DIVIDER))
                                                            .child("Grid/Map switcher")
                                                            .child(
                                                                ui::segmented_track(
                                                                    "settings-map-switcher-placement",
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-map-switcher-placement-header",
                                                                        "Top header",
                                                                        in_header,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.map_switcher_placement =
                                                                                    config::MapSwitcherPlacement::Header;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-map-switcher-placement-floating",
                                                                        "Bottom floating",
                                                                        !in_header,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.map_switcher_placement =
                                                                                    config::MapSwitcherPlacement::Floating;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                ),
                                                            ),
                                                    )
                                                },
                                            )

                                            .when(
                                                visible("import", "RAW/JPEG pair preference"),
                                                |rows| {
                                                    let prefer_raw =
                                                        preference == config::PairPreference::Raw;
                                                    rows.child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .py_2()
                                                            .border_b_1()
                                                            .border_color(rgb(ui::ROW_DIVIDER))
                                                            .child("RAW/JPEG pair preference")
                                                            .child(
                                                                ui::segmented_track(
                                                                    "settings-pair-preference",
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-pair-preference-raw",
                                                                        "RAW",
                                                                        prefer_raw,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.pair_preference =
                                                                                    config::PairPreference::Raw;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    ui::segmented_option(
                                                                        "settings-pair-preference-jpeg",
                                                                        "JPEG",
                                                                        !prefer_raw,
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            if let Some(draft) = &mut this.settings_draft {
                                                                                draft.pair_preference =
                                                                                    config::PairPreference::Jpeg;
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    )),
                                                                ),
                                                            ),
                                                    )
                                                },
                                            )

                                            .when(
                                                visible("library", "Cache directory"),
                                                |rows| {
                                                    rows.child(
                                                        div()
                                                            .py_2()
                                                            .child("Cache directory")
                                                            .child(
                                                                div()
                                                                    .mt_1()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .mr_2()
                                                                            .truncate()
                                                                            .text_sm()
                                                                            .text_color(rgb(ui::CHIP_TEXT))
                                                                            .child(
                                                                                draft.cache_root.to_string_lossy().into_owned(),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .id("settings-browse-cache")
                                                                            .debug_selector(|| {
                                                                                "#settings-browse-cache".to_owned()
                                                                            })
                                                                            .px_3()
                                                                            .py_1()
                                                                            .rounded_sm()
                                                                            .bg(rgb(ui::CONTROL_SURFACE))
                                                                            .hover(|this| this.bg(rgb(ui::CONTROL_HOVER)))
                                                                            .cursor_pointer()
                                                                            .child("Browse…")
                                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                                this.choose_settings_directory(false, cx);
                                                                            })),
                                                                    ),
                                                            ),
                                                    )
                                                },
                                            ),

                                            )
                                            .child(self.render_settings_scrollbar(cx)),
                                    ),
                            )
                            .child(
                                // The footer stays INSIDE the panel border
                                // (user-reported bug: it floated below the
                                // dialog).
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .mt_3()
                                    .pt_3()
                                    .border_t_1()
                                    .border_color(rgb(ui::ROW_DIVIDER))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .text_sm()
                                            .text_color(rgb(ui::STATUS_TEXT))
                                            .child(status.unwrap_or_default()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .id("settings-cancel")
                                                    .debug_selector(|| {
                                                        "#settings-cancel".to_owned()
                                                    })
                                                    .tab_index(0)
                                                    .whitespace_nowrap()
                                                    .px_4()
                                                    .py_2()
                                                    .rounded_sm()
                                                    .bg(rgb(ui::CONTROL_SURFACE))
                                                    .hover(|this| this.bg(rgb(ui::CONTROL_HOVER)))
                                                    .cursor_pointer()
                                                    .child("Cancel")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.settings_draft = None;
                                                        this.settings_status = None;
                                                        this.settings_search.clear();
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .id("settings-save")
                                                    .debug_selector(|| {
                                                        "#settings-save".to_owned()
                                                    })
                                                    .tab_index(0)
                                                    .whitespace_nowrap()
                                                    .px_4()
                                                    .py_2()
                                                    .rounded_sm()
                                                    .bg(rgb(ui::PRIMARY_SURFACE))
                                                    .hover(|this| this.bg(rgb(ui::PRIMARY_HOVER)))
                                                    .cursor_pointer()
                                                    .child("Save")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.save_settings(cx);
                                                    })),
                                            ),
                                    ),
                            ),
                    ),
            )
    }

    /// A settings row renders when the search box matches its title (search
    /// spans every category) or, with an empty search, when its category page
    /// is the active one.
    pub(crate) fn settings_row_visible(&self, category: &'static str, title: &str) -> bool {
        let query = self.settings_search.trim().to_lowercase();
        if query.is_empty() {
            self.settings_category == category
        } else {
            title.to_lowercase().contains(&query)
        }
    }

    /// Thin scrollbar thumb for the settings dialog's row area. Position
    /// reflects the handle's offset; dragging it scrolls the rows.
    pub(crate) fn render_settings_scrollbar(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_scroll_handle_scrollbar(
            "settings-scrollbar",
            self.settings_scroll.clone(),
            ScrollbarTarget::Settings,
            cx,
        )
    }

    pub(crate) fn render_cache_statistics_dialog(
        &self,
        cx: &mut Context<PictureBrowser>,
    ) -> gpui::Div {
        let pipeline = self.render_pipeline.stats();
        let previews = self.previews.stats();
        let raw_previews = self.raw_previews.stats();
        let thumbnails = self.thumbnails.stats();
        let disk_usage = self.disk_cache_usage.clone();
        let map_cache = MapCacheStatistics {
            usage: self.map_cache_usage(),
            capacity: self.settings.map_cache_bytes,
            network: self.map_network_stats,
        };
        let requests = pipeline.cache_hits + pipeline.cache_misses;
        let hit_rate = if requests == 0 {
            "—".to_owned()
        } else {
            format!(
                "{:.1}%",
                pipeline.cache_hits as f64 * 100.0 / requests as f64
            )
        };
        let row = |label: &'static str, value: String| {
            div()
                .flex()
                .justify_between()
                .py_0p5()
                .text_sm()
                .child(label)
                .child(div().text_color(rgb(ui::CHIP_TEXT)).child(value))
        };
        let memory = |name: &'static str, stats: preview::PreviewCacheStats| {
            row(
                name,
                format!(
                    "{} / {} loaded · ~{} · {} loading · {} errors",
                    stats.loaded,
                    stats.capacity,
                    ui::format_bytes(stats.estimated_memory_bytes),
                    stats.loading,
                    stats.errors
                ),
            )
        };
        let total_memory_bytes = previews
            .estimated_memory_bytes
            .saturating_add(raw_previews.estimated_memory_bytes)
            .saturating_add(thumbnails.estimated_memory_bytes);
        let map_cache_fraction = cache_capacity_fraction(map_cache.usage, map_cache.capacity);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::rgba(ui::SCRIM))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(520.0))
                    .h(px(560.0))
                    .flex()
                    .flex_col()
                    .p_4()
                    .rounded_md()
                    .bg(rgb(ui::DIALOG))
                    .text_color(rgb(ui::TEXT))
                    .border_1()
                    .border_color(rgb(ui::DIALOG_BORDER))
                    .child(div().flex_none().text_xl().mb_2().child("Cache Statistics"))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("cache-statistics-body")
                                    .debug_selector(|| "#cache-statistics-body".to_owned())
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.cache_stats_scroll)
                                    .pr_3()
                                    .child(memory("Image previews", previews))
                                    .child(memory("RAW previews", raw_previews))
                                    .child(memory("Thumbnails", thumbnails))
                                    .child(row(
                                        "Estimated image memory",
                                        format!("~{}", ui::format_bytes(total_memory_bytes)),
                                    ))
                                    .child(
                                        div()
                                            .my_1()
                                            .border_t_1()
                                            .border_color(rgb(ui::ROW_DIVIDER)),
                                    )
                                    .child(render_disk_cache_usage(disk_usage))
                                    .child(
                                        div()
                                            .id("clear-persistent-image-cache")
                                            .debug_selector(|| {
                                                "#clear-persistent-image-cache".to_owned()
                                            })
                                            .mt_1()
                                            .px_3()
                                            .py_1()
                                            .rounded_sm()
                                            .bg(rgb(ui::DANGER_SURFACE))
                                            .hover(|this| this.bg(rgb(ui::DANGER_HOVER)))
                                            .cursor_pointer()
                                            .child("Clear Persistent Image Cache")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.clear_render_disk_cache(cx)
                                            })),
                                    )
                                    .child(
                                        div()
                                            .my_1()
                                            .border_t_1()
                                            .border_color(rgb(ui::ROW_DIVIDER)),
                                    )
                                    .child(row(
                                        "Downloaded map tiles",
                                        format!(
                                            "{} / {}",
                                            ui::format_bytes(map_cache.usage),
                                            ui::format_bytes(map_cache.capacity)
                                        ),
                                    ))
                                    .child(
                                        div()
                                            .id("map-cache-capacity-bar")
                                            .debug_selector(|| "#map-cache-capacity-bar".to_owned())
                                            .flex_none()
                                            .h(px(10.0))
                                            .w_full()
                                            .my_1()
                                            .relative()
                                            .overflow_hidden()
                                            .rounded_sm()
                                            .bg(rgb(ui::PANEL_SUNK))
                                            .child(
                                                div()
                                                    .absolute()
                                                    .top_0()
                                                    .bottom_0()
                                                    .left_0()
                                                    .w(relative(map_cache_fraction))
                                                    .debug_selector(|| {
                                                        "#map-cache-capacity-fill".to_owned()
                                                    })
                                                    .bg(if map_cache_fraction >= 0.9 {
                                                        rgb(ui::CAPACITY_WARN)
                                                    } else {
                                                        rgb(ui::PRIMARY_SURFACE)
                                                    }),
                                            ),
                                    )
                                    .child(row(
                                        "Map cache hits",
                                        map_cache.network.hits.to_string(),
                                    ))
                                    .child(row(
                                        "Map cache misses",
                                        map_cache.network.misses.to_string(),
                                    ))
                                    .child(row(
                                        "Map downloads",
                                        map_cache.network.downloads.to_string(),
                                    ))
                                    .child(row(
                                        "Map revalidations",
                                        map_cache.network.not_modified.to_string(),
                                    ))
                                    .child(row("Map errors", map_cache.network.errors.to_string()))
                                    .child(
                                        div()
                                            .id("clear-downloaded-map-tiles")
                                            .debug_selector(|| {
                                                "#clear-downloaded-map-tiles".to_owned()
                                            })
                                            .mt_1()
                                            .px_3()
                                            .py_1()
                                            .rounded_sm()
                                            .bg(rgb(ui::DANGER_SURFACE))
                                            .hover(|this| this.bg(rgb(ui::DANGER_HOVER)))
                                            .cursor_pointer()
                                            .child("Clear Downloaded Map Tiles")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.clear_map_cache(cx)
                                            })),
                                    )
                                    .child(
                                        div()
                                            .my_1()
                                            .border_t_1()
                                            .border_color(rgb(ui::ROW_DIVIDER)),
                                    )
                                    .child(row(
                                        "Persistent cache hits",
                                        pipeline.cache_hits.to_string(),
                                    ))
                                    .child(row(
                                        "Persistent cache misses",
                                        pipeline.cache_misses.to_string(),
                                    ))
                                    .child(row("Hit rate", hit_rate))
                                    .child(row("Writes", pipeline.cache_writes.to_string()))
                                    .child(row("Bypasses", pipeline.cache_bypasses.to_string()))
                                    .child(row(
                                        "Read failures",
                                        pipeline.cache_read_failures.to_string(),
                                    ))
                                    .child(row(
                                        "Write failures",
                                        pipeline.failed_cache_writes.to_string(),
                                    ))
                                    .child(row(
                                        "Average lookup time",
                                        format!(
                                            "{} µs",
                                            pipeline.cache_lookup.average_nanos() / 1_000
                                        ),
                                    )),
                            )
                            .child(self.render_scroll_handle_scrollbar(
                                "cache-statistics-scrollbar",
                                self.cache_stats_scroll.clone(),
                                ScrollbarTarget::CacheStatistics,
                                cx,
                            )),
                    )
                    .child(
                        div().flex_none().mt_4().flex().justify_end().child(
                            div()
                                .id("cache-statistics-close")
                                .debug_selector(|| "#cache-statistics-close".to_owned())
                                .px_4()
                                .py_2()
                                .rounded_sm()
                                .bg(rgb(ui::PRIMARY_SURFACE))
                                .hover(|this| this.bg(rgb(ui::PRIMARY_HOVER)))
                                .cursor_pointer()
                                .child("Close")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_cache_statistics = false;
                                    cx.notify();
                                })),
                        ),
                    ),
            )
    }
}

pub(crate) fn render_lightroom_import_dialog(
    dialog: LightroomImportDialog,
    cx: &mut Context<PictureBrowser>,
) -> gpui::Div {
    let running = matches!(dialog.state, LightroomImportState::Running);
    let status = match &dialog.state {
        LightroomImportState::Running => "Reading and importing the Lightroom catalog…".to_owned(),
        LightroomImportState::Succeeded {
            images,
            recipes,
            faces,
        } => format!(
            "Import finished: {images} matched images, {recipes} develop recipes, {faces} faces."
        ),
        LightroomImportState::Failed(error) => format!("Import failed: {error}"),
    };
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(gpui::rgba(ui::SCRIM))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id("lightroom-import-dialog")
                .debug_selector(|| "#lightroom-import-dialog".to_owned())
                .w(px(620.0))
                .p_5()
                .rounded_md()
                .border_1()
                .border_color(rgb(ui::DIALOG_BORDER))
                .bg(rgb(ui::DIALOG))
                .text_color(rgb(ui::TEXT))
                .child(div().text_xl().mb_2().child("Import Lightroom Catalog"))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(rgb(ui::STATUS_TEXT))
                        .mb_4()
                        .child(dialog.path.to_string_lossy().into_owned()),
                )
                .child(status)
                .when(running, |panel| {
                    panel.child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(12.0))
                            .mt_4()
                            .rounded_sm()
                            .overflow_hidden()
                            .bg(rgb(ui::PANEL_SUNK))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(0.65))
                                    .bg(rgb(ui::PRIMARY_SURFACE)),
                            ),
                    )
                })
                .when(!running, |panel| {
                    panel.child(
                        div()
                            .id("close-lightroom-import-dialog")
                            .debug_selector(|| "#close-lightroom-import-dialog".to_owned())
                            .mt_4()
                            .px_4()
                            .py_2()
                            .rounded_sm()
                            .bg(rgb(ui::PRIMARY_SURFACE))
                            .hover(|this| this.bg(rgb(ui::PRIMARY_HOVER)))
                            .cursor_pointer()
                            .child("Close")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lightroom_import_dialog = None;
                                cx.notify();
                            })),
                    )
                }),
        )
}

fn settings_number_row(
    slug: &'static str,
    label: &'static str,
    value: usize,
    field: SettingsNumber,
    cx: &mut Context<PictureBrowser>,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .py_2()
        .border_b_1()
        .border_color(rgb(ui::ROW_DIVIDER))
        .child(label)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id(SharedString::from(format!("settings-minus-{slug}")))
                        .debug_selector(move || format!("#settings-minus-{slug}"))
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(ui::CONTROL_SURFACE))
                        .hover(|this| this.bg(rgb(ui::CONTROL_HOVER)))
                        .cursor_pointer()
                        .child("−")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.adjust_setting(field, -1, cx);
                        })),
                )
                .child(div().w(px(42.0)).text_center().child(value.to_string()))
                .child(
                    div()
                        .id(SharedString::from(format!("settings-plus-{slug}")))
                        .debug_selector(move || format!("#settings-plus-{slug}"))
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(ui::CONTROL_SURFACE))
                        .hover(|this| this.bg(rgb(ui::CONTROL_HOVER)))
                        .cursor_pointer()
                        .child("+")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.adjust_setting(field, 1, cx);
                        })),
                ),
        )
}

pub(crate) fn compute_map_cache_usage(cache_root: &std::path::Path) -> u64 {
    let path = cache_root.join("map/ambient.sqlite3");
    [
        path.clone(),
        path.with_extension("sqlite3-wal"),
        path.with_extension("sqlite3-shm"),
    ]
    .iter()
    .filter_map(|path| std::fs::metadata(path).ok())
    .map(|metadata| metadata.len())
    .sum()
}

pub(crate) fn cache_capacity_fraction(usage: u64, capacity: u64) -> f32 {
    if capacity == 0 {
        return 0.0;
    }
    (usage as f64 / capacity as f64).clamp(0.0, 1.0) as f32
}

fn render_disk_cache_usage(
    usage: Option<Result<rendering::pipeline::DiskCacheUsage, Arc<str>>>,
) -> gpui::Div {
    let Some(usage) = usage else {
        return div()
            .py_2()
            .text_color(rgb(ui::CHIP_TEXT))
            .child("Calculating disk cache usage…");
    };
    let Ok(usage) = usage else {
        return div()
            .py_2()
            .text_color(rgb(ui::ERROR_TEXT))
            .child(format!("Could not read disk cache: {}", usage.unwrap_err()));
    };
    let fraction = if usage.max_bytes == 0 {
        0.0
    } else {
        (usage.used_bytes as f32 / usage.max_bytes as f32).clamp(0.0, 1.0)
    };
    div()
        .py_1()
        .child(div().flex().justify_between().child("Disk cache").child(
            div().text_color(rgb(ui::CHIP_TEXT)).child(format!(
                "{} of {} ({:.1}%)",
                ui::format_bytes(usage.used_bytes),
                ui::format_bytes(usage.max_bytes),
                fraction * 100.0
            )),
        ))
        .child(
            div()
                .mt_2()
                .h(px(14.0))
                .w_full()
                .rounded_sm()
                .bg(rgb(ui::PANEL_SUNK))
                .border_1()
                .border_color(rgb(ui::DIALOG_BORDER))
                .child(
                    div()
                        .h_full()
                        .w(relative(fraction))
                        .rounded_sm()
                        .bg(rgb(ui::PRIMARY_HOVER)),
                ),
        )
        .child(
            div()
                .mt_1()
                .text_sm()
                .text_color(rgb(ui::STATUS_TEXT))
                .child(format!("{} cached derivatives", usage.entries)),
        )
}
