//! "Move to…": choosing the album's new parent from the library's folders.
//!
//! The import destination picker's navigation in a card: the folder on
//! screen, a row to go up, the folders below it to go into, and a row to
//! make a new one. The album's own row cannot be entered — so none of its
//! subfolders can be chosen — and "Move here" is offered only where the
//! album can actually go. The card is the explicit choice, so the move that
//! follows asks nothing more.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use gpui::{
    AnyElement, Context, Div, KeyDownEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    ScrollHandle, Stateful, Window, canvas, div, point, px, rgb,
};

use super::*;
use crate::ui::{self, ButtonVariant};

/// The highest the folder list grows before it scrolls.
const LIST_MAX_HEIGHT: f32 = 264.0;
const MIN_THUMB_HEIGHT: f32 = 28.0;

/// The folder list of the "Move to…" card.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AlbumFolderPicker {
    /// The album being moved (library-absolute).
    pub(crate) album: PathBuf,
    /// The folder on screen: what "Move here" picks.
    pub(crate) directory: PathBuf,
    /// Its subfolders by name; `None` while it is being read.
    pub(super) entries: Option<Vec<String>>,
    /// Photos the catalog still lists where the album would land in it,
    /// once known.
    occupied: Option<usize>,
    /// Why the album cannot move into the folder on screen, as of the last
    /// listing — computed once per load, not on every paint.
    hint: Option<String>,
    /// Discards a listing that arrives after the user navigated on.
    generation: u64,
    /// The name being typed while the "New folder" row is open.
    new_folder: Option<String>,
    /// A note for the new-folder input, when one is open ("" = none).
    error: String,
}

impl AlbumFolderPicker {
    /// Open the "New folder" row with a name already typed into it.
    pub(super) fn name_new_folder(&mut self, name: impl Into<String>) {
        self.new_folder = Some(name.into());
    }

    /// Whether the folder on screen has been read. Until it has, nothing
    /// can be moved into it.
    pub(crate) fn is_read(&self) -> bool {
        self.entries.is_some()
    }

    pub(crate) fn new(album: PathBuf, root: PathBuf) -> Self {
        Self {
            album,
            directory: root,
            entries: None,
            occupied: None,
            generation: 0,
            new_folder: None,
            error: String::new(),
            hint: None,
        }
    }
}

/// A folder's subfolders by name, case-insensitively sorted: what the tree
/// lists, without dot-folders and the catalog folder. Links are not
/// followed, as in the tree.
fn read_subfolders(directory: &Path) -> anyhow::Result<Vec<String>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == catalog::CATALOG_DIR {
            continue;
        }
        entries.push(name);
    }
    entries.sort_by_key(|name| name.to_lowercase());
    Ok(entries)
}

/// A line of the folder list that is not a folder.
fn picker_note(text: &str) -> Div {
    div()
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .h(px(28.0))
        .px_2()
        .text_sm()
        .text_color(rgb(ui::TEXT_DIM))
        .child(text.to_owned())
}

/// A row of the folder list. A row that is not `enabled` is shown but does
/// nothing: the album's own, which must not be entered.
fn picker_row_body(
    row: Stateful<Div>,
    label: String,
    enabled: bool,
    action: impl Fn(&mut PictureBrowser, &mut Context<PictureBrowser>) + 'static,
    cx: &mut Context<PictureBrowser>,
) -> AnyElement {
    // `flex_none`: the list is height-capped and scrolls, and a row that
    // may shrink is squeezed to nothing instead (GPUI 0.2.2).
    row.w_full()
        .flex_none()
        .flex()
        .items_center()
        .h(px(28.0))
        .px_2()
        .rounded_sm()
        .text_sm()
        .text_color(rgb(if enabled { ui::TEXT } else { ui::TEXT_FAINT }))
        .when(enabled, |row| {
            row.cursor_pointer()
                .hover(|this| this.bg(rgb(ui::DEFAULT_SURFACE)))
                .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
        })
        .truncate()
        .child(label)
        .into_any_element()
}

/// The thumb of the folder list's scrollbar, relative to the list's top.
struct Thumb {
    height: Pixels,
    /// How far the thumb can move.
    travel: Pixels,
    top: Pixels,
}

