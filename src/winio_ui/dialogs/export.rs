//! Native modal Export Dialog (`winio` M5).

use std::{path::PathBuf, time::SystemTime};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    export::{
        self, ExportConflictPolicy, ExportFormat, ExportNamingRule, ExportResizeMode,
        ExportSettings,
    },
    ui,
};

pub struct ExportDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub sources: Vec<(PathBuf, Option<SystemTime>)>,
    pub scope_label: String,
    pub settings: ExportSettings,
}

#[derive(Clone, Debug)]
pub enum ExportDialogResult {
    Export(ExportSettings),
    Cancelled,
}

const FORMATS: [(ExportFormat, &str); 3] = [
    (ExportFormat::Jpeg, "JPEG (.jpg)"),
    (ExportFormat::Png, "PNG (.png)"),
    (ExportFormat::Tiff, "TIFF (.tif)"),
];

const NAMING_RULES: [(ExportNamingRule, &str); 3] = [
    (ExportNamingRule::Original, "Original filename"),
    (ExportNamingRule::Sequence, "Sequence (prefix_0001)"),
    (ExportNamingRule::Template, "Custom template"),
];

const CONFLICTS: [(ExportConflictPolicy, &str); 3] = [
    (ExportConflictPolicy::AutoRename, "Auto-rename"),
    (ExportConflictPolicy::Skip, "Skip existing"),
    (ExportConflictPolicy::Overwrite, "Overwrite"),
];

const RESIZE_MODES: [(ExportResizeMode, &str); 3] = [
    (ExportResizeMode::LongEdge, "Long edge (px)"),
    (ExportResizeMode::FitBounds, "Max width × height (px)"),
    (ExportResizeMode::Percentage, "Percentage (%)"),
];

pub struct ExportDialog {
    sources: Vec<(PathBuf, Option<SystemTime>)>,
    draft: ExportSettings,

    scope_label: Child<Label>,
    dest_label: Child<Label>,
    dest_edit: Child<Edit>,
    browse_btn: Child<Button>,

    format_label: Child<Label>,
    format_combo: Child<ComboBox>,
    quality_label: Child<Label>,
    quality_slider: Child<Slider>,
    quality_edit: Child<Edit>,

    naming_label: Child<Label>,
    naming_combo: Child<ComboBox>,
    prefix_label: Child<Label>,
    prefix_edit: Child<Edit>,
    template_label: Child<Label>,
    template_edit: Child<Edit>,
    seq_start_label: Child<Label>,
    seq_start_edit: Child<Edit>,

    conflict_label: Child<Label>,
    conflict_combo: Child<ComboBox>,
    develop_check: Child<CheckBox>,

    resize_check: Child<CheckBox>,
    resize_mode_combo: Child<ComboBox>,
    long_edge_edit: Child<Edit>,
    max_w_edit: Child<Edit>,
    max_h_edit: Child<Edit>,
    percent_edit: Child<Edit>,
    dont_enlarge_check: Child<CheckBox>,

