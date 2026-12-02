//! Native modal `Dialog`s for Import: catalog-bounded Destination Picker and
//! Post-Import Report (`winio` M5).

use std::path::PathBuf;

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    controller::{format_bytes, path_display_name, read_subfolders, sanitize_import_folder_name},
    import::ImportReport,
    ui,
};

// ---------------------------------------------------------------------------
// Catalog-Bounded Destination Folder Picker Dialog
// ---------------------------------------------------------------------------

pub struct ImportDestInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub library_root: PathBuf,
    pub current: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImportDestResult {
    Selected(PathBuf),
    Cancelled,
}

pub struct ImportDestinationDialog {
    library_root: PathBuf,
    current_dir: PathBuf,
    entries: Vec<PathBuf>,

    path_label: Child<Label>,
    up_btn: Child<Button>,
    folder_list: Child<ListBox>,
    new_folder_edit: Child<Edit>,
    create_btn: Child<Button>,
    error_label: Child<Label>,
    choose_btn: Child<Button>,
    cancel_btn: Child<Button>,
    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum ImportDestMsg {
    Redraw,
    Up,
    EnterSelected,
    CreateFolder,
    Accept,
    Cancel,
}

impl ImportDestinationDialog {
    fn refresh(&mut self) -> Result<()> {
        let rel = self
            .current_dir
            .strip_prefix(&self.library_root)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| format!("Library / {}", p.to_string_lossy()))
            .unwrap_or_else(|| "Library root".to_owned());
        self.path_label.set_text(rel)?;
        self.up_btn
            .set_enabled(self.current_dir != self.library_root)?;

        self.entries = read_subfolders(&self.current_dir)
            .unwrap_or_default()
            .into_iter()
            .map(|name| self.current_dir.join(name))
            .collect();
        self.folder_list.clear()?;
        for dir in &self.entries {
            self.folder_list.push(path_display_name(dir))?;
        }
        Ok(())
    }

    fn selected_subfolder(&self) -> Option<PathBuf> {
        for (idx, path) in self.entries.iter().enumerate() {
            if self.folder_list.is_selected(idx).unwrap_or(false) {
                return Some(path.clone());
            }
        }
        None
    }
}