/// `None` while the list fits and there is nothing to scroll.
fn scroll_thumb(handle: &ScrollHandle) -> Option<Thumb> {
    let viewport_height = handle.bounds().size.height;
    let max_offset = handle.max_offset().height;
    if viewport_height <= px(0.0) || max_offset <= px(0.0) {
        return None;
    }
    let content_height = viewport_height + max_offset;
    let height = (viewport_height * (viewport_height / content_height))
        .clamp(px(MIN_THUMB_HEIGHT), viewport_height);
    let travel = (viewport_height - height).max(px(0.0));
    // A scrolled-down list keeps a negative offset.
    let scroll_offset = (-handle.offset().y).clamp(px(0.0), max_offset);
    Some(Thumb {
        height,
        travel,
        top: travel * (scroll_offset / max_offset),
    })
}

impl PictureBrowser {
    /// The context menu's "Move to…".
    pub(crate) fn open_album_folder_picker(
        &mut self,
        album: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_context_menu = None;
        self.selection_context_menu = None;
        self.selections_menu_open = false;
        let root = self.settings.root.clone();
        self.album_move.dialog = Some(AlbumMoveDialog::Picker(AlbumFolderPicker::new(album, root)));
        window.focus(&self.album_move.focus);
        self.load_album_folder_picker(cx);
        cx.notify();
    }

