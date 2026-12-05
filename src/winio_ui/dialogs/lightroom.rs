//! Native modal Lightroom Catalog Import Dialog (`winio` M5).

use std::path::PathBuf;

use anyhow::Result;
use winio::prelude::*;

use rekesz::{catalog, ui};

use crate::winio_ui::async_bridge::{UiAsyncBridge, spawn_blocking_msg};

pub struct LightroomDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub library_root: PathBuf,
}

#[derive(Clone, Debug)]
pub enum LightroomDialogResult {
    Imported {
        images: u64,
        recipes: u64,
        faces: u64,
    },
    Closed,
}

pub struct LightroomImportDialog {
    library_root: PathBuf,
    selected_catalog: Option<PathBuf>,
    in_flight: bool,
    imported_summary: Option<(u64, u64, u64)>,
    async_bridge: UiAsyncBridge<LightroomMessage>,

    path_label: Child<Label>,
    browse_btn: Child<Button>,
    progress: Child<Progress>,
    status_label: Child<Label>,
    import_btn: Child<Button>,
    close_btn: Child<Button>,

    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum LightroomMessage {
    Redraw,
    Browse,
    StartImport,
    Finished(Box<Result<catalog::ImportReport, String>>),
    Close,
}

impl Component for LightroomImportDialog {
    type Error = anyhow::Error;
    type Event = LightroomDialogResult;
    type Init<'a> = LightroomDialogInit<'a>;
    type Message = LightroomMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "Import Lightroom Catalog",
                size: Size::new(500.0, 210.0),
            },
            path_label: Label = (&dialog) => {
                text: "Choose a Lightroom Classic (.lrcat) catalog file…",
            },
            browse_btn: Button = (&dialog) => {
                text: "Browse…",
            },
            progress: Progress = (&dialog) => {
                minimum: 0,
                maximum: 100,
                pos: 0,
                visible: false,
            },
            status_label: Label = (&dialog) => {
                text: "Recipes and confirmed face regions will be imported into Rekesz's catalog.",
                word_wrap: true,
            },
            import_btn: Button = (&dialog) => {
                text: "Import",
                enabled: false,
            },
            close_btn: Button = (&dialog) => {
                text: "Close",
            },
        }
        let _ = path_label.set_trimming(TextTrimming::EndEllipsis);
        dialog.set_default_button(Some(&import_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;

        Ok(Self {
            library_root: init.library_root,
            selected_catalog: None,
            in_flight: false,
            imported_summary: None,
            async_bridge: UiAsyncBridge::new(),
            path_label,
            browse_btn,
            progress,
            status_label,
            import_btn,
            close_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        let ui_fut = async {
            start! {
                sender,
                self.dialog => {
                    DialogEvent::Resize => LightroomMessage::Redraw,
                    DialogEvent::Accept => LightroomMessage::StartImport,
                    DialogEvent::Cancel | DialogEvent::Close => LightroomMessage::Close,
                },
                self.path_label => {},
                self.browse_btn => { ButtonEvent::Click => LightroomMessage::Browse },
                self.progress => {},
                self.status_label => {},
                self.import_btn => { ButtonEvent::Click => LightroomMessage::StartImport },
                self.close_btn => { ButtonEvent::Click => LightroomMessage::Close },
            }
        };
        let bridge_fut = self.async_bridge.drive(sender);
        futures::future::join(ui_fut, bridge_fut).await;
        unreachable!()
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.path_label,
            self.browse_btn,
            self.progress,
            self.status_label,
            self.import_btn,
            self.close_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            LightroomMessage::Redraw => Ok(true),
            LightroomMessage::Browse => {
                if self.in_flight {
                    return Ok(false);
                }
                if let Some(file) = FileBox::new()
                    .title("Choose Lightroom Catalog")
                    .add_filter(("Lightroom Catalog", "*.lrcat"))
                    .add_filter(("All files", "*.*"))
                    .open(&self.dialog)?
                    .await?
                {
                    let path = PathBuf::from(file);
                    self.path_label.set_text(path.to_string_lossy().as_ref())?;
                    self.selected_catalog = Some(path);
                    self.import_btn.set_enabled(true)?;
                }
                Ok(true)
            }
            LightroomMessage::StartImport => {
                let Some(catalog_path) = self.selected_catalog.clone() else {
                    return Ok(false);
                };
                if self.in_flight {
                    return Ok(false);
                }
                self.in_flight = true;
                self.import_btn.set_enabled(false)?;
                self.browse_btn.set_enabled(false)?;
                self.progress.set_visible(true)?;
                self.progress.set_indeterminate(true)?;
                self.status_label.set_text("Importing Lightroom catalog…")?;

                let root = self.library_root.clone();
                let tx = self.async_bridge.sender();
                spawn_blocking_msg(tx, move || {
                    let res = catalog::import_lightroom(&root, &catalog_path)
                        .map_err(|err| format!("{err:#}"));
                    LightroomMessage::Finished(Box::new(res))
                });
                Ok(true)
            }
            LightroomMessage::Finished(result) => {
                self.in_flight = false;
                self.progress.set_indeterminate(false)?;
                self.progress.set_visible(false)?;
                self.browse_btn.set_enabled(true)?;
                match *result {
                    Ok(report) => {
                        let images = report.matched_files;
                        let recipes = report.imported_recipes;
                        let faces = report.imported_faces;
                        self.imported_summary = Some((images, recipes, faces));
                        self.status_label.set_text(format!(
                            "Imported {recipes} develop recipes and {faces} faces across {images} matched images."
                        ))?;
                        self.import_btn.set_enabled(false)?;
                    }
                    Err(err) => {
                        self.status_label
                            .set_text(format!("Import failed: {err}"))?;
                        self.import_btn.set_enabled(true)?;
                    }
                }
                Ok(true)
            }
            LightroomMessage::Close => {
                if self.in_flight {
                    return Ok(false);
                }
                self.dialog.hide()?;
                if let Some((images, recipes, faces)) = self.imported_summary {
                    sender.output(LightroomDialogResult::Imported {
                        images,
                        recipes,
                        faces,
                    });
                } else {
                    sender.output(LightroomDialogResult::Closed);
                }
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut file_row = layout! {
            Grid::from_str("1*,auto", "auto").unwrap(),
            self.path_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.browse_btn => { column: 1, row: 0, width: 92.0, valign: VAlign::Center },
        };
        let mut buttons = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.close_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.import_btn => { column: 2, row: 0, width: 88.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "auto,auto,1*,auto").unwrap(),
            file_row => { column: 0, row: 0, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 8.0) },
            self.progress => { column: 0, row: 1, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 8.0) },
            self.status_label => { column: 0, row: 2, halign: HAlign::Stretch, valign: VAlign::Top, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
            buttons => { column: 0, row: 3, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}
