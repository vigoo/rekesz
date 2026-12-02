//! Native modal dialogs for persistent album selection Create / Rename / Delete
//! (`winio` M5).

use anyhow::Result;
use winio::prelude::*;

use rekesz::{catalog::selections::AlbumSelection, controller::validated_selection_name, ui};

#[derive(Clone, Debug)]
pub enum SelectionCrudMode {
    Create { suggested_name: String },
    Rename { current_name: String },
    Delete { name: String, member_count: usize },
}

pub struct SelectionCrudInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub mode: SelectionCrudMode,
    pub existing: Vec<AlbumSelection>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectionCrudResult {
    Created(String),
    Renamed { old_name: String, new_name: String },
    Deleted(String),
    Cancelled,
}

pub struct SelectionCrudDialog {
    mode: SelectionCrudMode,
    existing: Vec<AlbumSelection>,
    prompt_label: Child<Label>,
    name_edit: Child<Edit>,
    error_label: Child<Label>,
    confirm_btn: Child<Button>,
    cancel_btn: Child<Button>,
    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum SelectionCrudMessage {
    Redraw,
    TextChanged,
    Accept,
    Cancel,
}

impl Component for SelectionCrudDialog {
    type Error = anyhow::Error;
    type Event = SelectionCrudResult;
    type Init<'a> = SelectionCrudInit<'a>;
    type Message = SelectionCrudMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let (title, prompt, initial_text, show_edit, confirm_label) = match &init.mode {
            SelectionCrudMode::Create { suggested_name } => (
                "New Selection",
                "Selection name:".to_owned(),
                suggested_name.clone(),
                true,
                "Create",
            ),
            SelectionCrudMode::Rename { current_name } => (
                "Rename Selection",
                format!("Rename selection “{current_name}” to:"),
                current_name.clone(),
                true,
                "Rename",
            ),
            SelectionCrudMode::Delete { name, member_count } => (
                "Delete Selection",
                format!(
                    "Delete selection “{name}” ({member_count} photos)?\n\nNo photo files will be deleted from disk."
                ),
                String::new(),
                false,
                "Delete",
            ),
        };
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: title,
                size: Size::new(420.0, if show_edit { 170.0 } else { 155.0 }),
            },
            prompt_label: Label = (&dialog) => {
                text: prompt,
                word_wrap: true,
            },
            name_edit: Edit = (&dialog) => {
                text: initial_text,
                visible: show_edit,
            },
            error_label: Label = (&dialog) => {
                text: "",
                word_wrap: true,
            },
            confirm_btn: Button = (&dialog) => {
                text: confirm_label,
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
            mode: init.mode,
            existing: init.existing,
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
                DialogEvent::Resize => SelectionCrudMessage::Redraw,
                DialogEvent::Accept => SelectionCrudMessage::Accept,
                DialogEvent::Cancel | DialogEvent::Close => SelectionCrudMessage::Cancel,
            },
            self.prompt_label => {},
            self.name_edit => { EditEvent::Change => SelectionCrudMessage::TextChanged },
            self.error_label => {},
            self.confirm_btn => { ButtonEvent::Click => SelectionCrudMessage::Accept },
            self.cancel_btn => { ButtonEvent::Click => SelectionCrudMessage::Cancel },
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
            SelectionCrudMessage::Redraw => Ok(true),
            SelectionCrudMessage::TextChanged => {
                self.error_label.set_text("")?;
                Ok(true)
            }
            SelectionCrudMessage::Accept => match &self.mode {
                SelectionCrudMode::Create { .. } => {
                    let raw = self.name_edit.text()?;
                    match validated_selection_name(&self.existing, &raw, None) {
                        Ok(valid) => {
                            self.dialog.hide()?;
                            sender.output(SelectionCrudResult::Created(valid));
                            Ok(false)
                        }
                        Err(err) => {
                            self.error_label.set_text(err)?;
                            Ok(true)
                        }
                    }
                }
                SelectionCrudMode::Rename { current_name } => {
                    let raw = self.name_edit.text()?;
                    match validated_selection_name(&self.existing, &raw, Some(current_name)) {
                        Ok(valid) => {
                            self.dialog.hide()?;
                            sender.output(SelectionCrudResult::Renamed {
                                old_name: current_name.clone(),
                                new_name: valid,
                            });
                            Ok(false)
                        }
                        Err(err) => {
                            self.error_label.set_text(err)?;
                            Ok(true)
                        }
                    }
                }
                SelectionCrudMode::Delete { name, .. } => {
                    self.dialog.hide()?;
                    sender.output(SelectionCrudResult::Deleted(name.clone()));
                    Ok(false)
                }
            },
            SelectionCrudMessage::Cancel => {
                self.dialog.hide()?;
                sender.output(SelectionCrudResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut buttons = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.confirm_btn => { column: 2, row: 0, width: 88.0, valign: VAlign::Center },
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
