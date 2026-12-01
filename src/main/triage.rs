//! People face-review triage work queue and UI surface.

use super::*;
use std::sync::atomic::Ordering;

const TRIAGE_PAGE_SIZE: usize = 500;
const TRIAGE_SWITCHER_LIMIT: usize = 200;

impl PictureBrowser {
    /// Opens the face-review triage work queue for one person (Stage 4a).
    pub(crate) fn open_people_triage(
        &mut self,
        person_id: i64,
        person_name: String,
        cx: &mut Context<Self>,
    ) {
        self.begin_people_triage(
            Some(person_id),
            Some(person_name),
            TriageQueueSource::Person,
            cx,
        );
    }

    /// Opens the whole-library review queue (the People mode's front
    /// surface, mockup people-b): suggested faces across every person.
    pub(crate) fn open_people_review_queue(&mut self, cx: &mut Context<Self>) {
        self.begin_people_triage(None, None, TriageQueueSource::ReviewQueue, cx);
    }

    pub(crate) fn begin_people_triage(
        &mut self,
        person_id: Option<i64>,
        person_name: Option<String>,
        source: TriageQueueSource,
        cx: &mut Context<Self>,
    ) {
        self.clear_render_scope(TRIAGE_SCOPE);
        // The triage lives inside People mode; a lingering person filter
        // would keep the person header over it.
        self.person_grid_generation = self.person_grid_generation.wrapping_add(1);
        self.person_grid_cancelled.store(true, Ordering::Release);
        self.person_grid = None;
        self.people_triage_generation = self.people_triage_generation.wrapping_add(1);
        self.people_triage_cancelled.store(true, Ordering::Release);
        self.people_triage_cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = self.people_triage_cancelled.clone();
        let generation = self.people_triage_generation;
        let root = self.settings.root.clone();
        let switcher_filter = self
            .triage_switcher_search_input
            .read(cx)
            .value()
            .to_string();
        self.triage_filmstrip_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        self.people_triage = Some(PeopleTriageState {
            person_id,
            person_name: person_name.clone(),
            source,
            faces: Vec::new(),
            cursor: 0,
            offset: 0,
            total: 0,
            context_mode: false,
            decisions: HashMap::new(),
            switcher: Vec::new(),
            switcher_filter,
        });
        let admission = self.maintenance_admission.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            // The page query consumes root/cancelled; the switcher gets its
            // own clones.
            let switcher_root = root.clone();
            let switcher_cancelled = cancelled.clone();
            let page_admission = admission.clone();
            let page = cx.background_executor().spawn(async move {
                let _foreground = page_admission.begin_foreground_activity();
                fetch_triage_page(&root, source, person_id, 0, cancelled)
            });
            // The rail's PEOPLE switcher lists everyone with pending
            // suggestions, most first.
            let switcher = cx.background_executor().spawn(async move {
                let _foreground = admission.begin_foreground_activity();
                catalog::people::list_people_page_sorted_cancellable(
                    &switcher_root,
                    None,
                    catalog::people::PeopleSort::Review,
                    0,
                    TRIAGE_SWITCHER_LIMIT,
                    HashMap::new(),
                    switcher_cancelled,
                )
                .map(|page| {
                    page.items
                        .iter()
                        .filter(|person| person.suggested_faces > 0)
                        .map(|person| PeopleSwitcherEntry {
                            person_id: person.id,
                            name: person.name.clone(),
                            suggested: person.suggested_faces.max(0) as u64,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
            });
            let (page, switcher) = futures::future::join(page, switcher).await;
            this.update(cx, |this, cx| {
                if this.people_triage_generation != generation {
                    return;
                }
                if let Ok(page) = &page
                    && source == TriageQueueSource::ReviewQueue
                    && page.items.is_empty()
                {
                    // When the whole-library review queue has nothing pending,
                    // fall back to People Overview instead of stranding the
                    // user on an empty triage dead-end.
                    this.people_triage = None;
                    this.refresh_people_page(cx);
                    cx.notify();
                    return;
                }
                let Some(triage) = &mut this.people_triage else {
                    return;
                };
                if let Ok(page) = page {
                    triage.faces = page.items;
                    triage.total = page.total;
                    triage.offset = page.offset;
                    triage.cursor = 0;
                }
                triage.switcher = switcher;
                // Request the current face's crop now that the queue is
                // loaded (the scope was cleared on entry).
                this.refresh_triage_scope(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Loads the next batch of suggestions when the user reaches the end of a
    /// 500-face triage batch and more remain in the database.
    pub(crate) fn load_next_triage_page(&mut self, cx: &mut Context<Self>) {
        let Some(triage) = &self.people_triage else {
            return;
        };
        let source = triage.source;
        let person_id = triage.person_id;
        // Decided faces have already dropped out of the suggested query; skip
        // only the faces the user intentionally passed over without deciding.
        let skipped = (triage.faces.len() as u64).saturating_sub(triage.decisions.len() as u64);
        let next_offset = triage.offset.saturating_add(skipped);
        self.people_triage_generation = self.people_triage_generation.wrapping_add(1);
        self.people_triage_cancelled.store(true, Ordering::Release);
        self.people_triage_cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = self.people_triage_cancelled.clone();
        let generation = self.people_triage_generation;
        let root = self.settings.root.clone();
        let admission = self.maintenance_admission.clone();
        cx.spawn(async move |this, cx| {
            let page = cx.background_executor().spawn(async move {
                let _foreground = admission.begin_foreground_activity();
                fetch_triage_page(&root, source, person_id, next_offset, cancelled)
            });
            let page = page.await;
            this.update(cx, |this, cx| {
                if this.people_triage_generation != generation {
                    return;
                }
                let Some(triage) = &mut this.people_triage else {
                    return;
                };
                if let Ok(page) = page {
                    triage.faces = page.items;
                    triage.total = page.total;
                    triage.offset = page.offset;
                    triage.cursor = 0;
                    triage.decisions.clear();
                    this.refresh_triage_scope(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Leaves triage and rebuilds the people pages (counts changed). Returns
    /// to the triaged person's page when it still exists.
    pub(crate) fn exit_people_triage(&mut self, cx: &mut Context<Self>) {
        self.clear_render_scope(TRIAGE_SCOPE);
        let (person_id, person_name) = self
            .people_triage
            .as_ref()
            .map(|triage| (triage.person_id, triage.person_name.clone()))
            .unwrap_or((None, None));
        self.people_triage_generation = self.people_triage_generation.wrapping_add(1);
        self.people_triage_cancelled.store(true, Ordering::Release);
        self.people_triage = None;
        self.triage_filmstrip_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        if let Some(person_id) = person_id {
            self.selected_person = Some(person_id);
            if person_name.is_some() {
                self.selected_person_name = person_name;
            }
            self.people_special_page = None;
            self.people_page = 0;
        }
        self.refresh_people_page(cx);
        cx.notify();
    }

    /// Toggles full-photo context vs tight face crop for the current triage item.
    pub(crate) fn toggle_triage_context(&mut self, cx: &mut Context<Self>) {
        let Some(triage) = &mut self.people_triage else {
            return;
        };
        triage.context_mode = !triage.context_mode;
        self.refresh_triage_scope(cx);
        cx.notify();
    }

    /// Opens the full image viewer for the current triage face's photo.
    pub(crate) fn open_triage_current_photo(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .people_triage
            .as_ref()
            .and_then(|triage| triage.current())
            .map(|face| face.path.clone())
        else {
            return;
        };
        self.show_image(path, cx);
    }

    /// Opens the target-person picker for the current triage face (`A`).
    pub(crate) fn open_triage_assign_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(face_id) = self
            .people_triage
            .as_ref()
            .and_then(|triage| triage.current())
            .map(|face| face.face_id)
        else {
            return;
        };
        self.open_people_target_dialog(
            PeopleTargetOperation::Assign {
                face_ids: vec![face_id],
            },
            window,
            cx,
        );
    }

    /// Applies one decision to the triage's current face and advances. The
    /// decision goes through the same batch pipeline the grid review uses.
    pub(crate) fn decide_triage_current(
        &mut self,
        decision: PeopleDecision,
        cx: &mut Context<Self>,
    ) {
        let Some(triage) = &self.people_triage else {
            return;
        };
        let Some(face) = triage.current().cloned() else {
            return;
        };
        // Revisiting a previously decided face with Left must not silently
        // overwrite the earlier decision; require Undo instead.
        if triage.decisions.contains_key(&face.face_id) {
            if let Some(triage) = &mut self.people_triage {
                triage.cursor = (triage.cursor + 1).min(triage.faces.len());
            }
            self.refresh_triage_scope(cx);
            cx.notify();
            return;
        }
        let decisions = vec![(face.face_id, face.person_id, decision)];
        let applied = self.apply_people_decision_batch(decisions, cx);
        if applied {
            let Some(triage) = &mut self.people_triage else {
                return;
            };
            triage.decisions.insert(face.face_id, decision);
            if let Some(entry) = triage
                .switcher
                .iter_mut()
                .find(|entry| entry.person_id == face.person_id)
            {
                entry.suggested = entry.suggested.saturating_sub(1);
            }
            triage.cursor += 1;
            // When this decision completes the loaded page and more pages
            // exist, `apply_people_decision_batch` triggers
            // `load_next_triage_page` AFTER the SQLite write commits so the
            // next-page query cannot read stale pre-commit rows under WAL.
            self.refresh_triage_scope(cx);
        }
        cx.notify();
    }

    /// Moves the triage cursor within the loaded page (TriageLeft/Right).
    pub(crate) fn move_triage_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(triage) = &mut self.people_triage else {
            return;
        };
        let next = triage.cursor as isize + delta;
        triage.cursor = next.clamp(0, triage.faces.len() as isize) as usize;
        self.refresh_triage_scope(cx);
        cx.notify();
    }

    /// Jumps the triage cursor to a filmstrip face (click UP NEXT).
    pub(crate) fn jump_triage_cursor(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(triage) = &mut self.people_triage else {
            return;
        };
        if index >= triage.faces.len() || index == triage.cursor {
            return;
        }
        triage.cursor = index;
        self.refresh_triage_scope(cx);
        cx.notify();
    }

    /// Replaces the triage render scope with the current face's crop or context;
    /// called after the main-view match (the directory arm borrows `&self`).
    pub(crate) fn refresh_triage_scope(&mut self, cx: &mut Context<Self>) {
        let Some(triage) = &self.people_triage else {
            return;
        };
        let context_mode = triage.context_mode;
        let mut request = triage
            .current()
            .map(|face| {
                let variant = if context_mode {
                    RenderVariant::face_context(640)
                } else {
                    RenderVariant::face_crop(face.face_id, face.bounds, 640)
                };
                (face.path.clone(), variant, JobPriority::INTERACTIVE)
            })
            .into_iter()
            .collect::<Vec<_>>();
        // The UP NEXT filmstrip previews the following faces at thumbnail
        // size.
        let upcoming: Vec<(PathBuf, RenderVariant)> = triage
            .faces
            .iter()
            .skip(triage.cursor + 1)
            .take(8)
            .map(|face| {
                (
                    face.path.clone(),
                    RenderVariant::face_crop(face.face_id, face.bounds, 128),
                )
            })
            .collect();
        for (index, (path, variant)) in upcoming.into_iter().enumerate() {
            request.push((path, variant, JobPriority::visible(-(index as i32))));
        }
        self.replace_render_scope(TRIAGE_SCOPE, request, cx);
    }

    pub(crate) fn render_people_triage(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(triage) = &self.people_triage else {
            return div().into_any_element();
        };
        let remaining = triage.remaining();
        let current_index = triage.cursor;
        let current = triage.current().cloned();
        let context_mode = triage.context_mode;
        let has_more_pages = triage.has_more_pages();
        let in_flight = !self.pending_people_decisions.is_empty();
        let decision_error = self.people_decision_error.clone();
        let mut center = div().flex().flex_col().items_center().justify_center();
        if let Some(face) = current {
            let prior_decision = triage.decisions.get(&face.face_id).copied();
            let confidence = face
                .confidence
                .map(|value| format!("{}%", (value * 100.0).round() as i64))
                .unwrap_or_else(|| "—".to_owned());
            let file_name = face.path.file_name().map_or_else(
                || face.path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let identity = self.render_identity_for(&face.path);
            let face_image = if context_mode {
                let context_variant = RenderVariant::face_context(640);
                div()
                    .id("triage-face-context")
                    .debug_selector(|| "#triage-face-image".to_owned())
                    .w(px(560.0))
                    .h(px(420.0))
                    .child(people_face_image(
                        &self.thumbnails,
                        &face.path,
                        identity,
                        context_variant,
                        Some(face.bounds),
                    ))
                    .into_any_element()
            } else {
                let crop_variant = RenderVariant::face_crop(face.face_id, face.bounds, 640);
                let state = self
                    .thumbnails
                    .state_for_variant(&face.path, identity, crop_variant);
                match state {
                    PreviewState::Loaded(preview) => img(preview.image.clone())
                        .debug_selector(|| "#triage-face-image".to_owned())
                        .max_w_full()
                        .max_h_full()
                        .into_any_element(),
                    PreviewState::Error(_) => div()
                        .text_sm()
                        .text_color(rgb(ui::TEXT_DIM))
                        .child("Could not render this face")
                        .into_any_element(),
                    _ => div().text_sm().child("Loading…").into_any_element(),
                }
            };
            let decision_badge = prior_decision.map(|decision| {
                let (label, variant) = match decision {
                    PeopleDecision::Confirm => ("Accepted", ui::ChipVariant::Info),
                    PeopleDecision::Reject => ("Rejected", ui::ChipVariant::Default),
                    PeopleDecision::NotFace => ("Not a face", ui::ChipVariant::Default),
                };
                ui::chip(label, variant)
                    .id("triage-decision-badge")
                    .debug_selector(|| "#triage-decision-badge".to_owned())
            });
            center = center
                .child(
                    div()
                        .max_w(px(560.0))
                        .max_h(px(560.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_lg()
                        .overflow_hidden()
                        .bg(rgb(ui::CANVAS_DEEP))
                        .child(face_image),
                )
                .child(
                    div()
                        .mt_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(ui::TEXT_DIM))
                        .child(
                            div()
                                .text_color(rgb(ui::SUCCESS))
                                .child(match &face.person_name {
                                    Some(name) => format!("suggested {name} · {confidence}"),
                                    None => format!("suggested · {confidence}"),
                                }),
                        )
                        .children(decision_badge)
                        .child(div().max_w(px(460.0)).truncate().child(file_name)),
                )
                .child(
                    div()
                        .mt_4()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            ui::button("triage-reject", "Reject — N", ui::ButtonVariant::Danger)
                                .disabled(prior_decision.is_some())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.people_grid_focus.focus(window, cx);
                                    this.decide_triage_current(PeopleDecision::Reject, cx);
                                })),
                        )
                        .child(
                            ui::button(
                                "triage-not-a-face",
                                "Not a face — E",
                                ui::ButtonVariant::Default,
                            )
                            .disabled(prior_decision.is_some())
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.people_grid_focus.focus(window, cx);
                                    this.decide_triage_current(PeopleDecision::NotFace, cx);
                                },
                            )),
                        )
                        .child(
                            ui::button("triage-accept", "Accept — Y", ui::ButtonVariant::Primary)
                                .disabled(prior_decision.is_some())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.people_grid_focus.focus(window, cx);
                                    this.decide_triage_current(PeopleDecision::Confirm, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            ui::button(
                                "triage-context",
                                if context_mode {
                                    "Crop — C"
                                } else {
                                    "Context — C"
                                },
                                ui::ButtonVariant::Subtle,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.people_grid_focus.focus(window, cx);
                                    this.toggle_triage_context(cx);
                                },
                            )),
                        )
                        .child(
                            ui::button(
                                "triage-open-photo",
                                "Open photo — O",
                                ui::ButtonVariant::Subtle,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_triage_current_photo(cx);
                            })),
                        )
                        .child(
                            ui::button(
                                "triage-assign",
                                "Assign to… — A",
                                ui::ButtonVariant::Subtle,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.open_triage_assign_dialog(window, cx);
                                },
                            )),
                        ),
                );
        } else {
            center = center
                .child(
                    div()
                        .p_6()
                        .text_sm()
                        .text_color(rgb(ui::TEXT_DIM))
                        .child(triage.empty_label()),
                )
                .when(has_more_pages, |this| {
                    this.child(
                        ui::button(
                            "triage-load-more",
                            "Load next batch",
                            ui::ButtonVariant::Primary,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_next_triage_page(cx);
                        })),
                    )
                });
        }
        let undo_label = if cfg!(target_os = "macos") {
            "Undo — ⌘Z"
        } else {
            "Undo — Ctrl+Z"
        };
        let decision_error_line = decision_error.map(|error| {
            div()
                .mt_2()
                .text_xs()
                .text_color(rgb(ui::ERROR_TEXT))
                .child(error.to_string())
        });
        let filter_lower = triage.switcher_filter.trim().to_lowercase();
        let filtered_switcher: Vec<_> = triage
            .switcher
            .iter()
            .filter(|entry| {
                filter_lower.is_empty() || entry.name.to_lowercase().contains(&filter_lower)
            })
            .collect();
        div()
            .id("people-triage")
            .debug_selector(|| "#people-triage".to_owned())
            .flex_1()
            .min_h_0()
            .flex()
            .bg(rgb(ui::CANVAS_DEEP))
            .child({
                div()
                    .w(px(220.0))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(rgb(ui::PANEL_SUNK))
                    .border_r_1()
                    .border_color(rgb(ui::BORDER))
                    .child(
                        div()
                            .px_3()
                            .py_3()
                            .border_b_1()
                            .border_color(rgb(ui::BORDER))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(ui::TEXT_EMPHASIS))
                                    .child("Triage queue"),
                            )
                            .child(
                                div().mt_1().text_xs().text_color(rgb(ui::TEXT_DIM)).child(
                                    format!("{} remaining {}", remaining, triage.scope_label()),
                                ),
                            )
                            .child(
                                div()
                                    .mt_2()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        ui::button(
                                            "triage-exit",
                                            "Exit triage — Esc",
                                            ui::ButtonVariant::Subtle,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.exit_people_triage(cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        ui::button(
                                            "triage-undo",
                                            undo_label,
                                            ui::ButtonVariant::Subtle,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.people_grid_focus.focus(window, cx);
                                                this.undo_people_decision_batch(cx);
                                            }),
                                        ),
                                    )
                                    .when_some(triage.person_id, |this, person_id| {
                                        this.child(
                                            ui::button(
                                                "triage-browse-person",
                                                "Browse photos",
                                                ui::ButtonVariant::Default,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    let name = this
                                                        .people_triage
                                                        .as_ref()
                                                        .and_then(|triage| {
                                                            triage.person_name.clone()
                                                        })
                                                        .unwrap_or_default();
                                                    this.open_person_grid(person_id, name, cx);
                                                }),
                                            ),
                                        )
                                        .child(
                                            ui::button(
                                                "triage-manage-person",
                                                "Manage faces",
                                                ui::ButtonVariant::Subtle,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    let name = this
                                                        .people_triage
                                                        .as_ref()
                                                        .and_then(|triage| {
                                                            triage.person_name.clone()
                                                        })
                                                        .unwrap_or_default();
                                                    this.open_person_manage(person_id, name, cx);
                                                }),
                                            ),
                                        )
                                    })
                                    .child(
                                        ui::button(
                                            "triage-all-people",
                                            "All people",
                                            ui::ButtonVariant::Subtle,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.clear_render_scope(TRIAGE_SCOPE);
                                                this.people_triage_generation =
                                                    this.people_triage_generation.wrapping_add(1);
                                                this.people_triage_cancelled
                                                    .store(true, Ordering::Release);
                                                this.people_triage = None;
                                                this.selected_person = None;
                                                this.selected_person_name = None;
                                                this.people_special_page = None;
                                                this.people_page = 0;
                                                this.refresh_people_page(cx);
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .when_some(decision_error_line, |this, line| this.child(line)),
                    )
                    .when(!triage.switcher.is_empty(), |rail| {
                        rail.child(
                            div()
                                .px_3()
                                .pt_2()
                                .pb_1()
                                .text_xs()
                                .text_color(rgb(ui::TEXT_FAINT))
                                .child("PEOPLE"),
                        )
                        .child(div().px_2().pb_2().child(ui::input_field_cleanable(
                            "triage-switcher-search",
                            &self.triage_switcher_search_input,
                        )))
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .child(
                                    div()
                                        .id("triage-switcher-list")
                                        .debug_selector(|| "#triage-switcher-list".to_owned())
                                        .size_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.triage_switcher_scroll)
                                        .pr_3()
                                        .children(filtered_switcher.into_iter().enumerate().map(
                                            |(index, entry)| {
                                                let entry_id = entry.person_id;
                                                let entry_name = entry.name.clone();
                                                let active = triage.person_id == Some(entry_id);
                                                div()
                                                    .id(("triage-switcher", index))
                                                    .debug_selector(move || {
                                                        format!("#triage-switcher-{}", entry_id)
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
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .child(
                                                                div()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .child(entry.name.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_none()
                                                                    .text_xs()
                                                                    .text_color(rgb(ui::TEXT_FAINT))
                                                                    .child(format!(
                                                                        "{}",
                                                                        entry.suggested
                                                                    )),
                                                            ),
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.open_people_triage(
                                                            entry_id,
                                                            entry_name.clone(),
                                                            cx,
                                                        );
                                                    }))
                                            },
                                        )),
                                )
                                .child(self.render_scroll_handle_scrollbar(
                                    "triage-switcher-scrollbar",
                                    self.triage_switcher_scroll.clone(),
                                    cx,
                                )),
                        )
                    })
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(rgb(ui::TEXT_FAINT))
                            .child(if in_flight {
                                "saving review…"
                            } else {
                                "decisions save immediately"
                            }),
                    )
            })
            .child(
                div()
                    .id("people-triage-surface")
                    .debug_selector(|| "#people-triage-surface".to_owned())
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .track_focus(&self.people_grid_focus)
                    .key_context("PeopleTriage")
                    .on_action(cx.listener(|this, _: &TriageExit, window, cx| {
                        if this.dismiss_top_overlay(window, cx) {
                            return;
                        }
                        this.exit_people_triage(cx);
                    }))
                    .on_action(cx.listener(|this, _: &TriageLeft, _, cx| {
                        if this.has_active_overlay() {
                            return;
                        }
                        this.move_triage_cursor(-1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &TriageRight, _, cx| {
                        if this.has_active_overlay() {
                            return;
                        }
                        this.move_triage_cursor(1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &TriageToggleContext, _, cx| {
                        if this.has_active_overlay() {
                            return;
                        }
                        this.toggle_triage_context(cx);
                    }))
                    .on_action(cx.listener(|this, _: &TriageOpenPhoto, _, cx| {
                        if this.has_active_overlay() {
                            return;
                        }
                        this.open_triage_current_photo(cx);
                    }))
                    .on_action(cx.listener(|this, _: &TriageAssign, window, cx| {
                        if this.has_active_overlay() {
                            return;
                        }
                        this.open_triage_assign_dialog(window, cx);
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.people_grid_focus, cx);
                        cx.notify();
                    }))
                    .child(center),
            )
            .when(!triage.faces.is_empty(), |this| {
                this.child(
                    // UP NEXT (mockup people-b): the following faces at
                    // thumbnail size; clicking one jumps to it.
                    div()
                        .relative()
                        .w(px(150.0))
                        .flex_none()
                        .h_full()
                        .bg(rgb(ui::PANEL_SUNK))
                        .border_l_1()
                        .border_color(rgb(ui::BORDER))
                        .child(
                            div()
                                .id("triage-filmstrip")
                                .debug_selector(|| "#triage-filmstrip".to_owned())
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.triage_filmstrip_scroll)
                                .pr_3()
                                .child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_xs()
                                        .text_color(rgb(ui::TEXT_FAINT))
                                        .child("UP NEXT"),
                                )
                                .children(
                                    triage
                                        .faces
                                        .iter()
                                        .enumerate()
                                        .skip(current_index + 1)
                                        .take(8)
                                        .map(|(index, face)| {
                                            let identity = self.render_identity_for(&face.path);
                                            let variant = RenderVariant::face_crop(
                                                face.face_id,
                                                face.bounds,
                                                128,
                                            );
                                            let state = self
                                                .thumbnails
                                                .state_for_variant(&face.path, identity, variant);
                                            let image = match state {
                                                PreviewState::Loaded(preview) => {
                                                    img(preview.image.clone())
                                                        .max_w_full()
                                                        .max_h_full()
                                                        .into_any_element()
                                                }
                                                PreviewState::Error(_) => div()
                                                    .text_xs()
                                                    .text_color(rgb(ui::TEXT_DIM))
                                                    .child("—")
                                                    .into_any_element(),
                                                _ => div().text_xs().child("…").into_any_element(),
                                            };
                                            let person_label =
                                                face.person_name.clone().unwrap_or_default();
                                            div()
                                                .id(("triage-film-face", index))
                                                .debug_selector(move || {
                                                    format!("#triage-film-face-{index}")
                                                })
                                                .mx_2()
                                                .mb_2()
                                                .p_1()
                                                .rounded_md()
                                                .bg(rgb(ui::CANVAS_DEEP))
                                                .cursor_pointer()
                                                .hover(|this| this.bg(rgb(ui::ACCENT_SURFACE)))
                                                .flex()
                                                .flex_col()
                                                .child(
                                                    div()
                                                        .size_full()
                                                        .max_h(px(96.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .overflow_hidden()
                                                        .child(image),
                                                )
                                                .child(
                                                    div()
                                                        .mt_1()
                                                        .text_xs()
                                                        .text_color(rgb(ui::TEXT_FAINT))
                                                        .truncate()
                                                        .child(person_label),
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.jump_triage_cursor(index, cx);
                                                }))
                                        }),
                                ),
                        )
                        .child(self.render_scroll_handle_scrollbar(
                            "triage-filmstrip-scrollbar",
                            self.triage_filmstrip_scroll.clone(),
                            cx,
                        )),
                )
            })
            .into_any_element()
    }
}

fn fetch_triage_page(
    root: &std::path::Path,
    source: TriageQueueSource,
    person_id: Option<i64>,
    offset: u64,
    cancelled: Arc<AtomicBool>,
) -> Result<catalog::people::FaceReviewPage> {
    match source {
        TriageQueueSource::Person => catalog::people::list_person_suggested_faces_page_cancellable(
            root,
            person_id.unwrap_or(0),
            None,
            offset,
            TRIAGE_PAGE_SIZE,
            cancelled,
        ),
        TriageQueueSource::ReviewQueue => catalog::people::list_review_queue_page_cancellable(
            root,
            None,
            offset,
            TRIAGE_PAGE_SIZE,
            cancelled,
        ),
    }
}
