//! People face-review triage work queue and UI surface.

use super::*;
use std::sync::atomic::Ordering;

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
        self.scheduler.clear_scope(TRIAGE_SCOPE);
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
        self.triage_filmstrip_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        self.people_triage = Some(PeopleTriageState {
            person_id,
            person_name: person_name.clone(),
            faces: Vec::new(),
            cursor: 0,
            switcher: Vec::new(),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            // The page query consumes root/cancelled; the switcher gets its
            // own clones.
            let switcher_root = root.clone();
            let switcher_cancelled = cancelled.clone();
            let page = cx.background_executor().spawn(async move {
                match source {
                    TriageQueueSource::Person => {
                        let page = catalog::people::list_person_faces_page_cancellable(
                            &root,
                            person_id.unwrap_or(0),
                            None,
                            0,
                            500,
                            cancelled.clone(),
                        )?;
                        Ok(catalog::people::FaceReviewPage {
                            items: page
                                .items
                                .into_iter()
                                .filter(|face| {
                                    face.kind == catalog::people::FaceAssignmentKind::Suggested
                                })
                                .collect(),
                            total: page.total,
                            offset: page.offset,
                        })
                    }
                    TriageQueueSource::ReviewQueue => {
                        catalog::people::list_review_queue_page_cancellable(
                            &root,
                            None,
                            0,
                            500,
                            cancelled.clone(),
                        )
                    }
                }
            });
            // The rail's PEOPLE switcher lists everyone with pending
            // suggestions, most first.
            let switcher = cx.background_executor().spawn(async move {
                catalog::people::list_people_page_sorted_cancellable(
                    &switcher_root,
                    None,
                    catalog::people::PeopleSort::Review,
                    0,
                    40,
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
                let Some(triage) = &mut this.people_triage else {
                    return;
                };
                if let Ok(page) = page {
                    triage.faces = page.items;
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

    /// Leaves triage and rebuilds the people pages (counts changed). Returns
    /// to the triaged person's page when it still exists.
    pub(crate) fn exit_people_triage(&mut self, cx: &mut Context<Self>) {
        self.scheduler.clear_scope(TRIAGE_SCOPE);
        let person_id = self
            .people_triage
            .as_ref()
            .and_then(|triage| triage.person_id);
        self.people_triage_generation = self.people_triage_generation.wrapping_add(1);
        self.people_triage_cancelled.store(true, Ordering::Release);
        self.people_triage = None;
        self.triage_filmstrip_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
        if let Some(person_id) = person_id {
            self.selected_person = Some(person_id);
            self.people_special_page = None;
            self.people_page = 0;
        }
        self.refresh_people_page(cx);
        cx.notify();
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
        let Some(face) = triage.current() else {
            return;
        };
        let decisions = vec![(face.face_id, face.person_id, decision)];
        let applied = self.apply_people_decision_batch(decisions, cx);
        let Some(triage) = &mut self.people_triage else {
            return;
        };
        if applied {
            triage.cursor += 1;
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

    /// Replaces the triage render scope with the current face's crop; called
    /// after the main-view match (the directory arm borrows `&self`).
    pub(crate) fn refresh_triage_scope(&mut self, cx: &mut Context<Self>) {
        let Some(triage) = &self.people_triage else {
            return;
        };
        let mut request = triage
            .current()
            .map(|face| {
                (
                    face.path.clone(),
                    RenderVariant::face_crop(face.face_id, face.bounds, 640),
                    JobPriority::INTERACTIVE,
                )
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
        for (path, variant) in upcoming {
            request.push((path, variant, JobPriority::INTERACTIVE));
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
        let in_flight = !self.pending_people_decisions.is_empty();
        let decision_error = self.people_decision_error.clone();
        let mut center = div().flex().flex_col().items_center().justify_center();
        if let Some(face) = current {
            let confidence = face
                .confidence
                .map(|value| format!("{}%", (value * 100.0).round() as i64))
                .unwrap_or_else(|| "—".to_owned());
            let file_name = face.path.file_name().map_or_else(
                || face.path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let identity = self.render_identity_for(&face.path);
            let crop_variant = RenderVariant::face_crop(face.face_id, face.bounds, 640);
            let state = self
                .thumbnails
                .state_for_variant(&face.path, identity, crop_variant);
            let face_image = match state {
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
            };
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
                        .child(div().max_w(px(520.0)).truncate().child(file_name)),
                )
                .child(
                    div()
                        .mt_4()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            ui::button("triage-reject", "Reject — N", ui::ButtonVariant::Danger)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.people_grid_focus.focus(window);
                                    this.decide_triage_current(PeopleDecision::Reject, cx);
                                })),
                        )
                        .child(
                            ui::button(
                                "triage-not-a-face",
                                "Not a face — E",
                                ui::ButtonVariant::Default,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.people_grid_focus.focus(window);
                                    this.decide_triage_current(PeopleDecision::NotFace, cx);
                                },
                            )),
                        )
                        .child(
                            ui::button("triage-accept", "Accept — Y", ui::ButtonVariant::Primary)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.people_grid_focus.focus(window);
                                    this.decide_triage_current(PeopleDecision::Confirm, cx);
                                })),
                        ),
                );
        } else {
            center = center.child(
                div()
                    .p_6()
                    .text_sm()
                    .text_color(rgb(ui::TEXT_DIM))
                    .child("No more suggestions for this person."),
            );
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
                                                this.people_grid_focus.focus(window);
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
                                                    this.scheduler.clear_scope(TRIAGE_SCOPE);
                                                    this.people_triage_generation = this
                                                        .people_triage_generation
                                                        .wrapping_add(1);
                                                    this.people_triage_cancelled
                                                        .store(true, Ordering::Release);
                                                    this.people_triage = None;
                                                    this.selected_person = Some(person_id);
                                                    this.people_special_page = None;
                                                    this.people_page = 0;
                                                    this.refresh_people_page(cx);
                                                    cx.notify();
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
                                                this.scheduler.clear_scope(TRIAGE_SCOPE);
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
                                        .children(triage.switcher.iter().enumerate().map(
                                            |(index, entry)| {
                                                let entry_id = entry.person_id;
                                                let entry_name = entry.name.clone();
                                                let active = triage.person_id == Some(entry_id);
                                                div()
                                                    .id(("triage-switcher", index))
                                                    .debug_selector(move || {
                                                        format!(
                                                            "#triage-switcher-{}",
                                                            entry.person_id
                                                        )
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
                                    ScrollbarTarget::TriageSwitcher,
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
                    .on_action(cx.listener(|this, _: &TriageExit, _, cx| {
                        if this.dismiss_top_overlay(cx) {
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
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.people_grid_focus);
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
                            ScrollbarTarget::TriageFilmstrip,
                            cx,
                        )),
                )
            })
            .into_any_element()
    }
}
