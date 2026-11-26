//! The modal card a move shows: the "Move to…" picker, the confirmation
//! after a drop, the progress while the move runs, and the report when a
//! move was refused or failed.
//!
//! One frame for every state, so the user is never left guessing whether a
//! move is pending, running or over. A running move has no buttons: there is
//! nothing safe to cancel between the rename and the catalog commit.

use gpui::{AnyElement, Context, Window, div, px, relative, rgb};

use super::*;
use crate::ui::{self, ButtonVariant};

/// How a card can be closed.
enum Buttons {
    None,
    CancelMove,
    Dismiss,
}

impl PictureBrowser {
    pub(crate) fn render_album_move_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.album_move.dialog.as_ref()?;
        let panel = self.render_album_move_card(dialog, cx);
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .debug_selector(|| "#album-move-dialog".to_owned())
                .bg(gpui::rgba(ui::SCRIM))
                .track_focus(&self.album_move.focus)
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    this.album_move_key_down(event, window, cx);
                }))
                .child(panel)
                .into_any_element(),
        )
    }

    fn render_album_move_card(
        &self,
        dialog: &AlbumMoveDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let AlbumMoveDialog::Picker(_) = dialog {
            return self.render_album_folder_picker(cx);
        }
        if let AlbumMoveDialog::Renaming { .. } = dialog {
            return self.render_album_rename_card(dialog, cx);
        }
        let parent_label = match dialog {
            AlbumMoveDialog::Preparing { new_parent, .. }
            | AlbumMoveDialog::Confirm { new_parent, .. }
            | AlbumMoveDialog::Running { new_parent, .. } => self.library_label(new_parent),
            AlbumMoveDialog::Failed { .. }
            | AlbumMoveDialog::Picker(_)
            | AlbumMoveDialog::Renaming { .. } => String::new(),
        };
        let (title, line, detail, buttons) = match dialog {
            AlbumMoveDialog::Preparing { album, .. } => (
                "Move album",
                format!("Checking “{}”…", path_display_name(album)),
                format!("Into “{parent_label}”."),
                Buttons::None,
            ),
            AlbumMoveDialog::Confirm {
                album, contents, ..
            } => (
                "Move album",
                format!("Move “{}” into “{parent_label}”?", path_display_name(album)),
                contents.summary(),
                Buttons::CancelMove,
            ),
            AlbumMoveDialog::Running {
                album,
                waiting,
                renaming,
                ..
            } => (
                if *renaming {
                    "Renaming album"
                } else {
                    "Moving album"
                },
                if *renaming {
                    format!("Renaming “{}”…", path_display_name(album))
                } else {
                    format!(
                        "Moving “{}” into “{parent_label}”…",
                        path_display_name(album)
                    )
                },
                if *waiting {
                    "Waiting for a background update of the library to stop…".to_owned()
                } else {
                    "The catalog is being updated to follow the change.".to_owned()
                },
                Buttons::None,
            ),
            AlbumMoveDialog::Failed { message } => (
                "Album move",
                message.clone(),
                String::new(),
                Buttons::Dismiss,
            ),
            // Shown by its own renderer above.
            AlbumMoveDialog::Picker(_) | AlbumMoveDialog::Renaming { .. } => {
                unreachable!("both have their own renderers")
            }
        };

        let panel = div()
            .w(px(520.0))
            .p_5()
            .rounded_md()
            .debug_selector(|| "#album-move-card".to_owned())
            .bg(rgb(ui::DIALOG))
            .border_1()
            .border_color(rgb(ui::ACCENT_BORDER))
            .child(
                div()
                    .text_lg()
                    .mb_3()
                    .text_color(rgb(ui::TEXT_EMPHASIS))
                    .child(title),
            )
            .child(div().mb_3().text_color(rgb(ui::TEXT)).child(line))
            .when(!detail.is_empty(), |panel| {
                panel.child(
                    div()
                        .mb_3()
                        .text_sm()
                        .text_color(rgb(ui::TEXT_DIM))
                        .child(detail),
                )
            })
            // A determinate bar while the catalog rewrite is under way —
            // the long phase of a large album. The snapshot is refreshed by
            // the poller task started with the job.
            .when_some(
                self.album_job_progress(),
                |panel, (_renaming, done, total)| {
                    let fraction = if total == 0 {
                        0.0
                    } else {
                        done as f32 / total as f32
                    };
                    panel.child(
                        div()
                            .debug_selector(|| "#album-job-progress".to_owned())
                            .mt_1()
                            .mb_3()
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(rgb(ui::TEXT_DIM))
                                    .child(format!(
                                        "Updating the catalog · {} / {} entries",
                                        done, total
                                    )),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "#album-job-progress-track".to_owned())
                                    .mt_1()
                                    .h(px(4.0))
                                    .rounded_sm()
                                    .bg(rgb(ui::BORDER))
                                    .child(
                                        div()
                                            .debug_selector(|| {
                                                "#album-job-progress-fill".to_owned()
                                            })
                                            .h_full()
                                            .rounded_sm()
                                            .bg(rgb(ui::ACCENT))
                                            .w(relative(fraction)),
                                    ),
                            ),
                    )
                },
            )
            .child(match buttons {
                Buttons::None => div(),
                // "Move" is a click, deliberately: a confirmation must not
                // fire from a single keypress.
                Buttons::CancelMove => div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button("album-move-cancel", "Cancel", ButtonVariant::Default).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.dismiss_album_move(window, cx);
                            }),
                        ),
                    )
                    .child(
                        ui::button("album-move-confirm", "Move", ButtonVariant::Primary)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_album_move(cx))),
                    ),
                Buttons::Dismiss => div().flex().justify_end().child(
                    ui::button("album-move-dismiss", "OK", ButtonVariant::Default).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.dismiss_album_move(window, cx);
                        }),
                    ),
                ),
            });
        panel.into_any_element()
    }

    /// A card that closed from a background thread has no window to hand
    /// focus back with; the tree is where the user was acting.
    pub(crate) fn album_move_refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.album_move.refocus) {
            let tree_focus = self.tree_focus.clone();
            cx.defer_in(window, move |_, window, _| window.focus(&tree_focus));
        }
        if std::mem::take(&mut self.album_move.focus_card) {
            let card_focus = self.album_move.focus.clone();
            cx.defer_in(window, move |_, window, _| window.focus(&card_focus));
        }
    }
}