    preview_label: Child<Label>,
    error_label: Child<Label>,
    export_btn: Child<Button>,
    cancel_btn: Child<Button>,

    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum ExportDialogMessage {
    Redraw,
    BrowseDestination,
    FieldChanged,
    QualitySliderChanged(usize),
    FormatChanged(Option<usize>),
    NamingChanged(Option<usize>),
    ConflictChanged(Option<usize>),
    ResizeModeChanged(Option<usize>),
    ToggleDevelop,
    ToggleResize,
    ToggleDontEnlarge,
    Accept,
    Cancel,
}

impl ExportDialog {
    fn sync_draft_from_inputs(&mut self) -> Result<()> {
        let dest = self.dest_edit.text()?.trim().to_owned();
        self.draft.destination = (!dest.is_empty()).then(|| PathBuf::from(dest));
        self.draft.sequence_prefix = self.prefix_edit.text()?;
        self.draft.naming_template = self.template_edit.text()?;
        if let Ok(v) = self.seq_start_edit.text()?.trim().parse::<u32>() {
            self.draft.sequence_start = v;
        }
        if let Ok(v) = self.quality_edit.text()?.trim().parse::<u8>() {
            self.draft.jpeg_quality = v.clamp(1, 100);
            self.quality_slider
                .set_pos(usize::from(self.draft.jpeg_quality))?;
        }
        if let Ok(v) = self.long_edge_edit.text()?.trim().parse::<u32>() {
            self.draft.resize_long_edge = v;
        }
        if let Ok(v) = self.max_w_edit.text()?.trim().parse::<u32>() {
            self.draft.resize_max_width = v;
        }
        if let Ok(v) = self.max_h_edit.text()?.trim().parse::<u32>() {
            self.draft.resize_max_height = v;
        }
        if let Ok(v) = self.percent_edit.text()?.trim().parse::<u16>() {
            self.draft.resize_percent = v.clamp(1, 400);
        }
        self.update_control_states()?;
        self.update_preview()?;
        Ok(())
    }

    fn update_control_states(&mut self) -> Result<()> {
        let is_jpeg = self.draft.format == ExportFormat::Jpeg;
        self.quality_slider.set_enabled(is_jpeg)?;
        self.quality_edit.set_enabled(is_jpeg)?;

        let is_seq = self.draft.naming_rule == ExportNamingRule::Sequence;
        let is_tpl = self.draft.naming_rule == ExportNamingRule::Template;
        self.prefix_label.set_visible(is_seq)?;
        self.prefix_edit.set_visible(is_seq)?;
        self.prefix_edit.set_enabled(is_seq)?;
        self.template_label.set_visible(is_tpl)?;
        self.template_edit.set_visible(is_tpl)?;
        self.template_edit.set_enabled(is_tpl)?;
        self.seq_start_label.set_visible(is_seq || is_tpl)?;
        self.seq_start_edit.set_visible(is_seq || is_tpl)?;
        self.seq_start_edit.set_enabled(is_seq || is_tpl)?;

        let resize = self.draft.resize_enabled;
        self.resize_mode_combo.set_visible(resize)?;
        self.resize_mode_combo.set_enabled(resize)?;
        self.dont_enlarge_check.set_visible(resize)?;
        self.dont_enlarge_check.set_enabled(resize)?;
        let show_long = resize && self.draft.resize_mode == ExportResizeMode::LongEdge;
        let show_bounds = resize && self.draft.resize_mode == ExportResizeMode::FitBounds;
        let show_pct = resize && self.draft.resize_mode == ExportResizeMode::Percentage;
        self.long_edge_edit.set_visible(show_long)?;
        self.long_edge_edit.set_enabled(show_long)?;
        self.max_w_edit.set_visible(show_bounds)?;
        self.max_w_edit.set_enabled(show_bounds)?;
        self.max_h_edit.set_visible(show_bounds)?;
        self.max_h_edit.set_enabled(show_bounds)?;
        self.percent_edit.set_visible(show_pct)?;
        self.percent_edit.set_enabled(show_pct)?;
        Ok(())
    }

    fn update_preview(&mut self) -> Result<()> {
        let names = export::preview_filenames(&self.draft, &self.sources, 3);
        let text = if names.is_empty() {
            "Preview: (no photos selected)".to_owned()
        } else {
            format!("Preview: {}", names.join(", "))
        };
        self.preview_label.set_text(text)?;
        Ok(())
    }
}

impl Component for ExportDialog {
    type Error = anyhow::Error;
    type Event = ExportDialogResult;
    type Init<'a> = ExportDialogInit<'a>;
    type Message = ExportDialogMessage;

