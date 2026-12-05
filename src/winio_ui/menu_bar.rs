//! Native OS application menu bar with platform-standard shortcuts and macOS
//! App/Edit menus (`winio` M4).

use anyhow::Result;
use winio::prelude::*;

pub struct RekeszMenuBar {
    import_photos_item: Child<MenuItem>,
    export_photos_item: Child<MenuItem>,
    import_lightroom_item: Child<MenuItem>,
    #[allow(dead_code)]
    file_sep_1: Child<SeparatorMenuItem>,
    cache_stats_item: Child<MenuItem>,
    settings_item: Child<MenuItem>,
    #[allow(dead_code)]
    file_sep_2: Option<Child<SeparatorMenuItem>>,
    quit_item: Child<MenuItem>,

    #[cfg(target_os = "macos")]
    edit_undo: Child<MenuItem>,
    #[cfg(target_os = "macos")]
    edit_redo: Child<MenuItem>,
    #[cfg(target_os = "macos")]
    #[allow(dead_code)]
    edit_sep: Child<SeparatorMenuItem>,
    #[cfg(target_os = "macos")]
    edit_cut: Child<MenuItem>,
    #[cfg(target_os = "macos")]
    edit_copy: Child<MenuItem>,
    #[cfg(target_os = "macos")]
    edit_paste: Child<MenuItem>,
    #[cfg(target_os = "macos")]
    edit_select_all: Child<MenuItem>,
    #[cfg(target_os = "macos")]
    edit_menu: Child<MenuBarItem>,

    job_queue_item: Child<CheckMenuItem>,
    develop_inspector_item: Child<CheckMenuItem>,
    developed_item: Child<CheckMenuItem>,

    file_menu: Child<MenuBarItem>,
    view_menu: Child<MenuBarItem>,
    // Keep parent `MenuBar` last for Qt destructor ordering.
    menu_bar: Child<MenuBar>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RekeszMenuEvent {
    ImportPhotos,
    ExportPhotos,
    ImportLightroom,
    OpenCacheStatistics,
    OpenSettings,
    Quit,
    ToggleJobQueue,
    ToggleDevelopInspector,
    ToggleDeveloped,
}

#[derive(Clone, Copy, Debug)]
pub enum RekeszMenuMessage {
    ImportPhotos,
    ExportPhotos,
    ImportLightroom,
    OpenCacheStatistics,
    OpenSettings,
    Quit,
    ToggleJobQueue,
    ToggleDevelopInspector,
    ToggleDeveloped,
    SetJobQueueChecked(bool),
    SetDevelopInspectorChecked(bool),
    SetDevelopedChecked(bool),
    #[allow(dead_code)]
    SetExportEnabled(bool),
}

impl Component for RekeszMenuBar {
    type Error = anyhow::Error;
    type Event = RekeszMenuEvent;
    type Init<'a> = BorrowedWindow<'a>;
    type Message = RekeszMenuMessage;

