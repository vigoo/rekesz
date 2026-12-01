//! Map view rendering, marker clustering, photo card, and camera interaction.

use super::*;

impl PictureBrowser {
    pub(crate) fn set_online_map_permission(
        &mut self,
        permission: config::OnlineMapPermission,
        cx: &mut Context<Self>,
    ) {
        let mut settings = self.settings.clone();
        settings.online_map_permission = permission;
        match config::save(&self.settings_path, &settings) {
            Ok(()) => {
                self.settings = settings;
                if let Some(draft) = &mut self.settings_draft {
                    draft.online_map_permission = permission;
                }
                self.settings_status = None;
                if self.directory_view_mode == DirectoryViewMode::Map {
                    self.request_map_render(cx);
                }
            }
            Err(error) => {
                self.settings_status =
                    Some(format!("Could not save online map setting: {error:#}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn render_map_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected_images = self.selected_images();
        let total = selected_images.len();
        let can_show_recursively = self.recursive_grid.is_none()
            && self
                .model
                .loaded(self.selected)
                .is_some_and(|contents| !contents.children.is_empty());
        let located_images = self.selected_located_images();
        let coordinates = located_images
            .iter()
            .map(|(_, coordinate)| *coordinate)
            .collect::<Vec<_>>();
        let located = coordinates.len();
        let mut cluster_hasher = std::collections::hash_map::DefaultHasher::new();
        self.selected.hash(&mut cluster_hasher);
        for (index, coordinate) in &located_images {
            index.hash(&mut cluster_hasher);
            coordinate.latitude().to_bits().hash(&mut cluster_hasher);
            coordinate.longitude().to_bits().hash(&mut cluster_hasher);
        }
        let cluster_key = cluster_hasher.finish();
        let rebuild_clusters = self
            .map_clusters
            .borrow()
            .as_ref()
            .is_none_or(|(cached_key, _)| *cached_key != cluster_key);
        if rebuild_clusters && self.map_cluster_pending_key.get() != Some(cluster_key) {
            self.map_cluster_pending_key.set(Some(cluster_key));
            let epoch = self.map_cluster_epoch.get().wrapping_add(1);
            self.map_cluster_epoch.set(epoch);
            self.map_cluster_generation.store(epoch, Ordering::Release);
            self.map_cluster_cancelled
                .borrow()
                .store(true, Ordering::Release);
            let cluster_cancelled = Arc::new(AtomicBool::new(false));
            *self.map_cluster_cancelled.borrow_mut() = Arc::clone(&cluster_cancelled);
            let generation = Arc::clone(&self.map_cluster_generation);
            let cluster_busy = Arc::clone(&self.map_cluster_busy);
            let retry_executor = cx.background_executor().clone();
            let broker = self.render_pipeline.broker().clone();
            let tracked = broker.track_task(
                crate::scheduler::TrackedTaskKind::MapClustering,
                "Clustering map pins",
                crate::scheduler::TaskPriority::Visible,
                crate::scheduler::TrackedTaskStatus::Queued,
                None,
            );
            let clustering = cx.background_executor().spawn(async move {
                let _tracked = tracked;
                loop {
                    if generation.load(Ordering::Acquire) != epoch
                        || cluster_cancelled.load(Ordering::Acquire)
                    {
                        return None;
                    }
                    if cluster_busy
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        break;
                    }
                    retry_executor.timer(Duration::from_millis(16)).await;
                }
                let _guard = AtomicFlagGuard(Arc::clone(&cluster_busy));
                if generation.load(Ordering::Acquire) != epoch
                    || cluster_cancelled.load(Ordering::Acquire)
                {
                    return None;
                }
                let _cpu_permit = broker.acquire(
                    crate::scheduler::ResourceKind::Cpu,
                    crate::scheduler::TaskPriority::Visible,
                    &cluster_cancelled,
                )?;
                _tracked.set_status(crate::scheduler::TrackedTaskStatus::Running);
                if generation.load(Ordering::Acquire) != epoch
                    || cluster_cancelled.load(Ordering::Acquire)
                {
                    return None;
                }
                Some(map::PhotoClusters::new(&coordinates))
            });
            cx.spawn(async move |this, cx| {
                let result = clustering.await;
                this.update(cx, |this, cx| {
                    if this.map_cluster_generation.load(Ordering::Acquire) != epoch {
                        return;
                    }
                    this.map_cluster_pending_key.set(None);
                    let Some(result) = result else {
                        return;
                    };
                    *this.map_clusters.borrow_mut() = Some((cluster_key, Some(result)));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let markers = self
            .map_clusters
            .borrow()
            .as_ref()
            .filter(|(cached_key, _)| *cached_key == cluster_key)
            .and_then(|(_, clusters)| {
                let clusters = clusters.as_ref()?;
                let zoom = self.map_camera.zoom.floor().clamp(0.0, 20.0) as u8;
                Some(
                    self.map_camera
                        .visible_bounds(self.map_render_size)
                        .into_iter()
                        .flat_map(|bounds| clusters.markers(bounds, zoom))
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default();
        let camera = self.map_camera;
        let completed_detail = match &self.map_render {
            MapRenderState::Loaded {
                detail_tiles,
                detail_error,
                ..
            } => Some((*detail_tiles, detail_error.as_deref())),
            _ => None,
        };
        let status = map_detail_status(
            camera.zoom,
            self.settings.online_map_permission,
            matches!(self.map_render, MapRenderState::Loading),
            completed_detail,
        );
        div()
            .id("map-view")
            .debug_selector(|| "#map-view".to_owned())
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x17242b))
            .cursor(if self.map_drag_last.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_mouse_move(cx.listener(Self::map_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::map_mouse_up))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::map_mouse_down))
            .on_scroll(cx.listener(Self::map_scroll_wheel))
            .child(match &self.map_render {
                MapRenderState::Loaded {
                    image,
                    camera: rendered_camera,
                    size: rendered_size,
                    ..
                } => {
                    let geometry = map_surface_geometry(
                        *rendered_camera,
                        camera,
                        self.map_render_size,
                        *rendered_size,
                    );
                    img(image.clone())
                        .absolute()
                        .left(px(geometry.left))
                        .top(px(geometry.top))
                        .w(px(geometry.width))
                        .h(px(geometry.height))
                        .into_any_element()
                }
                MapRenderState::Loading => div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child("Rendering bundled map…")
                    .into_any_element(),
                MapRenderState::Error(error) => div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(format!("Basic map renderer unavailable: {error}"))
                    .into_any_element(),
                MapRenderState::Empty => div().into_any_element(),
            })
            .children(markers.into_iter().enumerate().filter_map(|(marker_position, marker)| {
                let (x, y) =
                    map_screen_position(marker.coordinate, camera, self.map_render_size)?;
                if !(-0.05..=1.05).contains(&x) || !(-0.05..=1.05).contains(&y) {
                    return None;
                }
                let photo_indices = marker.photo_indices.clone();
                let cluster_id = marker.cluster_id;
                let expansion_zoom = marker.expansion_zoom;
                let count = marker.count;
                let coordinate = marker.coordinate;
                let marker_id = cluster_id.map_or_else(
                    || {
                        photo_indices
                            .iter()
                            .map(usize::to_string)
                            .collect::<Vec<_>>()
                            .join("-")
                    },
                    |id| format!("cluster-{id}"),
                );
                Some(
                    div()
                        .id(SharedString::from(format!("map-marker-{marker_id}")))
                        .debug_selector(move || format!("#map-marker-{marker_position}"))
                        .absolute()
                        .left(relative(x))
                        .top(relative(y))
                        .min_w(px(28.0))
                        .h(px(28.0))
                        .px_2()
                        .rounded_full()
                        .bg(rgb(0xd46a4c))
                        .border_2()
                        .border_color(rgb(0xffded4))
                        .text_color(rgb(0xffffff))
                        .text_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .block_mouse_except_scroll()
                        .hover(|this| this.bg(rgb(0xf07b58)))
                        .child(if count > 1 {
                            count.to_string()
                        } else {
                            String::new()
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.activate_map_marker(
                                    coordinate,
                                    photo_indices.clone(),
                                    cluster_id,
                                    count,
                                    expansion_zoom,
                                    cx,
                                );
                                cx.stop_propagation();
                            }),
                        ),
                )
            }))
            .when(located == 0 && !can_show_recursively, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(0x7897a3))
                        .child("No location data for this selection"),
                )
            })
            .when(total == 0 && can_show_recursively, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .text_color(rgb(0x9fb0b8))
                        .child("No images directly in this directory")
                        .child(
                            ui::button(
                                "map-show-images-recursively",
                                "Show images from all subdirectories",
                                ui::ButtonVariant::Primary,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_recursive_grid(cx);
                            })),
                        ),
                )
            })
            .when(
                self.settings.online_map_permission == config::OnlineMapPermission::Unknown,
                |this| {
                    let card = ui::dialog_card("online-map-consent-dialog", 520.0)
                        .p_5()
                        .gap_3()
                        .child(ui::dialog_title("Enable online map detail?"))
                        .child(ui::dialog_subtitle(
                            "OpenFreeMap receives tile coordinates for the area you view. Rekesz sends no photos, filenames, or photo metadata.",
                        ))
                        .child(
                            ui::dialog_footer()
                                .child(
                                    ui::button(
                                        "keep-map-offline",
                                        "Keep Offline",
                                        ui::ButtonVariant::Default,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_online_map_permission(
                                            config::OnlineMapPermission::Disabled,
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    ui::button(
                                        "enable-online-map",
                                        "Enable Online Detail",
                                        ui::ButtonVariant::Primary,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_online_map_permission(
                                            config::OnlineMapPermission::Enabled,
                                            cx,
                                        );
                                    })),
                                ),
                        );
                    this.child(
                        ui::dialog_backdrop("online-map-consent-backdrop")
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(card),
                    )
                },
            )
            .child(
                div()
                    .absolute()
                    .left(px(12.0))
                    .top(px(12.0))
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .bg(gpui::rgba(0x101820dd))
                    .text_sm()
                    .text_color(rgb(0xc8d4db))
                    .child(format!("Located {located} of {total} images"))
                    .child(div().text_color(rgb(0x8fa3ad)).child(status)),
            )
            .child(
                div()
                    .absolute()
                    .right(px(12.0))
                    .top(px(12.0))
                    .flex()
                    .gap_1()
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.dismiss_map_card();
                                    this.map_camera.zoom_by(-1.0);
                                    this.map_fit_node = None;
                                    this.map_pending_fit = None;
                                    this.request_map_render(cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(map_control("map-zoom-out", "−")),
                    )
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.dismiss_map_card();
                                    this.map_camera.zoom_by(1.0);
                                    this.map_fit_node = None;
                                    this.map_pending_fit = None;
                                    this.request_map_render(cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(map_control("map-zoom-in", "+")),
                    )
                    .child(
                        div()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.dismiss_map_card();
                                    this.fit_map_to_selected_images();
                                    this.map_pending_fit = None;
                                    this.request_map_render(cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(map_control("map-fit", "Fit")),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(12.0))
                    .bottom(px(10.0))
                    .text_xs()
                    .text_color(rgb(0x9fb0b8))
                    .child(map::ATTRIBUTION),
            )
            .when_some(self.map_card.clone(), |this, card| {
                let (anchor_x, anchor_y) =
                    map_screen_position(card.coordinate, camera, self.map_render_size)
                        .unwrap_or((0.5, 0.5));
                let popup_left = (anchor_x * self.map_render_size.0 as f32 + 18.0)
                    .clamp(8.0, (self.map_render_size.0 as f32 - 368.0).max(8.0));
                let popup_top = (anchor_y * self.map_render_size.1 as f32 - 24.0)
                    .clamp(8.0, (self.map_render_size.1 as f32 - 310.0).max(8.0));
                let tiles = card.page_items().iter().enumerate().map(|(position, item)| {
                    let path = self.thumbnail_display_path(&item.path);
                    let identity = self.render_identity_for(&path);
                    let thumbnail = match self.thumbnails.state_for(&path, identity) {
                        PreviewState::Loaded(preview) => img(preview.image.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover)
                            .into_any_element(),
                        PreviewState::Error(_) => div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .child("Unavailable")
                            .into_any_element(),
                        _ => div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .child("Loading…")
                            .into_any_element(),
                    };
                    div()
                        .id(SharedString::from(format!(
                            "map-gallery-{}",
                            item.path.display()
                        )))
                        .debug_selector(move || format!("#map-gallery-item-{position}"))
                        .w(px(104.0))
                        .h(px(104.0))
                        .flex_none()
                        .overflow_hidden()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(0x495463))
                        .hover(|this| this.border_color(rgb(0xffded4)))
                        .cursor_pointer()
                        .child(thumbnail)
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.show_image(path.clone(), cx);
                                cx.stop_propagation();
                            }),
                        )
                });
                this.child(
                    div()
                        .absolute()
                        .left(px(popup_left))
                        .top(px(popup_top))
                        .w(px(360.0))
                        .p_3()
                        .rounded_md()
                        .bg(gpui::rgba(0x151b22f4))
                        .text_color(rgb(0xe3e8ec))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(format!("{} photos here", card.total))
                                .child(map_control("map-card-close", "×").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.dismiss_map_card();
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(div().mt_2().flex().flex_wrap().gap_2().children(tiles))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .mt_2()
                                .when(
                                    card.expansion_zoom
                                        .is_some_and(|zoom| f64::from(zoom) > camera.zoom),
                                    |this| {
                                        this.child(
                                            map_control("map-card-zoom", "Zoom to cluster")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.zoom_to_map_card(cx);
                                                })),
                                        )
                                    },
                                )
                                .when(card.page_count() > 1, |this| {
                                    this.child(format!(
                                        "Page {} of {}",
                                        card.page + 1,
                                        card.page_count()
                                    ))
                                    .child(map_control("map-card-previous", "←").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.navigate_map_card(-1, cx);
                                        }),
                                    ))
                                    .child(map_control("map-card-next", "→").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.navigate_map_card(1, cx);
                                        }),
                                    ))
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    pub(crate) fn activate_map_marker(
        &mut self,
        coordinate: metadata::GeoCoordinate,
        photo_indices: Vec<usize>,
        cluster_id: Option<usize>,
        count: usize,
        expansion_zoom: Option<u8>,
        cx: &mut Context<Self>,
    ) {
        let direct_indices = cluster_id.is_none().then_some(photo_indices.clone());
        let dense_indices = cluster_id
            .and_then(|cluster_id| {
                self.map_clusters
                    .borrow()
                    .as_ref()
                    .and_then(|(_, clusters)| clusters.as_ref())
                    .map(|clusters| {
                        clusters.cluster_leaves_page(cluster_id, MAP_GALLERY_PAGE_SIZE, 0)
                    })
            })
            .unwrap_or_else(|| {
                photo_indices
                    .into_iter()
                    .take(MAP_GALLERY_PAGE_SIZE)
                    .collect()
            });
        let items = self.map_card_items(dense_indices);
        self.map_card = MapCard::new(coordinate, items, count, cluster_id, expansion_zoom);
        if let Some(card) = &mut self.map_card {
            card.direct_indices = direct_indices;
        }
        if self.map_card.is_some() {
            self.request_map_card_thumbnail(cx);
        }
        cx.notify();
    }

    pub(crate) fn request_map_card_thumbnail(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.map_card.as_ref() else {
            self.clear_render_scope(MAP_CARD_SCOPE);
            return;
        };
        let requested = card
            .page_items()
            .iter()
            .map(|item| {
                (
                    self.thumbnail_display_path(&item.path),
                    RenderVariant::Thumbnail { width: 120 },
                    JobPriority::INTERACTIVE,
                )
            })
            .collect();
        // Avoid flashing the global bottom activity dock on map-card thumbnail
        // loads (the card tiles already show a Loading state, and toggling the
        // dock bar resizes the map canvas and shifts the popup under the cursor).
        self.replace_render_scope_internal(MAP_CARD_SCOPE, requested, false, cx);
    }

    pub(crate) fn navigate_map_card(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(card) = &mut self.map_card {
            card.navigate(delta);
        }
        let page_request = self.map_card.as_ref().map(|card| {
            (
                card.cluster_id,
                card.direct_indices.clone(),
                card.page.saturating_mul(MAP_GALLERY_PAGE_SIZE),
            )
        });
        if let Some((cluster_id, direct_indices, offset)) = page_request {
            let dense_indices = if let Some(cluster_id) = cluster_id {
                self.map_clusters
                    .borrow()
                    .as_ref()
                    .and_then(|(_, clusters)| clusters.as_ref())
                    .map(|clusters| {
                        clusters.cluster_leaves_page(cluster_id, MAP_GALLERY_PAGE_SIZE, offset)
                    })
                    .unwrap_or_default()
            } else {
                direct_indices
                    .unwrap_or_default()
                    .into_iter()
                    .skip(offset)
                    .take(MAP_GALLERY_PAGE_SIZE)
                    .collect()
            };
            let items = self.map_card_items(dense_indices);
            if let Some(card) = &mut self.map_card {
                card.items = items;
            }
        }
        self.request_map_card_thumbnail(cx);
        cx.notify();
    }

    pub(crate) fn map_card_items(&self, dense_indices: Vec<usize>) -> Vec<MapCardItem> {
        let selected_images = self.selected_images();
        let located_images = self.selected_located_images();
        dense_indices
            .into_iter()
            .filter_map(|dense| located_images.get(dense))
            .filter_map(|(index, _)| {
                selected_images
                    .get(*index)
                    .cloned()
                    .map(|path| MapCardItem { path })
            })
            .collect()
    }

    pub(crate) fn zoom_to_map_card(&mut self, cx: &mut Context<Self>) {
        let Some(card) = &self.map_card else {
            return;
        };
        let Some(expansion_zoom) = card.expansion_zoom else {
            return;
        };
        self.map_camera.center = card.coordinate;
        self.map_camera.zoom = f64::from(expansion_zoom)
            .max(self.map_camera.zoom + 1.0)
            .min(20.0);
        self.map_fit_node = None;
        self.map_pending_fit = None;
        self.dismiss_map_card();
        self.request_map_render(cx);
        cx.notify();
    }

    pub(crate) fn dismiss_map_card(&mut self) {
        self.map_card = None;
        self.clear_render_scope(MAP_CARD_SCOPE);
    }

    pub(crate) fn map_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_map_card();
        self.map_drag_last = Some((f32::from(event.position.x), f32::from(event.position.y)));
        self.map_drag_moved = false;
        cx.stop_propagation();
        cx.notify();
    }

    pub(crate) fn map_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.dragging() {
            return;
        }
        let position = (f32::from(event.position.x), f32::from(event.position.y));
        let Some(previous) = self.map_drag_last.replace(position) else {
            return;
        };
        let delta_x = position.0 - previous.0;
        let delta_y = position.1 - previous.1;
        if delta_x == 0.0 && delta_y == 0.0 {
            return;
        }
        self.map_drag_moved = true;
        let world_pixels = 256.0 * 2_f64.powf(self.map_camera.zoom);
        let (center_x, center_y) = map::mercator_project(self.map_camera.center);
        if let Some(center) = map::mercator_unproject(
            center_x - f64::from(delta_x) / world_pixels,
            center_y - f64::from(delta_y) / world_pixels,
        ) {
            self.map_camera.center = center;
        }
        self.map_fit_node = None;
        self.map_pending_fit = None;
        cx.notify();
    }

    pub(crate) fn map_mouse_up(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_map_drag(cx);
    }

    pub(crate) fn finish_map_drag(&mut self, cx: &mut Context<Self>) {
        if self.map_drag_last.take().is_some() {
            if self.map_drag_moved {
                self.request_map_render(cx);
            }
            self.map_drag_moved = false;
            cx.notify();
        }
    }

    pub(crate) fn map_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = f32::from(event.delta.pixel_delta(px(20.0)).y);
        if delta.abs() < 1.0 {
            return;
        }
        cx.stop_propagation();
        let zoom_delta = (-f64::from(delta) / 120.0).clamp(-1.0, 1.0);
        let anchor = (
            f64::from(event.position.x) - f64::from(self.map_view_origin.0),
            f64::from(event.position.y) - f64::from(self.map_view_origin.1),
        );
        self.map_camera =
            zoom_map_camera(self.map_camera, zoom_delta, anchor, self.map_render_size);
        self.map_fit_node = None;
        self.map_pending_fit = None;
        self.request_map_render(cx);
        cx.notify();
    }
}

pub(crate) fn photo_count_label(count: usize) -> String {
    if count == 1 {
        "1 photo".to_owned()
    } else {
        format!("{count} photos")
    }
}

pub(crate) fn map_control(
    id: &'static str,
    label: &'static str,
) -> gpui_kit::component::button::Button {
    ui::button(id, label, ui::ButtonVariant::Default).min_w(px(34.0))
}