    async fn init(mut init: Self::Init<'_>, sender: &ComponentSender<Self>) -> Result<Self> {
        init.settings.normalize();
        let dest = init.settings.destination.clone().unwrap_or_else(|| {
            ExportSettings::fallback_destination(init.sources.first().map(|(p, _)| p.as_path()))
        });
        init.settings.destination = Some(dest.clone());

        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(true);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "Export Photos",
                size: Size::new(620.0, 560.0),
            },
            scope_label: Label = (&dialog) => {
                text: format!("Exporting {} ({} photos)", init.scope_label, init.sources.len()),
            },
            dest_label: Label = (&dialog) => {
                text: "Destination:",
            },
            dest_edit: Edit = (&dialog) => {
                text: &dest.to_string_lossy(),
            },
            browse_btn: Button = (&dialog) => {
                text: "Browse…",
            },
            format_label: Label = (&dialog) => {
                text: "Format:",
            },
            format_combo: ComboBox = (&dialog),
            quality_label: Label = (&dialog) => {
                text: "JPEG Quality:",
            },
            quality_slider: Slider = (&dialog) => {
                minimum: 1,
                maximum: 100,
                pos: usize::from(init.settings.jpeg_quality),
                tick_pos: TickPosition::None,
            },
            quality_edit: Edit = (&dialog) => {
                text: init.settings.jpeg_quality.to_string(),
            },
            naming_label: Label = (&dialog) => {
                text: "Naming:",
            },
            naming_combo: ComboBox = (&dialog),
            prefix_label: Label = (&dialog) => {
                text: "Prefix:",
            },
            prefix_edit: Edit = (&dialog) => {
                text: init.settings.sequence_prefix.clone(),
            },
            template_label: Label = (&dialog) => {
                text: "Template:",
            },
            template_edit: Edit = (&dialog) => {
                text: init.settings.naming_template.clone(),
            },
            seq_start_label: Label = (&dialog) => {
                text: "Start #:",
            },
            seq_start_edit: Edit = (&dialog) => {
                text: init.settings.sequence_start.to_string(),
            },
            conflict_label: Label = (&dialog) => {
                text: "If exists:",
            },
            conflict_combo: ComboBox = (&dialog),
            develop_check: CheckBox = (&dialog) => {
                text: "Apply Lightroom develop edits",
                checked: init.settings.apply_develop_edits,
            },
            resize_check: CheckBox = (&dialog) => {
                text: "Resize exported images",
                checked: init.settings.resize_enabled,
            },
            resize_mode_combo: ComboBox = (&dialog),
            long_edge_edit: Edit = (&dialog) => {
                text: init.settings.resize_long_edge.to_string(),
            },
            max_w_edit: Edit = (&dialog) => {
                text: init.settings.resize_max_width.to_string(),
            },
            max_h_edit: Edit = (&dialog) => {
                text: init.settings.resize_max_height.to_string(),
            },
            percent_edit: Edit = (&dialog) => {
                text: init.settings.resize_percent.to_string(),
            },
            dont_enlarge_check: CheckBox = (&dialog) => {
                text: "Don't enlarge smaller images",
                checked: init.settings.dont_enlarge,
            },
            preview_label: Label = (&dialog) => {
                text: "",
            },
            error_label: Label = (&dialog) => {
                text: "",
                word_wrap: true,
            },
            export_btn: Button = (&dialog) => {
                text: "Export",
            },
            cancel_btn: Button = (&dialog) => {
                text: "Cancel",
            },
        }

        let _ = preview_label.set_trimming(TextTrimming::EndEllipsis);
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;

        for (_, label) in FORMATS {
            format_combo.push(label)?;
        }
        format_combo.set_selection(
            FORMATS
                .iter()
                .position(|(f, _)| *f == init.settings.format)
                .unwrap_or(0),
        )?;

        for (_, label) in NAMING_RULES {
            naming_combo.push(label)?;
        }
        naming_combo.set_selection(
            NAMING_RULES
                .iter()
                .position(|(r, _)| *r == init.settings.naming_rule)
                .unwrap_or(0),
        )?;