    async fn init(window: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        init! {
            menu_bar: MenuBar = (window),
            file_menu: MenuBarItem = (&*menu_bar) => {
                text: "File",
            },
            import_photos_item: MenuItem = (&file_menu) => {
                text: "Import Photos…",
                shortcut: Some(Shortcut::primary(KeyCode::Char('O'))),
            },
            export_photos_item: MenuItem = (&file_menu) => {
                text: "Export…",
                shortcut: Some(Shortcut::primary_shift(KeyCode::Char('E'))),
            },
            import_lightroom_item: MenuItem = (&file_menu) => {
                text: "Import Lightroom Catalog…",
                shortcut: Some(Shortcut::primary(KeyCode::Char('L'))),
            },
            file_sep_1: SeparatorMenuItem = (&file_menu),
            cache_stats_item: MenuItem = (&file_menu) => {
                text: "Cache Statistics…",
            },
        }

        let app_container = menu_bar.app_menu();
        let (settings_container, file_sep_2) = if let Some(app_menu) = app_container {
            (app_menu, None)
        } else {
            let sep = Child::<SeparatorMenuItem>::init(file_menu.as_menu_container()).await?;
            (file_menu.as_menu_container(), Some(sep))
        };

        let mut settings_item = Child::<MenuItem>::init(settings_container).await?;
        settings_item.set_standard_role(StandardMenuItem::Preferences)?;
        settings_item.set_text("Settings…")?;
        settings_item.set_shortcut(Some(Shortcut::primary(KeyCode::Char(','))))?;

        let mut quit_item = Child::<MenuItem>::init(settings_container).await?;
        quit_item.set_standard_role(StandardMenuItem::Quit)?;
        quit_item.set_text("Quit Rekesz")?;
        quit_item.set_shortcut(Some(Shortcut::primary(KeyCode::Char('Q'))))?;

        #[cfg(target_os = "macos")]
        let (
            edit_menu,
            edit_undo,
            edit_redo,
            edit_sep,
            edit_cut,
            edit_copy,
            edit_paste,
            edit_select_all,
        ) = {
            init! {
                edit_menu: MenuBarItem = (&*menu_bar) => {
                    text: "Edit",
                },
            }
            let mut edit_undo = Child::<MenuItem>::init(edit_menu.as_menu_container()).await?;
            edit_undo.set_standard_role(StandardMenuItem::Undo)?;
            let mut edit_redo = Child::<MenuItem>::init(edit_menu.as_menu_container()).await?;
            edit_redo.set_standard_role(StandardMenuItem::Redo)?;
            let edit_sep = Child::<SeparatorMenuItem>::init(edit_menu.as_menu_container()).await?;
            let mut edit_cut = Child::<MenuItem>::init(edit_menu.as_menu_container()).await?;
            edit_cut.set_standard_role(StandardMenuItem::Cut)?;
            let mut edit_copy = Child::<MenuItem>::init(edit_menu.as_menu_container()).await?;
            edit_copy.set_standard_role(StandardMenuItem::Copy)?;
            let mut edit_paste = Child::<MenuItem>::init(edit_menu.as_menu_container()).await?;
            edit_paste.set_standard_role(StandardMenuItem::Paste)?;
            let mut edit_select_all =
                Child::<MenuItem>::init(edit_menu.as_menu_container()).await?;
            edit_select_all.set_standard_role(StandardMenuItem::SelectAll)?;
            (
                edit_menu,
                edit_undo,
                edit_redo,
                edit_sep,
                edit_cut,
                edit_copy,
                edit_paste,
                edit_select_all,
            )
        };

        init! {
            view_menu: MenuBarItem = (&*menu_bar) => {
                text: "View",
            },
            job_queue_item: CheckMenuItem = (&view_menu) => {
                text: "Job Queue",
                shortcut: Some(Shortcut::primary(KeyCode::Char('J'))),
                checked: false,
            },
            develop_inspector_item: CheckMenuItem = (&view_menu) => {
                text: "Develop Edits",
                shortcut: Some(Shortcut::primary(KeyCode::Char('E'))),
                checked: false,
            },
            developed_item: CheckMenuItem = (&view_menu) => {
                text: "Developed / Baseline",
                shortcut: Some(Shortcut::primary(KeyCode::Char('B'))),
                checked: true,
            },
        }

        Ok(Self {
            import_photos_item,
            export_photos_item,
            import_lightroom_item,
            file_sep_1,
            cache_stats_item,
            settings_item,
            file_sep_2,
            quit_item,
            #[cfg(target_os = "macos")]
            edit_undo,
            #[cfg(target_os = "macos")]
            edit_redo,
            #[cfg(target_os = "macos")]
            edit_sep,
            #[cfg(target_os = "macos")]
            edit_cut,
            #[cfg(target_os = "macos")]
            edit_copy,
            #[cfg(target_os = "macos")]
            edit_paste,
            #[cfg(target_os = "macos")]
            edit_select_all,
            #[cfg(target_os = "macos")]
            edit_menu,
            job_queue_item,
            develop_inspector_item,
            developed_item,
            file_menu,
            view_menu,
            menu_bar,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        #[cfg(target_os = "macos")]
        let edit_fut = async {
            start! {
                sender,
                self.edit_menu => {},
                self.edit_undo => {},
                self.edit_redo => {},
                self.edit_cut => {},
                self.edit_copy => {},
                self.edit_paste => {},
                self.edit_select_all => {},
            }
        };
        #[cfg(not(target_os = "macos"))]
        let edit_fut = std::future::pending::<()>();

        let main_fut = async {
            start! {
                sender,
                self.menu_bar => {},
                self.file_menu => {},
                self.view_menu => {},
                self.import_photos_item => {
                    MenuItemEvent::Click => RekeszMenuMessage::ImportPhotos,
                },
                self.export_photos_item => {
                    MenuItemEvent::Click => RekeszMenuMessage::ExportPhotos,
                },
                self.import_lightroom_item => {
                    MenuItemEvent::Click => RekeszMenuMessage::ImportLightroom,
                },
                self.cache_stats_item => {
                    MenuItemEvent::Click => RekeszMenuMessage::OpenCacheStatistics,
                },
                self.settings_item => {
                    MenuItemEvent::Click => RekeszMenuMessage::OpenSettings,
                },
                self.quit_item => {
                    MenuItemEvent::Click => RekeszMenuMessage::Quit,
                },
                self.job_queue_item => {
                    CheckMenuItemEvent::Click => RekeszMenuMessage::ToggleJobQueue,
                },
                self.develop_inspector_item => {
                    CheckMenuItemEvent::Click => RekeszMenuMessage::ToggleDevelopInspector,
                },
                self.developed_item => {
                    CheckMenuItemEvent::Click => RekeszMenuMessage::ToggleDeveloped,
                },
            }
        };
        futures::future::join(main_fut, edit_fut).await;
        unreachable!()
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.menu_bar,
            self.file_menu,
            self.view_menu,
            self.import_photos_item,
            self.export_photos_item,
            self.import_lightroom_item,
            self.cache_stats_item,
            self.settings_item,
            self.quit_item,
            self.job_queue_item,
            self.develop_inspector_item,
            self.developed_item
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            RekeszMenuMessage::ImportPhotos => sender.output(RekeszMenuEvent::ImportPhotos),
            RekeszMenuMessage::ExportPhotos => sender.output(RekeszMenuEvent::ExportPhotos),
            RekeszMenuMessage::ImportLightroom => sender.output(RekeszMenuEvent::ImportLightroom),
            RekeszMenuMessage::OpenCacheStatistics => {
                sender.output(RekeszMenuEvent::OpenCacheStatistics);
            }
            RekeszMenuMessage::OpenSettings => sender.output(RekeszMenuEvent::OpenSettings),
            RekeszMenuMessage::Quit => sender.output(RekeszMenuEvent::Quit),
            RekeszMenuMessage::ToggleJobQueue => sender.output(RekeszMenuEvent::ToggleJobQueue),
            RekeszMenuMessage::ToggleDevelopInspector => {
                sender.output(RekeszMenuEvent::ToggleDevelopInspector);
            }
            RekeszMenuMessage::ToggleDeveloped => sender.output(RekeszMenuEvent::ToggleDeveloped),
            RekeszMenuMessage::SetJobQueueChecked(v) => {
                self.job_queue_item.set_checked(v)?;
            }
            RekeszMenuMessage::SetDevelopInspectorChecked(v) => {
                self.develop_inspector_item.set_checked(v)?;
            }
            RekeszMenuMessage::SetDevelopedChecked(v) => {
                self.developed_item.set_checked(v)?;
            }
            RekeszMenuMessage::SetExportEnabled(v) => {
                self.export_photos_item.set_enabled(v)?;
            }
        }
        Ok(false)
    }
}