impl PictureBrowser {
    /// The rename card: the folder's name in an input, `Enter` to rename,
    /// `Esc` to close (emptying the input first when there is text).
    fn render_album_rename_card(
        &self,
        dialog: &AlbumMoveDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let AlbumMoveDialog::Renaming { album, name, error } = dialog else {
            unreachable!("only called for the rename card");
        };
        let name = name.clone();
        let caret_visible = self.album_move.rename_caret_visible;
        // The input edits only at the end (characters append, backspace
        // pops), so the caret is always after the last character.
        let input = div()
            .id("album-rename-input")
            .debug_selector(|| "#album-rename-input".to_owned())
            .flex_1()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(rgb(if error.is_none() {
                ui::ACCENT_BORDER
            } else {
                ui::DANGER_BORDER
            }))
            .bg(rgb(ui::CANVAS_DEEP))
            .text_sm()
            .child(
                div()
                    .id("album-rename-input-line")
                    .debug_selector(|| "#album-rename-input-line".to_owned())
                    .flex()
                    .items_center()
                    .min_w_0()
                    .truncate()
                    .when(name.is_empty(), |line| {
                        line.child(
                            div()
                                .truncate()
                                .text_color(rgb(ui::TEXT_FAINT))
                                .child("Folder name"),
                        )
                    })
                    .when(!name.is_empty(), |line| {
                        line.child(
                            div()
                                .truncate()
                                .text_color(rgb(ui::TEXT))
                                .child(name.clone()),
                        )
                    })
                    .when(caret_visible, |line| {
                        line.child(
                            div()
                                .debug_selector(|| "#album-rename-caret".to_owned())
                                .flex_none()
                                .w(px(2.0))
                                .h(px(16.0))
                                .ml(px(0.5))
                                .bg(rgb(ui::TEXT_EMPHASIS)),
                        )
                    }),
            );
        let mut panel = div()
            .w(px(520.0))
            .p_5()
            .rounded_md()
            .debug_selector(|| "#album-rename-card".to_owned())
            .bg(rgb(ui::DIALOG))
            .border_1()
            .border_color(rgb(ui::ACCENT_BORDER))
            .child(
                div()
                    .text_lg()
                    .mb_3()
                    .text_color(rgb(ui::TEXT_EMPHASIS))
                    .child("Rename album"),
            )
            .child(
                div()
                    .mb_3()
                    .text_color(rgb(ui::TEXT))
                    .child(format!("Rename “{}” to…", path_display_name(album))),
            )
            .child(div().flex().items_center().gap_2().child(input).child(
                ui::button("album-rename-submit", "Rename", ButtonVariant::Primary).on_click(
                    cx.listener(|this, _, _, cx| {
                        let (album, typed) = this.album_rename_draft();
                        this.submit_album_rename(album, typed, cx);
                    }),
                ),
            ));
        if let Some(error) = error {
            panel = panel.child(
                div()
                    .mt_3()
                    .text_sm()
                    .text_color(rgb(ui::DANGER_TEXT))
                    .child(error.clone()),
            );
        } else {
            panel = panel.child(
                div()
                    .mt_3()
                    .text_xs()
                    .text_color(rgb(ui::TEXT_DIM))
                    .child("Enter renames the folder and everything in it. Esc closes."),
            );
        }
        panel
            .child(div().mt_3().flex().justify_end().child(
                ui::button("album-rename-cancel", "Cancel", ButtonVariant::Default).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.dismiss_album_move(window, cx);
                    }),
                ),
            ))
            .into_any_element()
    }

    /// What the rename card's input holds right now.
    fn album_rename_draft(&self) -> (PathBuf, String) {
        match &self.album_move.dialog {
            Some(AlbumMoveDialog::Renaming { album, name, .. }) => {
                (album.clone(), name.trim().to_owned())
            }
            _ => (PathBuf::new(), String::new()),
        }
    }
}
