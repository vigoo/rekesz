//! Native modal dialogs for Photo Stories (`SiteSettingsDialog`,
//! `StoryMetaDialog`, `StoryRawExportDialog`).
//!
//! All dialogs declare `dialog: Child<Dialog>` as their **last** struct field
//! for Qt 6 destructor safety.

use std::path::PathBuf;

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    stories::{
        RoutingProviderKind, SiteConfig, Story, StoryImageFormat, StoryStatus, StoryTheme,
        raw_export::RawExportImageMode,
    },
    ui,
};

// ─── Site Settings Dialog ────────────────────────────────────────────────────

pub struct SiteSettingsDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub config: SiteConfig,
}

#[derive(Clone, Debug)]
pub enum SiteSettingsDialogResult {
    Save(Box<SiteConfig>),
    Cancelled,
}

pub struct SiteSettingsDialog {
    draft: SiteConfig,

    title_label: Child<Label>,
    title_edit: Child<Edit>,
    author_label: Child<Label>,
    author_edit: Child<Edit>,
    base_url_label: Child<Label>,
    base_url_edit: Child<Edit>,
    theme_label: Child<Label>,
    theme_combo: Child<ComboBox>,
    output_label: Child<Label>,
    output_edit: Child<Edit>,
    output_browse_btn: Child<Button>,
    format_label: Child<Label>,
    format_combo: Child<ComboBox>,
    routing_label: Child<Label>,
    routing_combo: Child<ComboBox>,
    endpoint_label: Child<Label>,
    endpoint_edit: Child<Edit>,
    api_key_label: Child<Label>,
    api_key_edit: Child<Edit>,
    error_label: Child<Label>,
    cancel_btn: Child<Button>,
    save_btn: Child<Button>,

    dialog: Child<Dialog>,
}

pub enum SiteSettingsMessage {
    Redraw,
    CloseRequested,
    BrowseOutput,
    Save,
    Cancel,
}

