//! Native modal dialogs for album renaming, move confirmation/refusal, and
//! catalog-bounded destination picking (`winio` M5).

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    album_move::{self, MoveDestination, MoveProblem},
    controller::{path_display_name, read_subfolders},
    ui,
};

// ---------------------------------------------------------------------------
// AlbumRenameDialog
// ---------------------------------------------------------------------------

pub struct AlbumRenameInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub root: PathBuf,
    pub album: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AlbumRenameResult {
    Renamed(String),
    Cancelled,
}

pub struct AlbumRenameDialog {
    root: PathBuf,
    album: PathBuf,
    prompt_label: Child<Label>,
    name_edit: Child<Edit>,
    error_label: Child<Label>,
    rename_btn: Child<Button>,
    cancel_btn: Child<Button>,
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum AlbumRenameMessage {
    Redraw,
    NameChanged,
    Accept,
    Cancel,
}

impl Component for AlbumRenameDialog {
    type Error = anyhow::Error;
    type Event = AlbumRenameResult;
    type Init<'a> = AlbumRenameInit<'a>;
    type Message = AlbumRenameMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let current_name = path_display_name(&init.album);
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "Rename Album",
                size: Size::new(420.0, 170.0),
            },
            prompt_label: Label = (&dialog) => {
                text: format!("New name for “{current_name}”:"),
            },
            name_edit: Edit = (&dialog) => {
                text: current_name.clone(),
            },
            error_label: Label = (&dialog) => {
                text: "",
                word_wrap: true,
            },
            rename_btn: Button = (&dialog) => {
                text: "Rename",
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
            },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;
        dialog.set_default_button(Some(&rename_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;

        Ok(Self {
            root: init.root,
            album: init.album,
            prompt_label,
            name_edit,
            error_label,
            rename_btn,
            cancel_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => AlbumRenameMessage::Redraw,
                DialogEvent::Accept => AlbumRenameMessage::Accept,
                DialogEvent::Cancel | DialogEvent::Close => AlbumRenameMessage::Cancel,
            },
            self.prompt_label => {},
            self.name_edit => {
                EditEvent::Change => AlbumRenameMessage::NameChanged,
            },
            self.error_label => {},
            self.rename_btn => {
                ButtonEvent::Click => AlbumRenameMessage::Accept,
            },
            self.cancel_btn => {
                ButtonEvent::Click => AlbumRenameMessage::Cancel,
            },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.prompt_label,
            self.name_edit,
            self.error_label,
            self.rename_btn,
            self.cancel_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            AlbumRenameMessage::Redraw => Ok(true),
            AlbumRenameMessage::NameChanged => {
                self.error_label.set_text("")?;
                Ok(true)
            }
            AlbumRenameMessage::Accept => {
                let candidate = self.name_edit.text()?.trim().to_owned();
                let album_name = path_display_name(&self.album);
                match album_move::check_rename_name(&self.root, &self.album, &candidate) {
                    Ok(()) => {
                        self.dialog.hide()?;
                        sender.output(AlbumRenameResult::Renamed(candidate));
                        Ok(false)
                    }
                    Err(problem) => {
                        let parent_rel = self
                            .album
                            .parent()
                            .and_then(|p| p.strip_prefix(&self.root).ok())
                            .map(|p| {
                                if p.as_os_str().is_empty() {
                                    album_move::LIBRARY_ROOT_LABEL.to_owned()
                                } else {
                                    p.to_string_lossy().into_owned()
                                }
                            })
                            .unwrap_or_else(|| album_move::LIBRARY_ROOT_LABEL.to_owned());
                        let msg = problem.message(
                            &album_name,
                            MoveDestination {
                                parent: &parent_rel,
                                album_path: &candidate,
                            },
                        );
                        self.error_label.set_text(msg)?;
                        Ok(true)
                    }
                }
            }
            AlbumRenameMessage::Cancel => {
                self.dialog.hide()?;
                sender.output(AlbumRenameResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut buttons = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.rename_btn => { column: 2, row: 0, width: 88.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "auto,auto,1*,auto").unwrap(),
            self.prompt_label => { column: 0, row: 0, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 6.0) },
            self.name_edit => { column: 0, row: 1, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
            self.error_label => { column: 0, row: 2, halign: HAlign::Stretch, valign: VAlign::Top, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 4.0) },
            buttons => { column: 0, row: 3, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// AlbumMoveConfirmDialog & AlbumMoveRefusedDialog
// ---------------------------------------------------------------------------

pub struct AlbumMoveConfirmInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub show_cancel: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmResult {
    Confirmed,
    Cancelled,
}

pub struct AlbumMoveConfirmDialog {
    show_cancel: bool,
    body_label: Child<Label>,
    confirm_btn: Child<Button>,
    cancel_btn: Child<Button>,
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum ConfirmMessage {
    Redraw,
    Confirm,
    Cancel,
}

impl Component for AlbumMoveConfirmDialog {
    type Error = anyhow::Error;
    type Event = ConfirmResult;
    type Init<'a> = AlbumMoveConfirmInit<'a>;
    type Message = ConfirmMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: init.title,
                size: Size::new(460.0, 180.0),
            },
            body_label: Label = (&dialog) => {
                text: init.body,
                word_wrap: true,
            },
            confirm_btn: Button = (&dialog) => {
                text: init.confirm_label,
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
                visible: init.show_cancel,
            },
        }
        dialog.set_default_button(Some(&confirm_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;

        Ok(Self {
            show_cancel: init.show_cancel,
            body_label,
            confirm_btn,
            cancel_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => ConfirmMessage::Redraw,
                DialogEvent::Accept => ConfirmMessage::Confirm,
                DialogEvent::Cancel | DialogEvent::Close => ConfirmMessage::Cancel,
            },
            self.body_label => {},
            self.confirm_btn => {
                ButtonEvent::Click => ConfirmMessage::Confirm,
            },
            self.cancel_btn => {
                ButtonEvent::Click => ConfirmMessage::Cancel,
            },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.body_label,
            self.confirm_btn,
            self.cancel_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            ConfirmMessage::Redraw => Ok(true),
            ConfirmMessage::Confirm => {
                self.dialog.hide()?;
                sender.output(ConfirmResult::Confirmed);
                Ok(false)
            }
            ConfirmMessage::Cancel => {
                self.dialog.hide()?;
                sender.output(ConfirmResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut buttons = if self.show_cancel {
            layout! {
                Grid::from_str("1*,auto,auto", "auto").unwrap(),
                self.cancel_btn => { column: 1, row: 0, width: 92.0, margin: Margin::new_all_same(4.0) },
                self.confirm_btn => { column: 2, row: 0, width: 92.0, margin: Margin::new_all_same(4.0) },
            }
        } else {
            layout! {
                Grid::from_str("1*,auto", "auto").unwrap(),
                self.confirm_btn => { column: 1, row: 0, width: 92.0, margin: Margin::new_all_same(4.0) },
            }
        };
        let mut root = layout! {
            Grid::from_str("1*", "1*,auto").unwrap(),
            self.body_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Top, margin: ui::margin_ltrb(16.0, 16.0, 16.0, 8.0) },
            buttons => { column: 0, row: 1, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// AlbumMovePickerDialog (catalog-bounded destination picker + New Folder)
// ---------------------------------------------------------------------------

pub struct AlbumMovePickerInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub root: PathBuf,
    pub album: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AlbumMovePickerResult {
    Selected(PathBuf),
    Cancelled,
}

pub struct AlbumMovePickerDialog {
    root: PathBuf,
    album: PathBuf,
    current_dir: PathBuf,
    entries: Vec<String>,
    header_label: Child<Label>,
    up_btn: Child<Button>,
    open_btn: Child<Button>,
    list: Child<ListBox>,
    new_folder_edit: Child<Edit>,
    create_folder_btn: Child<Button>,
    hint_label: Child<Label>,
    move_btn: Child<Button>,
    cancel_btn: Child<Button>,
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum AlbumMovePickerMessage {
    Redraw,
    GoUp,
    OpenSelected,
    SelectionChanged,
    CreateFolder,
    Accept,
    Cancel,
}

impl AlbumMovePickerDialog {
    fn selected_entry_index(&self) -> Result<Option<usize>> {
        for idx in 0..self.entries.len() {
            if self.list.is_selected(idx)? {
                return Ok(Some(idx));
            }
        }
        Ok(None)
    }

    fn refresh_directory(&mut self) -> Result<()> {
        let rel = self
            .current_dir
            .strip_prefix(&self.root)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| album_move::LIBRARY_ROOT_LABEL.to_owned());
        self.header_label.set_text(format!("Destination: {rel}"))?;
        self.up_btn.set_enabled(self.current_dir != self.root)?;

        self.list.clear()?;
        self.entries = read_subfolders(&self.current_dir).unwrap_or_default();
        for name in &self.entries {
            self.list.push(name)?;
        }
        self.open_btn.set_enabled(false)?;

        let album_name = path_display_name(&self.album);
        match album_move::check(&self.root, &self.album, &self.current_dir) {
            Ok(()) => {
                self.move_btn.set_enabled(true)?;
                self.hint_label.set_text("")?;
            }
            Err(problem) => {
                self.move_btn.set_enabled(false)?;
                let msg = format_move_problem(&self.root, &album_name, &self.current_dir, &problem);
                self.hint_label.set_text(msg)?;
            }
        }
        Ok(())
    }
}

pub fn format_move_problem(
    root: &Path,
    album_name: &str,
    new_parent: &Path,
    problem: &MoveProblem,
) -> String {
    let parent_rel = new_parent
        .strip_prefix(root)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| album_move::LIBRARY_ROOT_LABEL.to_owned());
    let dest_rel = new_parent
        .join(album_name)
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| album_name.to_owned());
    problem.message(
        album_name,
        MoveDestination {
            parent: &parent_rel,
            album_path: &dest_rel,
        },
    )
}

impl Component for AlbumMovePickerDialog {
    type Error = anyhow::Error;
    type Event = AlbumMovePickerResult;
    type Init<'a> = AlbumMovePickerInit<'a>;
    type Message = AlbumMovePickerMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let album_name = path_display_name(&init.album);
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(true);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: format!("Move “{album_name}” to…"),
                size: Size::new(500.0, 420.0),
            },
            header_label: Label = (&dialog) => {
                text: "",
            },
            up_btn: Button = (&dialog) => {
                text: "Up",
            },
            open_btn: Button = (&dialog) => {
                text: "Open",
                enabled: false,
            },
            list: ListBox = (&dialog),
            new_folder_edit: Edit = (&dialog) => {
                text: "",
                hint: "New folder name…",
            },
            create_folder_btn: Button = (&dialog) => {
                text: "New Folder",
            },
            hint_label: Label = (&dialog) => {
                text: "",
                word_wrap: true,
            },
            move_btn: Button = (&dialog) => {
                text: "Move Here",
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
            },
        }
        let _ = header_label.set_trimming(TextTrimming::EndEllipsis);
        hint_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;
        dialog.set_default_button(Some(&move_btn))?;
        dialog.center_on_owner()?;

        let mut picker = Self {
            root: init.root.clone(),
            album: init.album,
            current_dir: init.root,
            entries: Vec::new(),
            header_label,
            up_btn,
            open_btn,
            list,
            new_folder_edit,
            create_folder_btn,
            hint_label,
            move_btn,
            cancel_btn,
            dialog,
        };
        picker.refresh_directory()?;
        picker.dialog.show()?;
        Ok(picker)
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => AlbumMovePickerMessage::Redraw,
                DialogEvent::Accept => AlbumMovePickerMessage::Accept,
                DialogEvent::Cancel | DialogEvent::Close => AlbumMovePickerMessage::Cancel,
            },
            self.header_label => {},
            self.up_btn => {
                ButtonEvent::Click => AlbumMovePickerMessage::GoUp,
            },
            self.open_btn => {
                ButtonEvent::Click => AlbumMovePickerMessage::OpenSelected,
            },
            self.list => {
                ListBoxEvent::Select => AlbumMovePickerMessage::SelectionChanged,
            },
            self.new_folder_edit => {},
            self.create_folder_btn => {
                ButtonEvent::Click => AlbumMovePickerMessage::CreateFolder,
            },
            self.hint_label => {},
            self.move_btn => {
                ButtonEvent::Click => AlbumMovePickerMessage::Accept,
            },
            self.cancel_btn => {
                ButtonEvent::Click => AlbumMovePickerMessage::Cancel,
            },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.header_label,
            self.up_btn,
            self.open_btn,
            self.list,
            self.new_folder_edit,
            self.create_folder_btn,
            self.hint_label,
            self.move_btn,
            self.cancel_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            AlbumMovePickerMessage::Redraw => Ok(true),
            AlbumMovePickerMessage::GoUp => {
                if self.current_dir != self.root
                    && let Some(parent) = self.current_dir.parent()
                    && parent.starts_with(&self.root)
                {
                    self.current_dir = parent.to_path_buf();
                    self.refresh_directory()?;
                }
                Ok(true)
            }
            AlbumMovePickerMessage::SelectionChanged => {
                let can_enter = self
                    .selected_entry_index()?
                    .and_then(|idx| self.entries.get(idx))
                    .is_some_and(|name| self.current_dir.join(name) != self.album);
                self.open_btn.set_enabled(can_enter)?;
                Ok(true)
            }
            AlbumMovePickerMessage::OpenSelected => {
                if let Some(idx) = self.selected_entry_index()?
                    && let Some(name) = self.entries.get(idx)
                {
                    let next = self.current_dir.join(name);
                    if next != self.album && next.is_dir() {
                        self.current_dir = next;
                        self.refresh_directory()?;
                    }
                }
                Ok(true)
            }
            AlbumMovePickerMessage::CreateFolder => {
                let name = self.new_folder_edit.text()?.trim().to_owned();
                if name.is_empty()
                    || name.contains('/')
                    || name.contains('\\')
                    || name.starts_with('.')
                {
                    self.hint_label
                        .set_text("Enter a valid folder name (no slashes or leading dot).")?;
                    return Ok(true);
                }
                let created = self.current_dir.join(&name);
                match fs::create_dir(&created) {
                    Ok(()) => {
                        self.new_folder_edit.set_text("")?;
                        self.current_dir = created;
                        self.refresh_directory()?;
                    }
                    Err(error) => {
                        self.hint_label
                            .set_text(format!("Could not create folder: {error}"))?;
                    }
                }
                Ok(true)
            }
            AlbumMovePickerMessage::Accept => {
                if album_move::check(&self.root, &self.album, &self.current_dir).is_ok() {
                    self.dialog.hide()?;
                    sender.output(AlbumMovePickerResult::Selected(self.current_dir.clone()));
                    Ok(false)
                } else {
                    Ok(true)
                }
            }
            AlbumMovePickerMessage::Cancel => {
                self.dialog.hide()?;
                sender.output(AlbumMovePickerResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut nav = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.header_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.up_btn => { column: 1, row: 0, width: 64.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 6.0, 0.0) },
            self.open_btn => { column: 2, row: 0, width: 68.0, valign: VAlign::Center },
        };
        let mut new_row = layout! {
            Grid::from_str("1*,auto", "auto").unwrap(),
            self.new_folder_edit => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.create_folder_btn => { column: 1, row: 0, width: 100.0, valign: VAlign::Center },
        };
        let mut buttons = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 92.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.move_btn => { column: 2, row: 0, width: 100.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "auto,1*,auto,auto,auto").unwrap(),
            nav => { column: 0, row: 0, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 8.0) },
            self.list => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 8.0) },
            new_row => { column: 0, row: 2, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
            self.hint_label => { column: 0, row: 3, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 2.0, 14.0, 4.0) },
            buttons => { column: 0, row: 4, margin: ui::margin_ltrb(14.0, 6.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}
