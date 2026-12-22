//! Native modal dialogs for album renaming, move confirmation/refusal, and
//! catalog-bounded destination picking (`winio` M5).

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    album_move::{self, MoveDestination, MoveProblem},
    catalog,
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
// NewFolderDialog
// ---------------------------------------------------------------------------

pub struct NewFolderInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub root: PathBuf,
    pub parent: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NewFolderResult {
    Created(PathBuf),
    Cancelled,
}

pub struct NewFolderDialog {
    root: PathBuf,
    parent: PathBuf,
    prompt_label: Child<Label>,
    name_edit: Child<Edit>,
    error_label: Child<Label>,
    create_btn: Child<Button>,
    cancel_btn: Child<Button>,
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum NewFolderMessage {
    Redraw,
    NameChanged,
    Accept,
    Cancel,
}

fn format_new_folder_problem(
    root: &Path,
    folder_name: &str,
    parent: &Path,
    problem: &MoveProblem,
) -> String {
    if let MoveProblem::Io(error) = problem {
        return format!("“{folder_name}” could not be created: {error}.");
    }
    format_move_problem(root, folder_name, parent, problem)
}

impl Component for NewFolderDialog {
    type Error = anyhow::Error;
    type Event = NewFolderResult;
    type Init<'a> = NewFolderInit<'a>;
    type Message = NewFolderMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let prompt = if init.parent == init.root {
            format!("New folder in {}:", album_move::LIBRARY_ROOT_LABEL)
        } else {
            format!("New folder in “{}”:", path_display_name(&init.parent))
        };
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "New Folder",
                size: Size::new(420.0, 170.0),
            },
            prompt_label: Label = (&dialog) => {
                text: prompt,
            },
            name_edit: Edit = (&dialog) => {
                text: "",
                hint: "Folder name…",
            },
            error_label: Label = (&dialog) => {
                text: "",
                word_wrap: true,
            },
            create_btn: Button = (&dialog) => {
                text: "Create",
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
            },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;
        dialog.set_default_button(Some(&create_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;

        Ok(Self {
            root: init.root,
            parent: init.parent,
            prompt_label,
            name_edit,
            error_label,
            create_btn,
            cancel_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => NewFolderMessage::Redraw,
                DialogEvent::Accept => NewFolderMessage::Accept,
                DialogEvent::Cancel | DialogEvent::Close => NewFolderMessage::Cancel,
            },
            self.prompt_label => {},
            self.name_edit => {
                EditEvent::Change => NewFolderMessage::NameChanged,
            },
            self.error_label => {},
            self.create_btn => {
                ButtonEvent::Click => NewFolderMessage::Accept,
            },
            self.cancel_btn => {
                ButtonEvent::Click => NewFolderMessage::Cancel,
            },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.prompt_label,
            self.name_edit,
            self.error_label,
            self.create_btn,
            self.cancel_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            NewFolderMessage::Redraw => Ok(true),
            NewFolderMessage::NameChanged => {
                self.error_label.set_text("")?;
                Ok(true)
            }
            NewFolderMessage::Accept => {
                let candidate = self.name_edit.text()?.trim().to_owned();
                match album_move::create_folder(&self.root, &self.parent, &candidate) {
                    Ok(created_path) => {
                        self.dialog.hide()?;
                        sender.output(NewFolderResult::Created(created_path));
                        Ok(false)
                    }
                    Err(problem) => {
                        let msg = format_new_folder_problem(
                            &self.root,
                            &candidate,
                            &self.parent,
                            &problem,
                        );
                        self.error_label.set_text(msg)?;
                        Ok(true)
                    }
                }
            }
            NewFolderMessage::Cancel => {
                self.dialog.hide()?;
                sender.output(NewFolderResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut buttons = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.create_btn => { column: 2, row: 0, width: 88.0, valign: VAlign::Center },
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
    pub initial_target: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AlbumMovePickerResult {
    Selected(PathBuf),
    Cancelled,
}

pub struct AlbumMovePickerDialog {
    root: PathBuf,
    album: PathBuf,
    selected_dir: PathBuf,
    expanded_paths: HashSet<PathBuf>,
    node_paths: HashMap<TreeNodeId, PathBuf>,
    path_nodes: HashMap<PathBuf, TreeNodeId>,
    loaded_nodes: HashSet<TreeNodeId>,
    header_label: Child<Label>,
    tree: Child<TreeView>,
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
    TreeSelect(Option<TreeNodeId>),
    TreeExpand(TreeNodeId),
    TreeCollapse(TreeNodeId),
    CreateFolder,
    Accept,
    Cancel,
}

fn has_subfolders(directory: &Path) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with('.') && name_str != catalog::CATALOG_DIR {
            return true;
        }
    }
    false
}

impl AlbumMovePickerDialog {
    fn insert_branch(
        &mut self,
        parent: Option<TreeNodeId>,
        index: usize,
        path: PathBuf,
    ) -> Result<TreeNodeId> {
        let label = path_display_name(&path);
        let is_expanded = self.expanded_paths.contains(&path);
        let subfolders = if is_expanded {
            read_subfolders(&path).unwrap_or_default()
        } else {
            Vec::new()
        };
        let expandable = if is_expanded {
            !subfolders.is_empty()
        } else {
            has_subfolders(&path)
        };
        let node_id = self.tree.insert_node(parent, index, label, expandable)?;
        self.node_paths.insert(node_id, path.clone());
        self.path_nodes.insert(path.clone(), node_id);
        if is_expanded {
            self.loaded_nodes.insert(node_id);
            for (child_idx, name) in subfolders.into_iter().enumerate() {
                let child_path = path.join(name);
                let _ = self.insert_branch(Some(node_id), child_idx, child_path)?;
            }
            if expandable {
                self.tree.expand(node_id)?;
            }
        }
        Ok(node_id)
    }

    fn populate_children(&mut self, node_id: TreeNodeId) -> Result<()> {
        if self.loaded_nodes.contains(&node_id) {
            return Ok(());
        }
        let Some(path) = self.node_paths.get(&node_id).cloned() else {
            return Ok(());
        };
        self.loaded_nodes.insert(node_id);
        let subfolders = read_subfolders(&path).unwrap_or_default();
        for (child_idx, name) in subfolders.into_iter().enumerate() {
            let child_path = path.join(name);
            let _ = self.insert_branch(Some(node_id), child_idx, child_path)?;
        }
        Ok(())
    }

    fn rebuild_tree(&mut self) -> Result<()> {
        self.tree.clear()?;
        self.node_paths.clear();
        self.path_nodes.clear();
        self.loaded_nodes.clear();
        let root = self.root.clone();
        let _ = self.insert_branch(None, 0, root)?;
        if let Some(&tid) = self.path_nodes.get(&self.selected_dir) {
            self.tree.select(Some(tid))?;
            self.tree.scroll_to(tid)?;
        }
        self.update_selection_state()?;
        Ok(())
    }

    fn update_selection_state(&mut self) -> Result<()> {
        let rel = self
            .selected_dir
            .strip_prefix(&self.root)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| album_move::LIBRARY_ROOT_LABEL.to_owned());
        self.header_label.set_text(format!("Destination: {rel}"))?;

        let inside_album = self.selected_dir.starts_with(&self.album);
        self.create_folder_btn.set_enabled(!inside_album)?;

        let album_name = path_display_name(&self.album);
        match album_move::check(&self.root, &self.album, &self.selected_dir) {
            Ok(()) => {
                self.move_btn.set_enabled(true)?;
                self.hint_label.set_text("")?;
            }
            Err(problem) => {
                self.move_btn.set_enabled(false)?;
                let msg =
                    format_move_problem(&self.root, &album_name, &self.selected_dir, &problem);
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
                size: Size::new(500.0, 440.0),
            },
            header_label: Label = (&dialog) => {
                text: "",
            },
            tree: TreeView = (&dialog),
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

        let mut expanded_paths = HashSet::new();
        expanded_paths.insert(init.root.clone());

        let selected_dir = init
            .initial_target
            .filter(|target| target.starts_with(&init.root) && target.is_dir())
            .unwrap_or_else(|| init.root.clone());
        if let Some(parent) = selected_dir.parent()
            && let Ok(rel) = parent.strip_prefix(&init.root)
        {
            let mut cur = init.root.clone();
            for comp in rel.components() {
                cur.push(comp);
                expanded_paths.insert(cur.clone());
            }
        }

        let mut picker = Self {
            root: init.root,
            album: init.album,
            selected_dir,
            expanded_paths,
            node_paths: HashMap::new(),
            path_nodes: HashMap::new(),
            loaded_nodes: HashSet::new(),
            header_label,
            tree,
            new_folder_edit,
            create_folder_btn,
            hint_label,
            move_btn,
            cancel_btn,
            dialog,
        };
        picker.rebuild_tree()?;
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
            self.tree => {
                TreeViewEvent::Select(id) => AlbumMovePickerMessage::TreeSelect(id),
                TreeViewEvent::Expand(id) => AlbumMovePickerMessage::TreeExpand(id),
                TreeViewEvent::Collapse(id) => AlbumMovePickerMessage::TreeCollapse(id),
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
            self.tree,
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
            AlbumMovePickerMessage::TreeSelect(maybe_id) => {
                if let Some(id) = maybe_id
                    && let Some(path) = self.node_paths.get(&id).cloned()
                {
                    self.selected_dir = path;
                    self.update_selection_state()?;
                }
                Ok(true)
            }
            AlbumMovePickerMessage::TreeExpand(id) => {
                if let Some(path) = self.node_paths.get(&id).cloned() {
                    self.expanded_paths.insert(path);
                }
                self.populate_children(id)?;
                Ok(true)
            }
            AlbumMovePickerMessage::TreeCollapse(id) => {
                if let Some(path) = self.node_paths.get(&id).cloned() {
                    self.expanded_paths.remove(&path);
                }
                Ok(true)
            }
            AlbumMovePickerMessage::CreateFolder => {
                if self.selected_dir.starts_with(&self.album) {
                    return Ok(true);
                }
                let candidate = self.new_folder_edit.text()?.trim().to_owned();
                match album_move::create_folder(&self.root, &self.selected_dir, &candidate) {
                    Ok(created) => {
                        self.new_folder_edit.set_text("")?;
                        self.expanded_paths.insert(self.selected_dir.clone());
                        self.selected_dir = created;
                        self.rebuild_tree()?;
                    }
                    Err(problem) => {
                        let msg = format_new_folder_problem(
                            &self.root,
                            &candidate,
                            &self.selected_dir,
                            &problem,
                        );
                        self.hint_label.set_text(msg)?;
                    }
                }
                Ok(true)
            }
            AlbumMovePickerMessage::Accept => {
                if album_move::check(&self.root, &self.album, &self.selected_dir).is_ok() {
                    self.dialog.hide()?;
                    sender.output(AlbumMovePickerResult::Selected(self.selected_dir.clone()));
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
            self.header_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 8.0) },
            self.tree => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 8.0) },
            new_row => { column: 0, row: 2, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
            self.hint_label => { column: 0, row: 3, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 2.0, 14.0, 4.0) },
            buttons => { column: 0, row: 4, margin: ui::margin_ltrb(14.0, 6.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}