        for (_, label) in CONFLICTS {
            conflict_combo.push(label)?;
        }
        conflict_combo.set_selection(
            CONFLICTS
                .iter()
                .position(|(c, _)| *c == init.settings.conflict_policy)
                .unwrap_or(0),
        )?;

        for (_, label) in RESIZE_MODES {
            resize_mode_combo.push(label)?;
        }
        resize_mode_combo.set_selection(
            RESIZE_MODES
                .iter()
                .position(|(m, _)| *m == init.settings.resize_mode)
                .unwrap_or(0),
        )?;

        quality_slider
            .pos_prop()?
            .bind(sender, ExportDialogMessage::QualitySliderChanged);
        format_combo
            .selection_prop()?
            .bind(sender, ExportDialogMessage::FormatChanged);
        naming_combo
            .selection_prop()?
            .bind(sender, ExportDialogMessage::NamingChanged);
        conflict_combo
            .selection_prop()?
            .bind(sender, ExportDialogMessage::ConflictChanged);
        resize_mode_combo
            .selection_prop()?
            .bind(sender, ExportDialogMessage::ResizeModeChanged);

        dialog.set_default_button(Some(&export_btn))?;
        dialog.center_on_owner()?;

        let mut dlg = Self {
            sources: init.sources,
            draft: init.settings,
            scope_label,
            dest_label,
            dest_edit,
            browse_btn,
            format_label,
            format_combo,
            quality_label,
            quality_slider,
            quality_edit,
            naming_label,
            naming_combo,
            prefix_label,
            prefix_edit,
            template_label,
            template_edit,
            seq_start_label,
            seq_start_edit,
            conflict_label,
            conflict_combo,
            develop_check,
            resize_check,
            resize_mode_combo,
            long_edge_edit,
            max_w_edit,
            max_h_edit,
            percent_edit,
            dont_enlarge_check,
            preview_label,
            error_label,
            export_btn,
            cancel_btn,
            dialog,
        };
        dlg.update_control_states()?;
        dlg.update_preview()?;
        dlg.dialog.show()?;
        Ok(dlg)
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => ExportDialogMessage::Redraw,
                DialogEvent::Accept => ExportDialogMessage::Accept,
                DialogEvent::Cancel | DialogEvent::Close => ExportDialogMessage::Cancel,
            },
            self.scope_label => {},
            self.dest_label => {},
            self.dest_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.browse_btn => { ButtonEvent::Click => ExportDialogMessage::BrowseDestination },
            self.format_label => {},
            self.format_combo => {},
            self.quality_label => {},
            self.quality_slider => {},
            self.quality_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.naming_label => {},
            self.naming_combo => {},
            self.prefix_label => {},
            self.prefix_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.template_label => {},
            self.template_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.seq_start_label => {},
            self.seq_start_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.conflict_label => {},
            self.conflict_combo => {},
            self.develop_check => { CheckBoxEvent::Click => ExportDialogMessage::ToggleDevelop },
            self.resize_check => { CheckBoxEvent::Click => ExportDialogMessage::ToggleResize },
            self.resize_mode_combo => {},
            self.long_edge_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.max_w_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.max_h_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.percent_edit => { EditEvent::Change => ExportDialogMessage::FieldChanged },
            self.dont_enlarge_check => { CheckBoxEvent::Click => ExportDialogMessage::ToggleDontEnlarge },
            self.preview_label => {},
            self.error_label => {},
            self.export_btn => { ButtonEvent::Click => ExportDialogMessage::Accept },
            self.cancel_btn => { ButtonEvent::Click => ExportDialogMessage::Cancel },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.scope_label,
            self.dest_label,
            self.dest_edit,
            self.browse_btn,
            self.format_label,
            self.format_combo,
            self.quality_label,
            self.quality_slider,
            self.quality_edit,
            self.naming_label,
            self.naming_combo,
            self.prefix_label,
            self.prefix_edit,
            self.template_label,
            self.template_edit,
            self.seq_start_label,
            self.seq_start_edit,
            self.conflict_label,
            self.conflict_combo,
            self.develop_check,
            self.resize_check,
            self.resize_mode_combo,
            self.long_edge_edit,
            self.max_w_edit,
            self.max_h_edit,
            self.percent_edit,
            self.dont_enlarge_check,
            self.preview_label,
            self.error_label,
            self.export_btn,
            self.cancel_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            ExportDialogMessage::Redraw => Ok(true),
            ExportDialogMessage::BrowseDestination => {
                if let Some(dir) = FileBox::new()
                    .title("Choose Export Folder")
                    .open_folder(&self.dialog)?
                    .await?
                {
                    let path = PathBuf::from(dir);
                    self.dest_edit.set_text(path.to_string_lossy().as_ref())?;
                    self.draft.destination = Some(path);
                    self.error_label.set_text("")?;
                    self.update_preview()?;
                }
                Ok(true)
            }
            ExportDialogMessage::FieldChanged => {
                self.error_label.set_text("")?;
                self.sync_draft_from_inputs()?;
                Ok(true)
            }
            ExportDialogMessage::QualitySliderChanged(pos) => {
                let q = pos.clamp(1, 100) as u8;
                self.draft.jpeg_quality = q;
                self.quality_edit.set_text(q.to_string())?;
                Ok(true)
            }
            ExportDialogMessage::FormatChanged(idx) => {
                if let Some(i) = idx
                    && let Some((fmt, _)) = FORMATS.get(i)
                {
                    self.draft.format = *fmt;
                    self.update_control_states()?;
                    self.update_preview()?;
                }
                Ok(true)
            }
            ExportDialogMessage::NamingChanged(idx) => {
                if let Some(i) = idx
                    && let Some((rule, _)) = NAMING_RULES.get(i)
                {
                    self.draft.naming_rule = *rule;
                    self.update_control_states()?;
                    self.update_preview()?;
                }
                Ok(true)
            }
            ExportDialogMessage::ConflictChanged(idx) => {
                if let Some(i) = idx
                    && let Some((policy, _)) = CONFLICTS.get(i)
                {
                    self.draft.conflict_policy = *policy;
                }
                Ok(false)
            }
            ExportDialogMessage::ResizeModeChanged(idx) => {
                if let Some(i) = idx
                    && let Some((mode, _)) = RESIZE_MODES.get(i)
                {
                    self.draft.resize_mode = *mode;
                    self.update_control_states()?;
                }
                Ok(true)
            }
            ExportDialogMessage::ToggleDevelop => {
                self.draft.apply_develop_edits = self.develop_check.is_checked()?;
                Ok(false)
            }
            ExportDialogMessage::ToggleResize => {
                self.draft.resize_enabled = self.resize_check.is_checked()?;
                self.update_control_states()?;
                Ok(true)
            }
            ExportDialogMessage::ToggleDontEnlarge => {
                self.draft.dont_enlarge = self.dont_enlarge_check.is_checked()?;
                Ok(false)
            }
            ExportDialogMessage::Accept => {
                self.sync_draft_from_inputs()?;
                match self.draft.validate() {
                    Ok(()) => {
                        self.dialog.hide()?;
                        sender.output(ExportDialogResult::Export(self.draft.clone()));
                        Ok(false)
                    }
                    Err(err) => {
                        self.error_label.set_text(err)?;
                        Ok(true)
                    }
                }
            }
            ExportDialogMessage::Cancel => {
                self.dialog.hide()?;
                sender.output(ExportDialogResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut dest_row = layout! {
            Grid::from_str("1*,auto", "auto").unwrap(),
            self.dest_edit => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.browse_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center },
        };
        let mut quality_row = layout! {
            Grid::from_str("1*,auto", "auto").unwrap(),
            self.quality_slider => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.quality_edit => { column: 1, row: 0, width: 56.0, valign: VAlign::Center },
        };
        let mut buttons = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 92.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.export_btn => { column: 2, row: 0, width: 120.0, valign: VAlign::Center },
        };

        let is_seq = self.draft.naming_rule == ExportNamingRule::Sequence;
        let is_tpl = self.draft.naming_rule == ExportNamingRule::Template;
        let resize = self.draft.resize_enabled;

        let m_lbl = ui::margin_ltrb(16.0, 4.0, 12.0, 4.0);
        let m_ctl = ui::margin_ltrb(0.0, 4.0, 16.0, 4.0);
        let m_span = ui::margin_ltrb(16.0, 4.0, 16.0, 4.0);

        let mut rows: Vec<&str> = vec![
            "auto", // 0: scope
            "auto", // 1: dest
            "auto", // 2: conflict
            "auto", // 3: format
            "auto", // 4: quality
            "auto", // 5: naming
        ];
        let mut next_row = 6usize;
        let prefix_row = if is_seq {
            rows.push("auto");
            let r = next_row;
            next_row += 1;
            Some(r)
        } else {
            None
        };
        let template_row = if is_tpl {
            rows.push("auto");
            let r = next_row;
            next_row += 1;
            Some(r)
        } else {
            None
        };
        let start_row = if is_seq || is_tpl {
            rows.push("auto");
            let r = next_row;
            next_row += 1;
            Some(r)
        } else {
            None
        };
        let preview_row = next_row;
        rows.push("auto");
        next_row += 1;
        let develop_row = next_row;
        rows.push("auto");
        next_row += 1;
        let resize_row = next_row;
        rows.push("auto");
        next_row += 1;
        let resize_dims_row = if resize {
            rows.push("auto");
            let r = next_row;
            next_row += 1;
            Some(r)
        } else {
            None
        };
        let error_row = next_row;
        rows.push("1*");
        let btns_row = next_row + 1;
        rows.push("auto");

        let mut root = Grid::from_str("auto,1*", rows.join(",")).unwrap();
        root.push(&mut self.scope_label)
            .column(0)
            .row(0)
            .column_span(2)
            .halign(HAlign::Stretch)
            .margin(ui::margin_ltrb(16.0, 14.0, 16.0, 8.0))
            .finish();
        root.push(&mut self.dest_label)
            .column(0)
            .row(1)
            .valign(VAlign::Center)
            .margin(m_lbl)
            .finish();
        root.push(&mut dest_row)
            .column(1)
            .row(1)
            .margin(m_ctl)
            .finish();
        root.push(&mut self.conflict_label)
            .column(0)
            .row(2)
            .valign(VAlign::Center)
            .margin(m_lbl)
            .finish();
        root.push(&mut self.conflict_combo)
            .column(1)
            .row(2)
            .halign(HAlign::Stretch)
            .valign(VAlign::Center)
            .margin(m_ctl)
            .finish();
        root.push(&mut self.format_label)
            .column(0)
            .row(3)
            .valign(VAlign::Center)
            .margin(m_lbl)
            .finish();
        root.push(&mut self.format_combo)
            .column(1)
            .row(3)
            .halign(HAlign::Stretch)
            .valign(VAlign::Center)
            .margin(m_ctl)
            .finish();
        root.push(&mut self.quality_label)
            .column(0)
            .row(4)
            .valign(VAlign::Center)
            .margin(m_lbl)
            .finish();
        root.push(&mut quality_row)
            .column(1)
            .row(4)
            .margin(m_ctl)
            .finish();
        root.push(&mut self.naming_label)
            .column(0)
            .row(5)
            .valign(VAlign::Center)
            .margin(m_lbl)
            .finish();
        root.push(&mut self.naming_combo)
            .column(1)
            .row(5)
            .halign(HAlign::Stretch)
            .valign(VAlign::Center)
            .margin(m_ctl)
            .finish();

        if let Some(r) = prefix_row {
            root.push(&mut self.prefix_label)
                .column(0)
                .row(r)
                .valign(VAlign::Center)
                .margin(m_lbl)
                .finish();
            root.push(&mut self.prefix_edit)
                .column(1)
                .row(r)
                .halign(HAlign::Stretch)
                .valign(VAlign::Center)
                .margin(m_ctl)
                .finish();
        }
        if let Some(r) = template_row {
            root.push(&mut self.template_label)
                .column(0)
                .row(r)
                .valign(VAlign::Center)
                .margin(m_lbl)
                .finish();
            root.push(&mut self.template_edit)
                .column(1)
                .row(r)
                .halign(HAlign::Stretch)
                .valign(VAlign::Center)
                .margin(m_ctl)
                .finish();
        }
        if let Some(r) = start_row {
            root.push(&mut self.seq_start_label)
                .column(0)
                .row(r)
                .valign(VAlign::Center)
                .margin(m_lbl)
                .finish();
            root.push(&mut self.seq_start_edit)
                .column(1)
                .row(r)
                .halign(HAlign::Stretch)
                .valign(VAlign::Center)
                .margin(m_ctl)
                .finish();
        }

        root.push(&mut self.preview_label)
            .column(0)
            .row(preview_row)
            .column_span(2)
            .halign(HAlign::Stretch)
            .margin(m_span)
            .finish();
        root.push(&mut self.develop_check)
            .column(0)
            .row(develop_row)
            .column_span(2)
            .halign(HAlign::Left)
            .margin(m_span)
            .finish();
        root.push(&mut self.resize_check)
            .column(0)
            .row(resize_row)
            .valign(VAlign::Center)
            .margin(m_lbl)
            .finish();
        if resize {
            root.push(&mut self.resize_mode_combo)
                .column(1)
                .row(resize_row)
                .halign(HAlign::Stretch)
                .valign(VAlign::Center)
                .margin(m_ctl)
                .finish();
        }

        let mut resize_dims = Grid::from_str("1*,1*", "auto").unwrap();
        if let Some(r) = resize_dims_row {
            root.push(&mut self.dont_enlarge_check)
                .column(0)
                .row(r)
                .valign(VAlign::Center)
                .margin(m_lbl)
                .finish();
            match self.draft.resize_mode {
                ExportResizeMode::LongEdge => {
                    resize_dims
                        .push(&mut self.long_edge_edit)
                        .column(0)
                        .row(0)
                        .column_span(2)
                        .halign(HAlign::Stretch)
                        .finish();
                }
                ExportResizeMode::FitBounds => {
                    resize_dims
                        .push(&mut self.max_w_edit)
                        .column(0)
                        .row(0)
                        .halign(HAlign::Stretch)
                        .margin(ui::margin_ltrb(0.0, 0.0, 6.0, 0.0))
                        .finish();
                    resize_dims
                        .push(&mut self.max_h_edit)
                        .column(1)
                        .row(0)
                        .halign(HAlign::Stretch)
                        .finish();
                }
                ExportResizeMode::Percentage => {
                    resize_dims
                        .push(&mut self.percent_edit)
                        .column(0)
                        .row(0)
                        .column_span(2)
                        .halign(HAlign::Stretch)
                        .finish();
                }
            }
            root.push(&mut resize_dims)
                .column(1)
                .row(r)
                .margin(m_ctl)
                .finish();
        }

        root.push(&mut self.error_label)
            .column(0)
            .row(error_row)
            .column_span(2)
            .halign(HAlign::Stretch)
            .valign(VAlign::Top)
            .margin(m_span)
            .finish();
        root.push(&mut buttons)
            .column(0)
            .row(btns_row)
            .column_span(2)
            .margin(ui::margin_ltrb(16.0, 6.0, 16.0, 14.0))
            .finish();
        root.set_size(csize)?;
        Ok(())
    }
}