impl Component for SiteSettingsDialog {
    type Event = SiteSettingsDialogResult;
    type Init<'a> = SiteSettingsDialogInit<'a>;
    type Message = SiteSettingsMessage;
    type Error = anyhow::Error;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let draft = init.config;
        init! {
            dialog: Dialog = (init.owner) => {
                text: "Photo Blog Site Settings",
                size: Size::new(500.0, 444.0),
            },
            title_label: Label = (&dialog) => { text: "Blog title:" },
            title_edit: Edit = (&dialog) => { text: draft.title.clone() },
            author_label: Label = (&dialog) => { text: "Author:" },
            author_edit: Edit = (&dialog) => { text: draft.author.clone() },
            base_url_label: Label = (&dialog) => { text: "Base URL (optional):" },
            base_url_edit: Edit = (&dialog) => { text: draft.base_url.clone() },
            theme_label: Label = (&dialog) => { text: "Default theme:" },
            theme_combo: ComboBox = (&dialog),
            output_label: Label = (&dialog) => { text: "Output directory:" },
            output_edit: Edit = (&dialog) => {
                text: draft.output_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            },
            output_browse_btn: Button = (&dialog) => { text: "Browse…" },
            format_label: Label = (&dialog) => { text: "Image format:" },
            format_combo: ComboBox = (&dialog),
            routing_label: Label = (&dialog) => { text: "Map routing provider:" },
            routing_combo: ComboBox = (&dialog),
            endpoint_label: Label = (&dialog) => { text: "Custom endpoint URL:" },
            endpoint_edit: Edit = (&dialog) => {
                text: draft.routing_settings.endpoint_override.clone().unwrap_or_default(),
            },
            api_key_label: Label = (&dialog) => { text: "Routing API key:" },
            api_key_edit: Edit = (&dialog) => {
                text: draft.routing_settings.api_key.clone().unwrap_or_default(),
            },
            error_label: Label = (&dialog) => { text: "", word_wrap: true },
            cancel_btn: Button = (&dialog) => { text: "Cancel" },
            save_btn: Button = (&dialog) => { text: "Save" },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;

        for theme in StoryTheme::ALL {
            theme_combo.push(theme.label())?;
        }
        theme_combo.set_selection(match draft.default_theme {
            StoryTheme::Dark => 0,
            StoryTheme::Light => 1,
        })?;

        for fmt in StoryImageFormat::ALL {
            format_combo.push(fmt.label())?;
        }
        format_combo.set_selection(match draft.image_settings.format {
            StoryImageFormat::Jpeg => 0,
            StoryImageFormat::JpegAndAvif => 1,
        })?;

        for prov in RoutingProviderKind::ALL {
            routing_combo.push(prov.label())?;
        }
        let prov_idx = RoutingProviderKind::ALL
            .iter()
            .position(|&p| p == draft.routing_settings.provider)
            .unwrap_or(0);
        routing_combo.set_selection(prov_idx)?;

        dialog.show()?;
        Ok(Self {
            draft,
            title_label,
            title_edit,
            author_label,
            author_edit,
            base_url_label,
            base_url_edit,
            theme_label,
            theme_combo,
            output_label,
            output_edit,
            output_browse_btn,
            format_label,
            format_combo,
            routing_label,
            routing_combo,
            endpoint_label,
            endpoint_edit,
            api_key_label,
            api_key_edit,
            error_label,
            cancel_btn,
            save_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => SiteSettingsMessage::Redraw,
                DialogEvent::Accept => SiteSettingsMessage::Save,
                DialogEvent::Cancel | DialogEvent::Close => SiteSettingsMessage::CloseRequested,
            },
            self.output_browse_btn => {
                ButtonEvent::Click => SiteSettingsMessage::BrowseOutput,
            },
            self.save_btn => {
                ButtonEvent::Click => SiteSettingsMessage::Save,
            },
            self.cancel_btn => {
                ButtonEvent::Click => SiteSettingsMessage::Cancel,
            },
            self.title_label => {},
            self.title_edit => {},
            self.author_label => {},
            self.author_edit => {},
            self.base_url_label => {},
            self.base_url_edit => {},
            self.theme_label => {},
            self.theme_combo => {},
            self.output_label => {},
            self.output_edit => {},
            self.format_label => {},
            self.format_combo => {},
            self.routing_label => {},
            self.routing_combo => {},
            self.endpoint_label => {},
            self.endpoint_edit => {},
            self.api_key_label => {},
            self.api_key_edit => {},
            self.error_label => {},
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.title_label,
            self.title_edit,
            self.author_label,
            self.author_edit,
            self.base_url_label,
            self.base_url_edit,
            self.theme_label,
            self.theme_combo,
            self.output_label,
            self.output_edit,
            self.output_browse_btn,
            self.format_label,
            self.format_combo,
            self.routing_label,
            self.routing_combo,
            self.endpoint_label,
            self.endpoint_edit,
            self.api_key_label,
            self.api_key_edit,
            self.error_label,
            self.cancel_btn,
            self.save_btn,
            self.dialog
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            SiteSettingsMessage::Redraw => Ok(true),
            SiteSettingsMessage::CloseRequested | SiteSettingsMessage::Cancel => {
                sender.output(SiteSettingsDialogResult::Cancelled);
                Ok(false)
            }
            SiteSettingsMessage::BrowseOutput => {
                if let Some(dir) = FileBox::new()
                    .title("Choose Static Site Output Folder")
                    .open_folder(&self.dialog)?
                    .await?
                {
                    let path = PathBuf::from(dir);
                    self.output_edit.set_text(path.display().to_string())?;
                }
                Ok(true)
            }
            SiteSettingsMessage::Save => {
                let mut next = self.draft.clone();
                next.title = self.title_edit.text()?.trim().to_owned();
                next.author = self.author_edit.text()?.trim().to_owned();
                next.base_url = self.base_url_edit.text()?.trim().to_owned();
                next.default_theme = match self.theme_combo.selection()? {
                    Some(1) => StoryTheme::Light,
                    _ => StoryTheme::Dark,
                };
                let out_str = self.output_edit.text()?.trim().to_owned();
                next.output_dir = if out_str.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(out_str))
                };
                next.image_settings.format = match self.format_combo.selection()? {
                    Some(1) => StoryImageFormat::JpegAndAvif,
                    _ => StoryImageFormat::Jpeg,
                };
                let prov_idx = self.routing_combo.selection()?.unwrap_or(0);
                next.routing_settings.provider = RoutingProviderKind::ALL
                    .get(prov_idx)
                    .copied()
                    .unwrap_or_default();
                let endpoint = self.endpoint_edit.text()?.trim().to_owned();
                next.routing_settings.endpoint_override = if endpoint.is_empty() {
                    None
                } else {
                    Some(endpoint)
                };
                let key = self.api_key_edit.text()?.trim().to_owned();
                next.routing_settings.api_key = if key.is_empty() { None } else { Some(key) };

                if let Err(err) = next.validate() {
                    self.error_label.set_text(err.to_string())?;
                    return Ok(true);
                }
                sender.output(SiteSettingsDialogResult::Save(Box::new(next)));
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let size = self.dialog.client_size()?;
        let mut out_row = layout! {
            Grid::from_str("1*,auto", "28").unwrap(),
            self.output_edit => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
            self.output_browse_btn => { column: 1, row: 0, width: 80.0, height: 26.0, margin: ui::margin_ltrb(6.0, 0.0, 0.0, 0.0) },
        };
        let mut btn_row = layout! {
            Grid::from_str("1*,auto,auto", "30").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 84.0, height: 28.0, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.save_btn => { column: 2, row: 0, width: 84.0, height: 28.0 },
        };
        let mut grid = layout! {
            Grid::from_str("140,1*", "30,30,30,30,30,30,30,30,30,1*,32").unwrap(),
            self.title_label => { column: 0, row: 0, valign: VAlign::Center },
            self.title_edit => { column: 1, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
            self.author_label => { column: 0, row: 1, valign: VAlign::Center },
            self.author_edit => { column: 1, row: 1, halign: HAlign::Stretch, valign: VAlign::Center },
            self.base_url_label => { column: 0, row: 2, valign: VAlign::Center },
            self.base_url_edit => { column: 1, row: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            self.theme_label => { column: 0, row: 3, valign: VAlign::Center },
            self.theme_combo => { column: 1, row: 3, halign: HAlign::Stretch, valign: VAlign::Center },
            self.output_label => { column: 0, row: 4, valign: VAlign::Center },
            out_row => { column: 1, row: 4, halign: HAlign::Stretch, valign: VAlign::Center },
            self.format_label => { column: 0, row: 5, valign: VAlign::Center },
            self.format_combo => { column: 1, row: 5, halign: HAlign::Stretch, valign: VAlign::Center },
            self.routing_label => { column: 0, row: 6, valign: VAlign::Center },
            self.routing_combo => { column: 1, row: 6, halign: HAlign::Stretch, valign: VAlign::Center },
            self.endpoint_label => { column: 0, row: 7, valign: VAlign::Center },
            self.endpoint_edit => { column: 1, row: 7, halign: HAlign::Stretch, valign: VAlign::Center },
            self.api_key_label => { column: 0, row: 8, valign: VAlign::Center },
            self.api_key_edit => { column: 1, row: 8, halign: HAlign::Stretch, valign: VAlign::Center },
            self.error_label => { column: 0, row: 9, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            btn_row => { column: 0, row: 10, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
        };
        grid.set_rect(Rect::new(
            Point::new(14.0, 14.0),
            Size::new(
                (size.width - 28.0).max(100.0),
                (size.height - 28.0).max(100.0),
            ),
        ))?;
        Ok(())
    }
}

// ─── Story Metadata Dialog ───────────────────────────────────────────────────

pub struct StoryMetaDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub story: Story,
    /// Slugs already taken by *other* stories in the catalog.
    pub taken_slugs: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum StoryMetaDialogResult {
    Save {
        title: String,
        slug: String,
        subtitle: String,
        published_at: Option<String>,
        status: StoryStatus,
        theme: Option<StoryTheme>,
        location_label: Option<String>,
    },
    Cancelled,
}

pub struct StoryMetaDialog {
    taken_slugs: Vec<String>,
    title_label: Child<Label>,
    title_edit: Child<Edit>,
    slug_label: Child<Label>,
    slug_edit: Child<Edit>,
    subtitle_label: Child<Label>,
    subtitle_edit: Child<Edit>,
    date_label: Child<Label>,
    date_edit: Child<Edit>,
    location_label: Child<Label>,
    location_edit: Child<Edit>,
    status_label: Child<Label>,
    status_combo: Child<ComboBox>,
    theme_label: Child<Label>,
    theme_combo: Child<ComboBox>,
    error_label: Child<Label>,
    cancel_btn: Child<Button>,
    save_btn: Child<Button>,

    dialog: Child<Dialog>,
}

pub enum StoryMetaMessage {
    Redraw,
    Save,
    Cancel,
}

impl Component for StoryMetaDialog {
    type Event = StoryMetaDialogResult;
    type Init<'a> = StoryMetaDialogInit<'a>;
    type Message = StoryMetaMessage;
    type Error = anyhow::Error;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let story = init.story;
        init! {
            dialog: Dialog = (init.owner) => {
                text: "Story Details",
                size: Size::new(460.0, 360.0),
            },
            title_label: Label = (&dialog) => { text: "Title:" },
            title_edit: Edit = (&dialog) => { text: story.title.clone() },
            slug_label: Label = (&dialog) => { text: "URL slug:" },
            slug_edit: Edit = (&dialog) => { text: story.slug.clone() },
            subtitle_label: Label = (&dialog) => { text: "Subtitle:" },
            subtitle_edit: Edit = (&dialog) => { text: story.subtitle.clone() },
            date_label: Label = (&dialog) => { text: "Date (YYYY-MM-DD):" },
            date_edit: Edit = (&dialog) => { text: story.published_at.clone().unwrap_or_default() },
            location_label: Label = (&dialog) => { text: "Location label:" },
            location_edit: Edit = (&dialog) => { text: story.location_label.clone().unwrap_or_default() },
            status_label: Label = (&dialog) => { text: "Status:" },
            status_combo: ComboBox = (&dialog),
            theme_label: Label = (&dialog) => { text: "Theme:" },
            theme_combo: ComboBox = (&dialog),
            error_label: Label = (&dialog) => { text: "", word_wrap: true },
            cancel_btn: Button = (&dialog) => { text: "Cancel" },
            save_btn: Button = (&dialog) => { text: "Apply" },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;

        status_combo.push("Draft")?;
        status_combo.push("Published")?;
        status_combo.set_selection(match story.status {
            StoryStatus::Draft => 0,
            StoryStatus::Published => 1,
        })?;

        theme_combo.push("Site default")?;
        theme_combo.push("Dark")?;
        theme_combo.push("Light")?;
        theme_combo.set_selection(match story.theme {
            None => 0,
            Some(StoryTheme::Dark) => 1,
            Some(StoryTheme::Light) => 2,
        })?;

        dialog.show()?;
        Ok(Self {
            taken_slugs: init.taken_slugs,
            title_label,
            title_edit,
            slug_label,
            slug_edit,
            subtitle_label,
            subtitle_edit,
            date_label,
            date_edit,
            location_label,
            location_edit,
            status_label,
            status_combo,
            theme_label,
            theme_combo,
            error_label,
            cancel_btn,
            save_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => StoryMetaMessage::Redraw,
                DialogEvent::Accept => StoryMetaMessage::Save,
                DialogEvent::Cancel | DialogEvent::Close => StoryMetaMessage::Cancel,
            },
            self.save_btn => {
                ButtonEvent::Click => StoryMetaMessage::Save,
            },
            self.cancel_btn => {
                ButtonEvent::Click => StoryMetaMessage::Cancel,
            },
            self.title_label => {},
            self.title_edit => {},
            self.slug_label => {},
            self.slug_edit => {},
            self.subtitle_label => {},
            self.subtitle_edit => {},
            self.date_label => {},
            self.date_edit => {},
            self.location_label => {},
            self.location_edit => {},
            self.status_label => {},
            self.status_combo => {},
            self.theme_label => {},
            self.theme_combo => {},
            self.error_label => {},
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.title_label,
            self.title_edit,
            self.slug_label,
            self.slug_edit,
            self.subtitle_label,
            self.subtitle_edit,
            self.date_label,
            self.date_edit,
            self.location_label,
            self.location_edit,
            self.status_label,
            self.status_combo,
            self.theme_label,
            self.theme_combo,
            self.error_label,
            self.cancel_btn,
            self.save_btn,
            self.dialog
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            StoryMetaMessage::Redraw => Ok(true),
            StoryMetaMessage::Cancel => {
                sender.output(StoryMetaDialogResult::Cancelled);
                Ok(false)
            }
            StoryMetaMessage::Save => {
                let title = self.title_edit.text()?.trim().to_owned();
                let slug = self.slug_edit.text()?.trim().to_owned();
                if title.is_empty() {
                    self.error_label.set_text("Title cannot be empty")?;
                    return Ok(true);
                }
                if let Err(err) = rekesz::stories::validate_slug(&slug) {
                    self.error_label.set_text(err.to_string())?;
                    return Ok(true);
                }
                if self.taken_slugs.iter().any(|s| s == &slug) {
                    self.error_label
                        .set_text(format!("Slug \"{slug}\" is already used by another story"))?;
                    return Ok(true);
                }
                let subtitle = self.subtitle_edit.text()?.trim().to_owned();
                let date_raw = self.date_edit.text()?.trim().to_owned();
                let published_at = if date_raw.is_empty() {
                    None
                } else {
                    if let Err(err) = rekesz::stories::validate_published_at(&date_raw) {
                        self.error_label.set_text(err.to_string())?;
                        return Ok(true);
                    }
                    Some(date_raw)
                };
                let loc_raw = self.location_edit.text()?.trim().to_owned();
                let location_label = if loc_raw.is_empty() {
                    None
                } else {
                    Some(loc_raw)
                };
                let status = match self.status_combo.selection()? {
                    Some(1) => StoryStatus::Published,
                    _ => StoryStatus::Draft,
                };
                let theme = match self.theme_combo.selection()? {
                    Some(1) => Some(StoryTheme::Dark),
                    Some(2) => Some(StoryTheme::Light),
                    _ => None,
                };
                sender.output(StoryMetaDialogResult::Save {
                    title,
                    slug,
                    subtitle,
                    published_at,
                    status,
                    theme,
                    location_label,
                });
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let size = self.dialog.client_size()?;
        let mut btn_row = layout! {
            Grid::from_str("1*,auto,auto", "30").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 84.0, height: 28.0, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.save_btn => { column: 2, row: 0, width: 84.0, height: 28.0 },
        };
        let mut grid = layout! {
            Grid::from_str("144,1*", "30,30,30,30,30,30,30,1*,32").unwrap(),
            self.title_label => { column: 0, row: 0, valign: VAlign::Center },
            self.title_edit => { column: 1, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
            self.slug_label => { column: 0, row: 1, valign: VAlign::Center },
            self.slug_edit => { column: 1, row: 1, halign: HAlign::Stretch, valign: VAlign::Center },
            self.subtitle_label => { column: 0, row: 2, valign: VAlign::Center },
            self.subtitle_edit => { column: 1, row: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            self.date_label => { column: 0, row: 3, valign: VAlign::Center },
            self.date_edit => { column: 1, row: 3, halign: HAlign::Stretch, valign: VAlign::Center },
            self.location_label => { column: 0, row: 4, valign: VAlign::Center },
            self.location_edit => { column: 1, row: 4, halign: HAlign::Stretch, valign: VAlign::Center },
            self.status_label => { column: 0, row: 5, valign: VAlign::Center },
            self.status_combo => { column: 1, row: 5, halign: HAlign::Stretch, valign: VAlign::Center },
            self.theme_label => { column: 0, row: 6, valign: VAlign::Center },
            self.theme_combo => { column: 1, row: 6, halign: HAlign::Stretch, valign: VAlign::Center },
            self.error_label => { column: 0, row: 7, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            btn_row => { column: 0, row: 8, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
        };
        grid.set_rect(Rect::new(
            Point::new(14.0, 14.0),
            Size::new(
                (size.width - 28.0).max(100.0),
                (size.height - 28.0).max(100.0),
            ),
        ))?;
        Ok(())
    }
}

// ─── Raw Export Dialog ───────────────────────────────────────────────────────

pub struct StoryRawExportDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub story_title: String,
    pub default_dir: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub enum StoryRawExportDialogResult {
    Export {
        destination: PathBuf,
        image_mode: RawExportImageMode,
    },
    Cancelled,
}

pub struct StoryRawExportDialog {
    dest_label: Child<Label>,
    dest_edit: Child<Edit>,
    browse_btn: Child<Button>,
    mode_label: Child<Label>,
    mode_combo: Child<ComboBox>,
    error_label: Child<Label>,
    cancel_btn: Child<Button>,
    export_btn: Child<Button>,

    dialog: Child<Dialog>,
}

pub enum StoryRawExportMessage {
    Redraw,
    Browse,
    Export,
    Cancel,
}

impl Component for StoryRawExportDialog {
    type Event = StoryRawExportDialogResult;
    type Init<'a> = StoryRawExportDialogInit<'a>;
    type Message = StoryRawExportMessage;
    type Error = anyhow::Error;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        init! {
            dialog: Dialog = (init.owner) => {
                text: format!("Raw Export — {}", init.story_title),
                size: Size::new(460.0, 210.0),
            },
            dest_label: Label = (&dialog) => { text: "Export folder:" },
            dest_edit: Edit = (&dialog) => {
                text: init.default_dir.map(|p| p.display().to_string()).unwrap_or_default(),
            },
            browse_btn: Button = (&dialog) => { text: "Browse…" },
            mode_label: Label = (&dialog) => { text: "Images:" },
            mode_combo: ComboBox = (&dialog),
            error_label: Label = (&dialog) => { text: "", word_wrap: true },
            cancel_btn: Button = (&dialog) => { text: "Cancel" },
            export_btn: Button = (&dialog) => { text: "Export" },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;

        mode_combo.push("Developed JPEGs (92%)")?;
        mode_combo.push("Original source files")?;
        mode_combo.set_selection(0)?;

        dialog.show()?;
        Ok(Self {
            dest_label,
            dest_edit,
            browse_btn,
            mode_label,
            mode_combo,
            error_label,
            cancel_btn,
            export_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => StoryRawExportMessage::Redraw,
                DialogEvent::Accept => StoryRawExportMessage::Export,
                DialogEvent::Cancel | DialogEvent::Close => StoryRawExportMessage::Cancel,
            },
            self.browse_btn => {
                ButtonEvent::Click => StoryRawExportMessage::Browse,
            },
            self.export_btn => {
                ButtonEvent::Click => StoryRawExportMessage::Export,
            },
            self.cancel_btn => {
                ButtonEvent::Click => StoryRawExportMessage::Cancel,
            },
            self.dest_label => {},
            self.dest_edit => {},
            self.mode_label => {},
            self.mode_combo => {},
            self.error_label => {},
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dest_label,
            self.dest_edit,
            self.browse_btn,
            self.mode_label,
            self.mode_combo,
            self.error_label,
            self.cancel_btn,
            self.export_btn,
            self.dialog
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            StoryRawExportMessage::Redraw => Ok(true),
            StoryRawExportMessage::Cancel => {
                sender.output(StoryRawExportDialogResult::Cancelled);
                Ok(false)
            }
            StoryRawExportMessage::Browse => {
                if let Some(dir) = FileBox::new()
                    .title("Choose Raw Export Destination")
                    .open_folder(&self.dialog)?
                    .await?
                {
                    self.dest_edit
                        .set_text(PathBuf::from(dir).display().to_string())?;
                }
                Ok(true)
            }
            StoryRawExportMessage::Export => {
                let raw = self.dest_edit.text()?.trim().to_owned();
                if raw.is_empty() {
                    self.error_label
                        .set_text("Please pick a destination folder")?;
                    return Ok(true);
                }
                let image_mode = match self.mode_combo.selection()? {
                    Some(1) => RawExportImageMode::OriginalCopy,
                    _ => RawExportImageMode::DevelopedJpeg { quality: 92 },
                };
                sender.output(StoryRawExportDialogResult::Export {
                    destination: PathBuf::from(raw),
                    image_mode,
                });
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let size = self.dialog.client_size()?;
        let mut dest_row = layout! {
            Grid::from_str("1*,auto", "28").unwrap(),
            self.dest_edit => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
            self.browse_btn => { column: 1, row: 0, width: 80.0, height: 26.0, margin: ui::margin_ltrb(6.0, 0.0, 0.0, 0.0) },
        };
        let mut btn_row = layout! {
            Grid::from_str("1*,auto,auto", "30").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 84.0, height: 28.0, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.export_btn => { column: 2, row: 0, width: 84.0, height: 28.0 },
        };
        let mut grid = layout! {
            Grid::from_str("110,1*", "30,30,1*,32").unwrap(),
            self.dest_label => { column: 0, row: 0, valign: VAlign::Center },
            dest_row => { column: 1, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
            self.mode_label => { column: 0, row: 1, valign: VAlign::Center },
            self.mode_combo => { column: 1, row: 1, halign: HAlign::Stretch, valign: VAlign::Center },
            self.error_label => { column: 0, row: 2, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            btn_row => { column: 0, row: 3, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
        };
        grid.set_rect(Rect::new(
            Point::new(14.0, 14.0),
            Size::new(
                (size.width - 28.0).max(100.0),
                (size.height - 28.0).max(100.0),
            ),
        ))?;
        Ok(())
    }
}

// ─── Auto-Draft Story Dialog ─────────────────────────────────────────────────

pub struct StoryDraftDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub default_title: String,
    /// `None` when drafting from an album that has not been scanned yet.
    pub photo_count: Option<usize>,
}

#[derive(Clone, Debug)]
pub enum StoryDraftDialogResult {
    Draft {
        title: String,
        theme: Option<StoryTheme>,
        include_daily_maps: bool,
    },
    Cancelled,
}

pub struct StoryDraftDialog {
    summary_label: Child<Label>,
    title_label: Child<Label>,
    title_edit: Child<Edit>,
    theme_label: Child<Label>,
    theme_combo: Child<ComboBox>,
    maps_check: Child<CheckBox>,
    error_label: Child<Label>,
    cancel_btn: Child<Button>,
    create_btn: Child<Button>,

    dialog: Child<Dialog>,
}

pub enum StoryDraftMessage {
    Redraw,
    Create,
    Cancel,
}

impl Component for StoryDraftDialog {
    type Event = StoryDraftDialogResult;
    type Init<'a> = StoryDraftDialogInit<'a>;
    type Message = StoryDraftMessage;
    type Error = anyhow::Error;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let summary_text = match init.photo_count {
            Some(1) => "Group 1 photo chronologically into a justified photo story.".to_owned(),
            Some(n) => format!(
                "Group {n} photos chronologically by day into justified photo groups."
            ),
            None => "Scan and group photos from this album chronologically by day into justified photo groups."
                .to_owned(),
        };
        init! {
            dialog: Dialog = (init.owner) => {
                text: "Draft Story from Photos",
                size: Size::new(440.0, 256.0),
            },
            summary_label: Label = (&dialog) => { text: summary_text, word_wrap: true },
            title_label: Label = (&dialog) => { text: "Story title:" },
            title_edit: Edit = (&dialog) => { text: init.default_title },
            theme_label: Label = (&dialog) => { text: "Theme:" },
            theme_combo: ComboBox = (&dialog),
            maps_check: CheckBox = (&dialog) => {
                text: "Seed daily route maps from photo GPS",
                checked: true,
            },
            error_label: Label = (&dialog) => { text: "", word_wrap: true },
            cancel_btn: Button = (&dialog) => { text: "Cancel" },
            create_btn: Button = (&dialog) => { text: "Create Draft" },
        }
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;

        theme_combo.push("Site default")?;
        theme_combo.push("Dark")?;
        theme_combo.push("Light")?;
        theme_combo.set_selection(0)?;

        dialog.show()?;
        Ok(Self {
            summary_label,
            title_label,
            title_edit,
            theme_label,
            theme_combo,
            maps_check,
            error_label,
            cancel_btn,
            create_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => StoryDraftMessage::Redraw,
                DialogEvent::Accept => StoryDraftMessage::Create,
                DialogEvent::Cancel | DialogEvent::Close => StoryDraftMessage::Cancel,
            },
            self.create_btn => {
                ButtonEvent::Click => StoryDraftMessage::Create,
            },
            self.cancel_btn => {
                ButtonEvent::Click => StoryDraftMessage::Cancel,
            },
            self.summary_label => {},
            self.title_label => {},
            self.title_edit => {},
            self.theme_label => {},
            self.theme_combo => {},
            self.maps_check => {},
            self.error_label => {},
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.summary_label,
            self.title_label,
            self.title_edit,
            self.theme_label,
            self.theme_combo,
            self.maps_check,
            self.error_label,
            self.cancel_btn,
            self.create_btn,
            self.dialog
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            StoryDraftMessage::Redraw => Ok(true),
            StoryDraftMessage::Cancel => {
                sender.output(StoryDraftDialogResult::Cancelled);
                Ok(false)
            }
            StoryDraftMessage::Create => {
                let title = self.title_edit.text()?.trim().to_owned();
                if title.is_empty() {
                    self.error_label.set_text("Story title cannot be empty")?;
                    return Ok(true);
                }
                let theme = match self.theme_combo.selection()? {
                    Some(1) => Some(StoryTheme::Dark),
                    Some(2) => Some(StoryTheme::Light),
                    _ => None,
                };
                let include_daily_maps = self.maps_check.is_checked()?;
                sender.output(StoryDraftDialogResult::Draft {
                    title,
                    theme,
                    include_daily_maps,
                });
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let size = self.dialog.client_size()?;
        let mut btn_row = layout! {
            Grid::from_str("1*,auto,auto", "30").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 84.0, height: 28.0, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.create_btn => { column: 2, row: 0, width: 108.0, height: 28.0 },
        };
        let mut grid = layout! {
            Grid::from_str("100,1*", "40,30,30,28,1*,32").unwrap(),
            self.summary_label => { column: 0, row: 0, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            self.title_label => { column: 0, row: 1, valign: VAlign::Center },
            self.title_edit => { column: 1, row: 1, halign: HAlign::Stretch, valign: VAlign::Center },
            self.theme_label => { column: 0, row: 2, valign: VAlign::Center },
            self.theme_combo => { column: 1, row: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            self.maps_check => { column: 0, row: 3, column_span: 2, valign: VAlign::Center },
            self.error_label => { column: 0, row: 4, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
            btn_row => { column: 0, row: 5, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Center },
        };
        grid.set_rect(Rect::new(
            Point::new(14.0, 14.0),
            Size::new(
                (size.width - 28.0).max(100.0),
                (size.height - 28.0).max(100.0),
            ),
        ))?;
        Ok(())
    }
}

// ─── Pick Existing Story Dialog (Grid "Add to Story…") ───────────────────────

pub struct StoryPickDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub stories: Vec<(i64, String)>,
    pub photo_count: usize,
}

#[derive(Clone, Debug)]
pub enum StoryPickDialogResult {
    Selected(i64),
    Cancelled,
}

pub struct StoryPickDialog {
    story_ids: Vec<i64>,
    prompt_label: Child<Label>,
    story_combo: Child<ComboBox>,
    cancel_btn: Child<Button>,
    add_btn: Child<Button>,

    dialog: Child<Dialog>,
}

pub enum StoryPickMessage {
    Redraw,
    Add,
    Cancel,
}

impl Component for StoryPickDialog {
    type Event = StoryPickDialogResult;
    type Init<'a> = StoryPickDialogInit<'a>;
    type Message = StoryPickMessage;
    type Error = anyhow::Error;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let prompt = format!(
            "Choose a story to append {} photo(s):",
            init.photo_count.max(1)
        );
        init! {
            dialog: Dialog = (init.owner) => {
                text: "Add to Story",
                size: Size::new(400.0, 160.0),
            },
            prompt_label: Label = (&dialog) => { text: prompt },
            story_combo: ComboBox = (&dialog),
            cancel_btn: Button = (&dialog) => { text: "Cancel" },
            add_btn: Button = (&dialog) => { text: "Add" },
        }
        let mut story_ids = Vec::with_capacity(init.stories.len());
        for (id, title) in init.stories {
            story_ids.push(id);
            story_combo.push(title)?;
        }
        if !story_ids.is_empty() {
            story_combo.set_selection(0)?;
        }
        add_btn.set_enabled(!story_ids.is_empty())?;
        dialog.show()?;
        Ok(Self {
            story_ids,
            prompt_label,
            story_combo,
            cancel_btn,
            add_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => StoryPickMessage::Redraw,
                DialogEvent::Accept => StoryPickMessage::Add,
                DialogEvent::Cancel | DialogEvent::Close => StoryPickMessage::Cancel,
            },
            self.add_btn => {
                ButtonEvent::Click => StoryPickMessage::Add,
            },
            self.cancel_btn => {
                ButtonEvent::Click => StoryPickMessage::Cancel,
            },
            self.prompt_label => {},
            self.story_combo => {},
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.prompt_label,
            self.story_combo,
            self.cancel_btn,
            self.add_btn,
            self.dialog
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            StoryPickMessage::Redraw => Ok(true),
            StoryPickMessage::Cancel => {
                sender.output(StoryPickDialogResult::Cancelled);
                Ok(false)
            }
            StoryPickMessage::Add => {
                if let Some(idx) = self.story_combo.selection()?
                    && let Some(&id) = self.story_ids.get(idx)
                {
                    sender.output(StoryPickDialogResult::Selected(id));
                } else {
                    sender.output(StoryPickDialogResult::Cancelled);
                }
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let size = self.dialog.client_size()?;
        let mut btn_row = layout! {
            Grid::from_str("1*,auto,auto", "30").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 84.0, height: 28.0, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.add_btn => { column: 2, row: 0, width: 84.0, height: 28.0 },
        };
        let mut grid = layout! {
            Grid::from_str("1*", "28,32,1*,32").unwrap(),
            self.prompt_label => { column: 0, row: 0, valign: VAlign::Center },
            self.story_combo => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Center },
            btn_row => { column: 0, row: 3, halign: HAlign::Stretch, valign: VAlign::Center },
        };
        grid.set_rect(Rect::new(
            Point::new(14.0, 14.0),
            Size::new(
                (size.width - 28.0).max(100.0),
                (size.height - 28.0).max(100.0),
            ),
        ))?;
        Ok(())
    }
}
