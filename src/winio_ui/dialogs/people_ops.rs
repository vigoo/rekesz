//! Native modal `Dialog`s for People operations: Rename, Create, Merge (with
//! live `preview_people_merge`), Move/Assign Faces, and Delete Person (`winio` M5).

use std::path::PathBuf;

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    catalog::people::{self, PersonSummary},
    ui,
};

// ---------------------------------------------------------------------------
// Rename / Create Person Dialog
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum PeopleNameMode {
    Rename { current_name: String },
    Create { face_count: usize },
}

pub struct PeopleNameInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub mode: PeopleNameMode,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeopleNameResult {
    Submitted(String),
    Cancelled,
}

pub struct PeopleNameDialog {
    prompt_label: Child<Label>,
    name_edit: Child<Edit>,
    error_label: Child<Label>,
    confirm_btn: Child<Button>,
    cancel_btn: Child<Button>,
    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum PeopleNameMsg {
    Redraw,
    Changed,
    Accept,
    Cancel,
}

impl Component for PeopleNameDialog {
    type Error = anyhow::Error;
    type Event = PeopleNameResult;
    type Init<'a> = PeopleNameInit<'a>;
    type Message = PeopleNameMsg;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let (title, prompt, initial, confirm) = match &init.mode {
            PeopleNameMode::Rename { current_name, .. } => (
                "Rename Person",
                format!("Rename “{current_name}” to:"),
                current_name.clone(),
                "Rename",
            ),
            PeopleNameMode::Create { face_count } => (
                "New Person",
                format!("Create a new person from {face_count} selected face(s):"),
                String::new(),
                "Create",
            ),
        };
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: title,
                size: Size::new(400.0, 165.0),
            },
            prompt_label: Label = (&dialog) => {
                text: prompt,
                word_wrap: true,
            },
            name_edit: Edit = (&dialog) => {
                text: initial,
            },
            error_label: Label = (&dialog) => {
                text: "",
            },
            confirm_btn: Button = (&dialog) => {
                text: confirm,
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
            },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;
        dialog.set_default_button(Some(&confirm_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;
        Ok(Self {
            prompt_label,
            name_edit,
            error_label,
            confirm_btn,
            cancel_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => PeopleNameMsg::Redraw,
                DialogEvent::Accept => PeopleNameMsg::Accept,
                DialogEvent::Cancel | DialogEvent::Close => PeopleNameMsg::Cancel,
            },
            self.prompt_label => {},
            self.name_edit => { EditEvent::Change => PeopleNameMsg::Changed },
            self.error_label => {},
            self.confirm_btn => { ButtonEvent::Click => PeopleNameMsg::Accept },
            self.cancel_btn => { ButtonEvent::Click => PeopleNameMsg::Cancel },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.prompt_label,
            self.name_edit,
            self.error_label,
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
            PeopleNameMsg::Redraw => Ok(true),
            PeopleNameMsg::Changed => {
                self.error_label.set_text("")?;
                Ok(true)
            }
            PeopleNameMsg::Accept => {
                let name = self.name_edit.text()?.trim().to_owned();
                if name.is_empty() {
                    self.error_label.set_text("Enter a person name.")?;
                    return Ok(true);
                }
                self.dialog.hide()?;
                sender.output(PeopleNameResult::Submitted(name));
                Ok(false)
            }
            PeopleNameMsg::Cancel => {
                self.dialog.hide()?;
                sender.output(PeopleNameResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut btns = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.confirm_btn => { column: 2, row: 0, width: 88.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "auto,auto,1*,auto").unwrap(),
            self.prompt_label => { column: 0, row: 0, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 6.0) },
            self.name_edit => { column: 0, row: 1, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
            self.error_label => { column: 0, row: 2, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 4.0) },
            btns => { column: 0, row: 3, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Target Person Picker Dialog (Merge / Move / Assign)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum PeopleTargetMode {
    Merge {
        source_person_id: i64,
        source_name: String,
    },
    MoveOrAssign {
        face_count: usize,
        exclude_person_id: Option<i64>,
    },
}

pub struct PeopleTargetInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub library_root: PathBuf,
    pub mode: PeopleTargetMode,
    pub people: Vec<PersonSummary>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeopleTargetResult {
    Selected(i64),
    Cancelled,
}

pub struct PeopleTargetDialog {
    library_root: PathBuf,
    mode: PeopleTargetMode,
    all_people: Vec<PersonSummary>,
    filtered_ids: Vec<i64>,

    prompt_label: Child<Label>,
    search_edit: Child<Edit>,
    list: Child<ListBox>,
    preview_label: Child<Label>,
    confirm_btn: Child<Button>,
    cancel_btn: Child<Button>,
    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum PeopleTargetMsg {
    Redraw,
    SearchChanged,
    SelectionChanged,
    Accept,
    Cancel,
}

impl PeopleTargetDialog {
    fn refresh_list(&mut self, query: &str) -> Result<()> {
        let exclude = match &self.mode {
            PeopleTargetMode::Merge {
                source_person_id, ..
            } => Some(*source_person_id),
            PeopleTargetMode::MoveOrAssign {
                exclude_person_id, ..
            } => *exclude_person_id,
        };
        let q = query.trim().to_lowercase();
        self.list.clear()?;
        self.filtered_ids.clear();
        for person in &self.all_people {
            if Some(person.id) == exclude {
                continue;
            }
            if !q.is_empty() && !person.name.to_lowercase().contains(&q) {
                continue;
            }
            self.filtered_ids.push(person.id);
            self.list.push(format!(
                "{} ({} confirmed)",
                person.name, person.confirmed_faces
            ))?;
        }
        if !self.filtered_ids.is_empty() {
            let _ = self.list.set_selected(0, true);
        }
        self.confirm_btn
            .set_enabled(!self.filtered_ids.is_empty())?;
        self.update_merge_preview()?;
        Ok(())
    }

    fn selected_target_id(&self) -> Option<i64> {
        for (idx, &id) in self.filtered_ids.iter().enumerate() {
            if self.list.is_selected(idx).unwrap_or(false) {
                return Some(id);
            }
        }
        self.filtered_ids.first().copied()
    }

    fn update_merge_preview(&mut self) -> Result<()> {
        if let PeopleTargetMode::Merge {
            source_person_id,
            source_name,
        } = &self.mode
        {
            if let Some(target_id) = self.selected_target_id() {
                match people::preview_people_merge(&self.library_root, *source_person_id, target_id)
                {
                    Ok(preview) => {
                        self.preview_label.set_text(format!(
                            "Merging “{source_name}” ({} faces) → {} target faces ({} deduped).",
                            preview.source_confirmed_faces,
                            preview.target_confirmed_faces,
                            preview.confirmation_deduplications,
                        ))?;
                    }
                    Err(err) => {
                        self.preview_label
                            .set_text(format!("Preview unavailable: {err}"))?;
                    }
                }
            } else {
                self.preview_label.set_text("No target person available.")?;
            }
        }
        Ok(())
    }
}

impl Component for PeopleTargetDialog {
    type Error = anyhow::Error;
    type Event = PeopleTargetResult;
    type Init<'a> = PeopleTargetInit<'a>;
    type Message = PeopleTargetMsg;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let (title, prompt, confirm) = match &init.mode {
            PeopleTargetMode::Merge { source_name, .. } => (
                "Merge Person",
                format!("Select target person to merge “{source_name}” into:"),
                "Merge",
            ),
            PeopleTargetMode::MoveOrAssign { face_count, .. } => (
                "Assign Faces to Person",
                format!("Choose a person for {face_count} selected face(s):"),
                "Assign",
            ),
        };
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(true);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: title,
                size: Size::new(440.0, 340.0),
            },
            prompt_label: Label = (&dialog) => {
                text: prompt,
                word_wrap: true,
            },
            search_edit: Edit = (&dialog) => {
                text: "",
                hint: "Filter people…",
            },
            list: ListBox = (&dialog),
            preview_label: Label = (&dialog) => {
                text: "",
                word_wrap: true,
            },
            confirm_btn: Button = (&dialog) => {
                text: confirm,
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
            },
        }
        dialog.set_default_button(Some(&confirm_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;

        let mut this = Self {
            library_root: init.library_root,
            mode: init.mode,
            all_people: init.people,
            filtered_ids: Vec::new(),
            prompt_label,
            search_edit,
            list,
            preview_label,
            confirm_btn,
            cancel_btn,
            dialog,
        };
        this.refresh_list("")?;
        Ok(this)
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => PeopleTargetMsg::Redraw,
                DialogEvent::Accept => PeopleTargetMsg::Accept,
                DialogEvent::Cancel | DialogEvent::Close => PeopleTargetMsg::Cancel,
            },
            self.prompt_label => {},
            self.search_edit => { EditEvent::Change => PeopleTargetMsg::SearchChanged },
            self.list => { ListBoxEvent::Select => PeopleTargetMsg::SelectionChanged },
            self.preview_label => {},
            self.confirm_btn => { ButtonEvent::Click => PeopleTargetMsg::Accept },
            self.cancel_btn => { ButtonEvent::Click => PeopleTargetMsg::Cancel },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.prompt_label,
            self.search_edit,
            self.list,
            self.preview_label,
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
            PeopleTargetMsg::Redraw => Ok(true),
            PeopleTargetMsg::SearchChanged => {
                let q = self.search_edit.text()?;
                self.refresh_list(&q)?;
                Ok(true)
            }
            PeopleTargetMsg::SelectionChanged => {
                self.update_merge_preview()?;
                Ok(true)
            }
            PeopleTargetMsg::Accept => {
                if let Some(id) = self.selected_target_id() {
                    self.dialog.hide()?;
                    sender.output(PeopleTargetResult::Selected(id));
                    return Ok(false);
                }
                Ok(false)
            }
            PeopleTargetMsg::Cancel => {
                self.dialog.hide()?;
                sender.output(PeopleTargetResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut btns = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.confirm_btn => { column: 2, row: 0, width: 96.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "auto,auto,1*,auto,auto").unwrap(),
            self.prompt_label => { column: 0, row: 0, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 6.0) },
            self.search_edit => { column: 0, row: 1, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
            self.list => { column: 0, row: 2, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
            self.preview_label => { column: 0, row: 3, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 2.0, 14.0, 4.0) },
            btns => { column: 0, row: 4, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}