impl Component for ImportDestinationDialog {
    type Error = anyhow::Error;
    type Event = ImportDestResult;
    type Init<'a> = ImportDestInit<'a>;
    type Message = ImportDestMsg;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let start_dir = if init.current.starts_with(&init.library_root) && init.current.is_dir() {
            init.current
        } else {
            init.library_root.clone()
        };
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(true);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "Choose Import Destination",
                size: Size::new(460.0, 360.0),
            },
            path_label: Label = (&dialog) => {
                text: "Library root",
            },
            up_btn: Button = (&dialog) => {
                text: "↑ Up",
                enabled: false,
            },
            folder_list: ListBox = (&dialog),
            new_folder_edit: Edit = (&dialog) => {
                text: "",
                hint: "New folder name…",
            },
            create_btn: Button = (&dialog) => {
                text: "+ New Folder",
            },
            error_label: Label = (&dialog) => {
                text: "",
            },
            choose_btn: Button = (&dialog) => {
                text: "Choose Here",
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
            },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;
        dialog.set_default_button(Some(&choose_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;

        let mut this = Self {
            library_root: init.library_root,
            current_dir: start_dir,
            entries: Vec::new(),
            path_label,
            up_btn,
            folder_list,
            new_folder_edit,
            create_btn,
            error_label,
            choose_btn,
            cancel_btn,
            dialog,
        };
        this.refresh()?;
        Ok(this)
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => ImportDestMsg::Redraw,
                DialogEvent::Accept => ImportDestMsg::Accept,
                DialogEvent::Cancel | DialogEvent::Close => ImportDestMsg::Cancel,
            },
            self.path_label => {},
            self.up_btn => { ButtonEvent::Click => ImportDestMsg::Up },
            self.folder_list => { ListBoxEvent::Select => ImportDestMsg::EnterSelected },
            self.new_folder_edit => {},
            self.create_btn => { ButtonEvent::Click => ImportDestMsg::CreateFolder },
            self.error_label => {},
            self.choose_btn => { ButtonEvent::Click => ImportDestMsg::Accept },
            self.cancel_btn => { ButtonEvent::Click => ImportDestMsg::Cancel },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.path_label,
            self.up_btn,
            self.folder_list,
            self.new_folder_edit,
            self.create_btn,
            self.error_label,
            self.choose_btn,
            self.cancel_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            ImportDestMsg::Redraw => Ok(true),
            ImportDestMsg::Up => {
                if self.current_dir != self.library_root
                    && let Some(parent) = self.current_dir.parent()
                    && parent.starts_with(&self.library_root)
                {
                    self.current_dir = parent.to_path_buf();
                    self.error_label.set_text("")?;
                    self.refresh()?;
                }
                Ok(true)
            }
            ImportDestMsg::EnterSelected => {
                if let Some(sub) = self.selected_subfolder() {
                    self.current_dir = sub;
                    self.error_label.set_text("")?;
                    self.refresh()?;
                }
                Ok(true)
            }
            ImportDestMsg::CreateFolder => {
                let raw = self.new_folder_edit.text()?;
                let name = sanitize_import_folder_name(raw.trim());
                if name.is_empty() || name.starts_with('.') {
                    self.error_label.set_text("Enter a valid folder name.")?;
                    return Ok(true);
                }
                let target = self.current_dir.join(&name);
                if let Err(err) = std::fs::create_dir_all(&target) {
                    self.error_label
                        .set_text(format!("Cannot create folder: {err}"))?;
                    return Ok(true);
                }
                self.new_folder_edit.set_text("")?;
                self.current_dir = target;
                self.error_label.set_text("")?;
                self.refresh()?;
                Ok(true)
            }
            ImportDestMsg::Accept => {
                self.dialog.hide()?;
                sender.output(ImportDestResult::Selected(self.current_dir.clone()));
                Ok(false)
            }
            ImportDestMsg::Cancel => {
                self.dialog.hide()?;
                sender.output(ImportDestResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut top = layout! {
            Grid::from_str("1*,auto", "auto").unwrap(),
            self.path_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
            self.up_btn => { column: 1, row: 0, width: 72.0, valign: VAlign::Center, margin: ui::margin_ltrb(8.0, 0.0, 0.0, 0.0) },
        };
        let mut new_row = layout! {
            Grid::from_str("1*,auto", "auto").unwrap(),
            self.new_folder_edit => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
            self.create_btn => { column: 1, row: 0, width: 112.0, valign: VAlign::Center, margin: ui::margin_ltrb(8.0, 0.0, 0.0, 0.0) },
        };
        let mut btns = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.choose_btn => { column: 2, row: 0, width: 112.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "auto,1*,auto,auto,auto").unwrap(),
            top => { column: 0, row: 0, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 6.0) },
            self.folder_list => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 6.0) },
            new_row => { column: 0, row: 2, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 4.0) },
            self.error_label => { column: 0, row: 3, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 2.0, 14.0, 4.0) },
            btns => { column: 0, row: 4, margin: ui::margin_ltrb(14.0, 6.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Post-Import Report Dialog
// ---------------------------------------------------------------------------

pub struct ImportReportInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub report: ImportReport,
    pub cancelled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportReportEvent {
    Closed,
}

pub struct ImportReportDialog {
    summary_label: Child<Label>,
    failures_list: Child<ListBox>,
    close_btn: Child<Button>,
    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum ImportReportMsg {
    Redraw,
    Close,
}

impl Component for ImportReportDialog {
    type Error = anyhow::Error;
    type Event = ImportReportEvent;
    type Init<'a> = ImportReportInit<'a>;
    type Message = ImportReportMsg;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let title = if init.cancelled {
            "Import Cancelled"
        } else {
            "Import Complete"
        };
        let summary = format!(
            "Copied {} file(s) ({}) · {} renamed · {} failed.",
            init.report.copied_files,
            format_bytes(init.report.copied_bytes),
            init.report.renamed_files,
            init.report.failed.len(),
        );
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: title,
                size: Size::new(460.0, if init.report.failed.is_empty() { 150.0 } else { 260.0 }),
            },
            summary_label: Label = (&dialog) => {
                text: summary,
                word_wrap: true,
            },
            failures_list: ListBox = (&dialog) => {
                visible: !init.report.failed.is_empty(),
            },
            close_btn: Button = (&dialog) => {
                text: "Close",
            },
        }
        for failure in &init.report.failed {
            failures_list.push(format!("{}: {}", failure.name, failure.message))?;
        }
        dialog.set_default_button(Some(&close_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;
        Ok(Self {
            summary_label,
            failures_list,
            close_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => ImportReportMsg::Redraw,
                DialogEvent::Accept | DialogEvent::Cancel | DialogEvent::Close => {
                    ImportReportMsg::Close
                }
            },
            self.summary_label => {},
            self.failures_list => {},
            self.close_btn => { ButtonEvent::Click => ImportReportMsg::Close },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.summary_label,
            self.failures_list,
            self.close_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            ImportReportMsg::Redraw => Ok(true),
            ImportReportMsg::Close => {
                self.dialog.hide()?;
                sender.output(ImportReportEvent::Closed);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut btns = layout! {
            Grid::from_str("1*,auto", "auto").unwrap(),
            self.close_btn => { column: 1, row: 0, width: 92.0, valign: VAlign::Center },
        };
        if self.failures_list.is_visible()? {
            let mut root = layout! {
                Grid::from_str("1*", "auto,1*,auto").unwrap(),
                self.summary_label => { column: 0, row: 0, halign: HAlign::Stretch, margin: ui::margin_ltrb(16.0, 16.0, 16.0, 8.0) },
                self.failures_list => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(16.0, 0.0, 16.0, 8.0) },
                btns => { column: 0, row: 2, margin: ui::margin_ltrb(16.0, 4.0, 16.0, 14.0) },
            };
            root.set_size(csize)?;
        } else {
            let mut root = layout! {
                Grid::from_str("1*", "1*,auto").unwrap(),
                self.summary_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(16.0, 16.0, 16.0, 8.0) },
                btns => { column: 0, row: 1, margin: ui::margin_ltrb(16.0, 4.0, 16.0, 14.0) },
            };
            root.set_size(csize)?;
        }
        Ok(())
    }
}