    /// Read the folder on screen, and whether the catalog still has records
    /// where the album would land in it.
    fn load_album_folder_picker(&mut self, cx: &mut Context<Self>) {
        let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.as_mut() else {
            return;
        };
        picker.entries = None;
        picker.occupied = None;
        picker.error = String::new();
        picker.generation = picker.generation.wrapping_add(1);
        let generation = picker.generation;
        let directory = picker.directory.clone();
        let album_name: OsString = picker.album.file_name().unwrap_or_default().to_os_string();
        let root = self.settings.root.clone();
        let reading = cx.background_executor().spawn(async move {
            let entries = read_subfolders(&directory);
            let records = match directory.join(&album_name).strip_prefix(&root) {
                Ok(relative) => catalog::album_move::destination_records(&root, relative)
                    .map(|records| records.assets),
                Err(_) => Ok(0),
            };
            (entries, records)
        });
        cx.spawn(async move |this, cx| {
            let (entries, records) = reading.await;
            this.update(cx, |this, cx| {
                let Some(AlbumMoveDialog::Picker(picker)) = this.album_move.dialog.as_mut() else {
                    return;
                };
                if picker.generation != generation {
                    return;
                }
                match (entries, records) {
                    (Ok(entries), Ok(records)) => {
                        picker.entries = Some(entries);
                        picker.occupied = Some(records);
                    }
                    (Err(error), _) | (_, Err(error)) => {
                        picker.error = format!("This folder could not be read: {error:#}");
                        picker.entries = Some(Vec::new());
                    }
                }
                this.record_hint();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Why the album cannot move into the folder on screen, in the words
    /// every other refusal of this feature uses. The filesystem part is
    /// computed when the listing arrives ([`Self::record_hint`]); what is
    /// here is what a paint shows.
    fn album_folder_picker_hint(&self, picker: &AlbumFolderPicker) -> Option<String> {
        picker.hint.clone()
    }

    /// Set the hint from the folder as it is now. Called when the listing
    /// arrives, off the paint path.
    fn record_hint(&mut self) {
        let (album, directory, occupied, error) = match self.album_move.dialog.as_ref() {
            Some(AlbumMoveDialog::Picker(picker)) => (
                picker.album.clone(),
                picker.directory.clone(),
                picker.occupied,
                picker.error.clone(),
            ),
            _ => return,
        };
        let hint = match (
            album.parent() == Some(directory.as_path()),
            fs::symlink_metadata(directory.join(album.file_name().unwrap_or_default())).is_ok(),
            occupied.filter(|photos| *photos > 0),
        ) {
            (true, _, _) => {
                Some(self.move_problem_message(&MoveProblem::AlreadyThere, &album, &directory))
            }
            (_, true, _) => {
                Some(self.move_problem_message(&MoveProblem::NameTaken, &album, &directory))
            }
            (_, _, Some(photos)) => Some(self.move_problem_message(
                &MoveProblem::DestinationOccupied(photos),
                &album,
                &directory,
            )),
            (false, false, None) => (!error.is_empty()).then_some(error),
        };
        if let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.as_mut() {
            picker.hint = hint;
        }
    }

    /// Whether "Move here" is on offer: the folder was read, and nothing
    /// keeps the album out of it.
    fn album_folder_picker_offers_move(&self, picker: &AlbumFolderPicker) -> bool {
        picker.is_read() && self.album_folder_picker_hint(picker).is_none()
    }

    fn navigate_album_folder_picker(&mut self, directory: PathBuf, cx: &mut Context<Self>) {
        let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.as_mut() else {
            return;
        };
        picker.directory = directory;
        picker.new_folder = None;
        picker.error.clear();
        self.load_album_folder_picker(cx);
        cx.notify();
    }

    /// `Esc` on the card: a folder name being typed is backed out first.
    /// Returns whether there was one to dismiss.
    pub(crate) fn album_folder_picker_dismiss_new_folder(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.as_mut() else {
            return false;
        };
        if picker.new_folder.take().is_some() {
            picker.error.clear();
            cx.notify();
            true
        } else {
            false
        }
    }

    /// "Move here": the folder on screen becomes the album's new parent.
    pub(crate) fn album_folder_picker_move_here(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.clone() else {
            return;
        };
        if !self.album_folder_picker_offers_move(&picker) {
            return;
        }
        self.request_album_move(picker.album, picker.directory, false, window, cx);
    }

    /// Keys of the "Move to…" card, other than `Esc`, which the card itself
    /// handles. Enter names a new folder while that row is open; it never
    /// moves the album — that takes the button, as after a drop.
    pub(crate) fn album_folder_picker_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control || keystroke.modifiers.platform || keystroke.modifiers.alt {
            return;
        }
        let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.as_mut() else {
            return;
        };
        let error = &mut picker.error;
        let Some(draft) = picker.new_folder.as_mut() else {
            return;
        };
        match keystroke.key.as_str() {
            "backspace" => {
                draft.pop();
            }
            "enter" => {
                self.album_folder_picker_create_folder(window, cx);
                return;
            }
            _ => {
                // The same idiom as the rename card: a separator is never
                // part of a folder's name, and the card says so; control
                // characters are not inserted.
                if let Some(text) = &keystroke.key_char
                    && (text.contains('/') || text.contains('\\'))
                {
                    *error = "Folder names can't contain \"/\" or \"\\\".".to_owned();
                } else if let Some(text) = &keystroke.key_char
                    && text
                        .chars()
                        .all(|c| !c.is_control() && c != '/' && c != '\\')
                {
                    draft.push_str(text);
                    error.clear();
                }
            }
        }
        cx.notify();
    }

    fn album_folder_picker_create_folder(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // The screenshot tour against the real library must not create
        // folders in it; the scratch suite does.
        if crate::screenshot_tour::real_suite_tour_active() {
            return;
        }
        let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.as_mut() else {
            return;
        };
        let name = picker
            .new_folder
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if name.is_empty() || name.chars().all(|c| c == '.') {
            return;
        }
        let target = picker.directory.join(&name);
        if let Err(error) = fs::create_dir(&target) {
            picker.error = format!("The folder could not be created: {error}");
            cx.notify();
            return;
        }
        // The tree lists this folder from an earlier scan: read it again.
        let parent = picker.directory.clone();
        if let Some(node) = self.model.node_id(&parent) {
            self.model.invalidate(node);
            self.ensure_directory_loaded(node, DirectoryScanPriority::Interactive, cx);
        }
        // Land inside the created folder, as the import picker does.
        self.navigate_album_folder_picker(target, cx);
    }

    /// A named row of the folder list: the ways out of the folder on
    /// screen, and "New folder…".
    fn picker_row(
        &self,
        id: &'static str,
        label: String,
        enabled: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        picker_row_body(
            div().id(id).debug_selector(move || format!("#{id}")),
            label,
            enabled,
            action,
            cx,
        )
    }

    /// A subfolder of the folder on screen: `#album-move-picker-entry-{index}`.
    fn picker_entry_row(
        &self,
        index: usize,
        label: String,
        enabled: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        picker_row_body(
            div()
                .id(("album-move-picker-entry", index))
                .debug_selector(move || format!("#album-move-picker-entry-{index}")),
            label,
            enabled,
            action,
            cx,
        )
    }

    /// The scroll thumb of the folder list. A list that only scrolls with
    /// the wheel is a defect in this app.
    fn picker_scrollbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(geometry) = scroll_thumb(&self.album_move.picker_scroll) else {
            return div().into_any_element();
        };
        let entity = cx.entity();
        let top_when_painted = geometry.top;
        div()
            .id("album-move-picker-scrollbar")
            .debug_selector(|| "#album-move-picker-scrollbar".to_owned())
            .absolute()
            .top(geometry.top)
            .right(px(3.0))
            .w(px(8.0))
            .h(geometry.height)
            .rounded_lg()
            .bg(rgb(ui::SCROLL_THUMB))
            .hover(|this| this.bg(rgb(ui::SCROLL_THUMB_HOVER)))
            .child(canvas(
                |_, _, _| (),
                move |thumb_bounds, _, window, _| {
                    window.on_mouse_event({
                        let entity = entity.clone();
                        move |event: &MouseDownEvent, _, _, cx| {
                            if !thumb_bounds.contains(&event.position) {
                                return;
                            }
                            // Where the thumb was when it was grabbed, so
                            // that the pointer's travel moves it, not the
                            // pointer's distance from its top.
                            let grabbed = (event.position.y, top_when_painted);
                            entity.update(cx, |this, cx| {
                                this.album_move.picker_scroll_drag = Some(grabbed);
                                cx.notify();
                            });
                        }
                    });
                    window.on_mouse_event({
                        let entity = entity.clone();
                        move |_: &MouseUpEvent, _, _, cx| {
                            entity.update(cx, |this, cx| {
                                if this.album_move.picker_scroll_drag.take().is_some() {
                                    cx.notify();
                                }
                            });
                        }
                    });
                    window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
                        if !event.dragging() {
                            return;
                        }
                        let grabbed = entity.read(cx).album_move.picker_scroll_drag;
                        let handle = entity.read(cx).album_move.picker_scroll.clone();
                        let (Some((grabbed_at, top_when_grabbed)), Some(geometry)) =
                            (grabbed, scroll_thumb(&handle))
                        else {
                            return;
                        };
                        if geometry.travel <= px(0.0) {
                            return;
                        }
                        let moved = event.position.y - grabbed_at;
                        let fraction =
                            ((top_when_grabbed + moved) / geometry.travel).clamp(0.0, 1.0);
                        handle.set_offset(point(px(0.0), -(handle.max_offset().height * fraction)));
                        entity.update(cx, |_, cx| cx.notify());
                    });
                },
            ))
            .into_any_element()
    }

    /// The card: the folder on screen, how to leave it, what is in it, and
    /// "Move here" where the album can go.
    pub(crate) fn render_album_folder_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(AlbumMoveDialog::Picker(picker)) = self.album_move.dialog.as_ref() else {
            return div().into_any_element();
        };
        let root = self.settings.root.clone();
        let album_name = picker
            .album
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut list = div()
            .id("album-move-picker-list")
            .debug_selector(|| "#album-move-picker-list".to_owned())
            .max_h(px(LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.album_move.picker_scroll)
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .py_1()
            .pl_1()
            .pr_4()
            .border_1()
            .border_color(rgb(ui::BORDER_STRONG))
            .rounded_md();
        if picker.directory != root {
            let parent = picker.directory.parent().unwrap_or(&root).to_path_buf();
            list = list.child(self.picker_row(
                "album-move-picker-up",
                "↑ Up".to_owned(),
                true,
                move |this, cx| this.navigate_album_folder_picker(parent.clone(), cx),
                cx,
            ));
            list = list.child(self.picker_row(
                "album-move-picker-root",
                "Library root".to_owned(),
                true,
                move |this, cx| this.navigate_album_folder_picker(root.clone(), cx),
                cx,
            ));
        }
        match &picker.entries {
            None => list = list.child(picker_note("Reading…")),
            Some(entries) if entries.is_empty() => {
                list = list.child(picker_note("No subfolders"));
            }
            Some(entries) => {
                for (index, name) in entries.iter().enumerate() {
                    let child = picker.directory.join(name);
                    let is_the_album = child == picker.album;
                    let label = if is_the_album {
                        format!("📁 {name} · the folder being moved")
                    } else {
                        format!("📁 {name}")
                    };
                    list = list.child(self.picker_entry_row(
                        index,
                        label,
                        !is_the_album,
                        move |this, cx| this.navigate_album_folder_picker(child.clone(), cx),
                        cx,
                    ));
                }
            }
        }
        if let Some(draft) = &picker.new_folder {
            list = list.child(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .child(
                        div()
                            .id("album-move-picker-new-folder-input")
                            .debug_selector(|| "#album-move-picker-new-folder-input".to_owned())
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(if picker.error.is_empty() {
                                ui::ACCENT_BORDER
                            } else {
                                ui::DANGER_BORDER
                            }))
                            .bg(rgb(ui::CANVAS_DEEP))
                            .text_sm()
                            .text_color(rgb(if draft.is_empty() {
                                ui::TEXT_FAINT
                            } else {
                                ui::TEXT
                            }))
                            .truncate()
                            .child(if draft.is_empty() {
                                "Folder name".to_owned()
                            } else {
                                draft.clone()
                            }),
                    )
                    .child(
                        ui::button("album-move-picker-create", "Create", ButtonVariant::Default)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.album_folder_picker_create_folder(window, cx);
                            })),
                    )
                    .child(
                        ui::button(
                            "album-move-picker-cancel-new-folder",
                            "Cancel",
                            ButtonVariant::Subtle,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(AlbumMoveDialog::Picker(picker)) =
                                this.album_move.dialog.as_mut()
                            {
                                picker.new_folder = None;
                                picker.error.clear();
                            }
                            cx.notify();
                        })),
                    ),
            );
        } else {
            list = list.child(self.picker_row(
                "album-move-picker-new-folder",
                "📁 New folder…".to_owned(),
                true,
                |this, cx| {
                    if let Some(AlbumMoveDialog::Picker(picker)) = this.album_move.dialog.as_mut() {
                        picker.name_new_folder("");
                    }
                    cx.notify();
                },
                cx,
            ));
        }

        let note = (!picker.error.is_empty()).then(|| picker.error.clone());
        let hint = picker
            .entries
            .is_some()
            .then(|| self.album_folder_picker_hint(picker))
            .flatten();
        // Offered only where the album can go, and then as the one primary
        // action of the card; elsewhere it is a quiet button that does
        // nothing, and the reason for that is on screen above it.
        let move_button = if self.album_folder_picker_offers_move(picker) {
            ui::button(
                "album-move-picker-move",
                "Move here",
                ButtonVariant::Primary,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.album_folder_picker_move_here(window, cx);
            }))
        } else {
            ui::button(
                "album-move-picker-move",
                "Move here",
                ButtonVariant::Default,
            )
            .text_color(rgb(ui::TEXT_INACTIVE))
        };
        let on_screen = self.library_label(&picker.directory);
        div()
            .w(px(520.0))
            .p_5()
            .rounded_md()
            .debug_selector(|| "#album-move-picker".to_owned())
            .bg(rgb(ui::DIALOG))
            .border_1()
            .border_color(rgb(ui::ACCENT_BORDER))
            .child(
                div()
                    .text_lg()
                    .mb_3()
                    .text_color(rgb(ui::TEXT_EMPHASIS))
                    .child("Move album"),
            )
            .child(
                div()
                    .mb_3()
                    .text_color(rgb(ui::TEXT))
                    .child(format!("Move “{album_name}” into…")),
            )
            .child(
                div()
                    .mb_2()
                    .text_sm()
                    .text_color(rgb(ui::TEXT_DIM))
                    .child(format!("Folders in {on_screen}")),
            )
            .child(
                // The list and its thumb share an origin, so the thumb's
                // place is the list's.
                div()
                    .relative()
                    .child(list)
                    .child(self.picker_scrollbar(cx)),
            )
            .when_some(note, |panel, note| {
                panel.child(
                    div()
                        .mt_3()
                        .text_sm()
                        .text_color(rgb(ui::TEXT_DIM))
                        .child(note),
                )
            })
            .when_some(hint, |panel, hint| {
                panel.child(
                    div()
                        .mt_3()
                        .text_sm()
                        .text_color(rgb(ui::TEXT_DIM))
                        .child(hint),
                )
            })
            .child(
                div()
                    .mt_4()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button("album-move-picker-cancel", "Cancel", ButtonVariant::Default)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_album_move(window, cx);
                            })),
                    )
                    .child(move_button),
            )
            .into_any_element()
    }
}
