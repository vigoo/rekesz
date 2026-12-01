//! The modal card a move shows: the "Move to…" picker, the confirmation
//! after a drop, the progress while the move runs, and the report when a
//! move was refused or failed.
//!
//! One frame for every state, so the user is never left guessing whether a
//! move is pending, running or over. A running move has no buttons: there is
//! nothing safe to cancel between the rename and the catalog commit.

use gpui::{AnyElement, Context, Window, div, rgb};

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
            ui::dialog_backdrop("album-move-dialog")
                .track_focus(&self.album_move.focus)
                .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                    this.handle_album_move_escape(window, cx);
                    cx.stop_propagation();
                }))
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    this.album_move_key_down(event, window, cx);
                }))
                .child(panel)
                .focus_trap("album-move-dialog-trap", &self.album_move.focus)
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

        let panel = ui::dialog_card("album-move-card", 520.0)
            .p_5()
            .gap_3()
            .border_color(rgb(ui::ACCENT_BORDER))
            .child(ui::dialog_title(title))
            .child(div().text_color(rgb(ui::TEXT)).child(line))
            .when(!detail.is_empty(), |panel| {
                panel.child(ui::dialog_subtitle(detail))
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
                                    .child(ui::progress_bar("album-job-progress-fill", fraction)),
                            ),
                    )
                },
            )
            .child(match buttons {
                Buttons::None => div().into_any_element(),
                // "Move" is a click, deliberately: a confirmation must not
                // fire from a single keypress.
                Buttons::CancelMove => ui::dialog_footer()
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
                    )
                    .into_any_element(),
                Buttons::Dismiss => ui::dialog_footer()
                    .child(
                        ui::button("album-move-dismiss", "OK", ButtonVariant::Default).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.dismiss_album_move(window, cx);
                            }),
                        ),
                    )
                    .into_any_element(),
            });
        panel.into_any_element()
    }

    /// A card that closed from a background thread has no window to hand
    /// focus back with; the tree is where the user was acting.
    pub(crate) fn album_move_refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.album_move.refocus) {
            let tree_focus = self.tree_focus.clone();
            cx.defer_in(window, move |_, window, cx| window.focus(&tree_focus, cx));
        }
        if std::mem::take(&mut self.album_move.focus_card) {
            let card_focus = self.album_move.focus.clone();
            cx.defer_in(window, move |_, window, cx| window.focus(&card_focus, cx));
        }
    }
}

impl PictureBrowser {
    /// The rename card: the folder's name in a `gpui-kit` `Input`, `Enter` to
    /// rename, `Esc` to close (emptying the input first when there is text).
    fn render_album_rename_card(
        &self,
        dialog: &AlbumMoveDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let AlbumMoveDialog::Renaming {
            album,
            input,
            error,
        } = dialog
        else {
            unreachable!("only called for the rename card");
        };
        let mut panel = ui::dialog_card("album-rename-card", 520.0)
            .p_5()
            .gap_3()
            .border_color(rgb(ui::ACCENT_BORDER))
            .child(ui::dialog_title("Rename album"))
            .child(
                div()
                    .text_color(rgb(ui::TEXT))
                    .child(format!("Rename “{}” to…", path_display_name(album))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::input_field("album-rename-input", input)),
                    )
                    .child(
                        ui::button("album-rename-submit", "Rename", ButtonVariant::Primary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let (album, typed) = this.album_rename_draft(cx);
                                this.submit_album_rename(album, typed, cx);
                            })),
                    ),
            );
        if let Some(error) = error {
            panel = panel.child(ui::inline_error(error.clone()));
        } else {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(ui::TEXT_DIM))
                    .child("Enter renames the folder and everything in it. Esc closes."),
            );
        }
        panel
            .child(ui::dialog_footer().child(
                ui::button("album-rename-cancel", "Cancel", ButtonVariant::Default).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.dismiss_album_move(window, cx);
                    }),
                ),
            ))
            .into_any_element()
    }

    /// What the rename card's input holds right now.
    pub(super) fn album_rename_draft(&self, cx: &App) -> (PathBuf, String) {
        match &self.album_move.dialog {
            Some(AlbumMoveDialog::Renaming { album, input, .. }) => {
                (album.clone(), input.read(cx).value().trim().to_owned())
            }
            _ => (PathBuf::new(), String::new()),
        }
    }
}
