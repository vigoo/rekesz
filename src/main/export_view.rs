//! Multi-image export dialog, keyboard editing, folder picker, and background
//! export session management.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use gpui::{
    AnyElement, ClipboardItem, Context, KeyDownEvent, MouseButton, PathPromptOptions, Window,
};

use super::*;
use rekesz::export::{
    self, ExportConflictPolicy, ExportFormat, ExportJobItem, ExportJobState, ExportNamingRule,
    ExportResizeMode, ExportSettings, ExportStatus,
};

/// Which text input inside the export dialog currently owns the caret.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExportInputField {
    Destination,
    SequencePrefix,
    NamingTemplate,
    SequenceStart,
    JpegQuality,
    ResizeLongEdge,
    ResizeMaxWidth,
    ResizeMaxHeight,
    ResizePercent,
}

/// Active modal export dialog state.
#[derive(Clone, Debug)]
pub(crate) struct ExportDialogState {
    pub(crate) sources: Vec<(PathBuf, Option<SystemTime>)>,
    pub(crate) scope_label: String,
    pub(crate) draft: ExportSettings,
    pub(crate) destination_input: ui::TextFieldState,
    pub(crate) sequence_prefix_input: ui::TextFieldState,
    pub(crate) naming_template_input: ui::TextFieldState,
    pub(crate) sequence_start_input: ui::TextFieldState,
    pub(crate) jpeg_quality_input: ui::TextFieldState,
    pub(crate) long_edge_input: ui::TextFieldState,
    pub(crate) max_width_input: ui::TextFieldState,
    pub(crate) max_height_input: ui::TextFieldState,
    pub(crate) percent_input: ui::TextFieldState,
    pub(crate) active_field: Option<ExportInputField>,
    pub(crate) error: Option<String>,
}

impl ExportDialogState {
    pub(crate) fn new(
        sources: Vec<(PathBuf, Option<SystemTime>)>,
        scope_label: String,
        mut settings: ExportSettings,
    ) -> Self {
        settings.normalize();
        let destination = settings.destination.clone().unwrap_or_else(|| {
            ExportSettings::fallback_destination(sources.first().map(|(p, _)| p.as_path()))
        });
        settings.destination = Some(destination.clone());
        Self {
            sources,
            scope_label,
            destination_input: ui::TextFieldState::new(destination.to_string_lossy().into_owned()),
            sequence_prefix_input: ui::TextFieldState::new(settings.sequence_prefix.clone()),
            naming_template_input: ui::TextFieldState::new(settings.naming_template.clone()),
            sequence_start_input: ui::TextFieldState::new(settings.sequence_start.to_string()),
            jpeg_quality_input: ui::TextFieldState::new(settings.jpeg_quality.to_string()),
            long_edge_input: ui::TextFieldState::new(settings.resize_long_edge.to_string()),
            max_width_input: ui::TextFieldState::new(settings.resize_max_width.to_string()),
            max_height_input: ui::TextFieldState::new(settings.resize_max_height.to_string()),
            percent_input: ui::TextFieldState::new(settings.resize_percent.to_string()),
            draft: settings,
            active_field: None,
            error: None,
        }
    }

    /// Returns the ordered list of currently visible text inputs for Tab
    /// cycling.
    fn visible_fields(&self) -> Vec<ExportInputField> {
        let mut fields = vec![ExportInputField::Destination];
        match self.draft.naming_rule {
            ExportNamingRule::Original => {}
            ExportNamingRule::Sequence => {
                fields.push(ExportInputField::SequencePrefix);
                fields.push(ExportInputField::SequenceStart);
            }
            ExportNamingRule::Template => {
                fields.push(ExportInputField::NamingTemplate);
                fields.push(ExportInputField::SequenceStart);
            }
        }
        if self.draft.format.supports_quality() {
            fields.push(ExportInputField::JpegQuality);
        }
        if self.draft.resize_enabled {
            match self.draft.resize_mode {
                ExportResizeMode::LongEdge => fields.push(ExportInputField::ResizeLongEdge),
                ExportResizeMode::FitBounds => {
                    fields.push(ExportInputField::ResizeMaxWidth);
                    fields.push(ExportInputField::ResizeMaxHeight);
                }
                ExportResizeMode::Percentage => fields.push(ExportInputField::ResizePercent),
            }
        }
        fields
    }

    fn field_mut(&mut self, field: ExportInputField) -> &mut ui::TextFieldState {
        match field {
            ExportInputField::Destination => &mut self.destination_input,
            ExportInputField::SequencePrefix => &mut self.sequence_prefix_input,
            ExportInputField::NamingTemplate => &mut self.naming_template_input,
            ExportInputField::SequenceStart => &mut self.sequence_start_input,
            ExportInputField::JpegQuality => &mut self.jpeg_quality_input,
            ExportInputField::ResizeLongEdge => &mut self.long_edge_input,
            ExportInputField::ResizeMaxWidth => &mut self.max_width_input,
            ExportInputField::ResizeMaxHeight => &mut self.max_height_input,
            ExportInputField::ResizePercent => &mut self.percent_input,
        }
    }

    /// Synchronizes parsed text-input values into `self.draft` (for live
    /// preview) and returns a validation error if any visible numeric input is
    /// unparseable or out of range.
    pub(crate) fn sync_inputs_into_draft(&mut self) -> Result<(), String> {
        let dest_trimmed = self.destination_input.text().trim();
        self.draft.destination = if dest_trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(dest_trimmed))
        };
        self.draft.sequence_prefix = self.sequence_prefix_input.text().to_owned();
        self.draft.naming_template = self.naming_template_input.text().to_owned();

        if matches!(
            self.draft.naming_rule,
            ExportNamingRule::Sequence | ExportNamingRule::Template
        ) {
            self.draft.sequence_start = self
                .sequence_start_input
                .text()
                .trim()
                .parse::<u32>()
                .map_err(|_| "Start number must be a whole number.".to_owned())?;
        }
        if self.draft.format.supports_quality() {
            let quality = self
                .jpeg_quality_input
                .text()
                .trim()
                .parse::<u16>()
                .map_err(|_| "JPEG quality must be a number between 1 and 100.".to_owned())?;
            if !(1..=100).contains(&quality) {
                return Err("JPEG quality must be between 1 and 100.".to_owned());
            }
            self.draft.jpeg_quality = quality as u8;
        }
        if self.draft.resize_enabled {
            match self.draft.resize_mode {
                ExportResizeMode::LongEdge => {
                    self.draft.resize_long_edge = self
                        .long_edge_input
                        .text()
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| "Long edge must be a whole number of pixels.".to_owned())?;
                }
                ExportResizeMode::FitBounds => {
                    self.draft.resize_max_width = self
                        .max_width_input
                        .text()
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| "Max width must be a whole number of pixels.".to_owned())?;
                    self.draft.resize_max_height = self
                        .max_height_input
                        .text()
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| "Max height must be a whole number of pixels.".to_owned())?;
                }
                ExportResizeMode::Percentage => {
                    self.draft.resize_percent = self
                        .percent_input
                        .text()
                        .trim()
                        .parse::<u16>()
                        .map_err(|_| {
                            "Scale percentage must be a whole number between 1 and 400.".to_owned()
                        })?;
                }
            }
        }
        self.draft.validate()
    }

    /// Best-effort sync for live filename preview while the user is typing.
    fn sync_for_preview(&mut self) {
        let dest_trimmed = self.destination_input.text().trim();
        self.draft.destination = if dest_trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(dest_trimmed))
        };
        self.draft.sequence_prefix = self.sequence_prefix_input.text().to_owned();
        self.draft.naming_template = self.naming_template_input.text().to_owned();
        if let Ok(start) = self.sequence_start_input.text().trim().parse::<u32>() {
            self.draft.sequence_start = start;
        }
        if let Ok(q) = self.jpeg_quality_input.text().trim().parse::<u8>()
            && (1..=100).contains(&q)
        {
            self.draft.jpeg_quality = q;
        }
        if let Ok(v) = self.long_edge_input.text().trim().parse::<u32>()
            && v > 0
        {
            self.draft.resize_long_edge = v;
        }
        if let Ok(v) = self.max_width_input.text().trim().parse::<u32>()
            && v > 0
        {
            self.draft.resize_max_width = v;
        }
        if let Ok(v) = self.max_height_input.text().trim().parse::<u32>()
            && v > 0
        {
            self.draft.resize_max_height = v;
        }
        if let Ok(v) = self.percent_input.text().trim().parse::<u16>()
            && v > 0
        {
            self.draft.resize_percent = v;
        }
    }

    fn footer_summary(&self) -> String {
        let size_part = if !self.draft.resize_enabled {
            "Original size".to_owned()
        } else {
            match self.draft.resize_mode {
                ExportResizeMode::LongEdge => {
                    format!("Long edge {} px", self.draft.resize_long_edge)
                }
                ExportResizeMode::FitBounds => format!(
                    "Max {}×{} px",
                    self.draft.resize_max_width, self.draft.resize_max_height
                ),
                ExportResizeMode::Percentage => format!("{}%", self.draft.resize_percent),
            }
        };
        format!(
            "{} · {}",
            self.draft.format.summary(self.draft.jpeg_quality),
            size_part
        )
    }
}

/// Handle to an active or recently finished background export session.
pub(crate) struct ExportJobHandle {
    pub(crate) id: u64,
    pub(crate) progress: Arc<Mutex<ExportJobState>>,
    pub(crate) cancelled: Arc<AtomicBool>,
}

impl ExportJobHandle {
    pub(crate) fn snapshot(&self) -> ExportJobState {
        self.progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.snapshot().status == ExportStatus::Running
    }
}

impl PictureBrowser {
    /// Returns the paths currently selected in the grid, in grid order.
    pub(crate) fn selected_grid_paths(&self) -> Vec<PathBuf> {
        let MainView::Dir(_, selection) = &self.main_view else {
            return Vec::new();
        };
        let images = self.selected_images();
        selection
            .indices
            .iter()
            .filter_map(|&idx| images.get(idx).cloned())
            .collect()
    }

    /// Human-readable scope label for exporting every image currently in the
    /// grid (album, selection viewer, recursive view, or person grid).
    pub(crate) fn grid_all_export_scope_label(&self) -> String {
        let count = self.selected_images().len();
        let noun = if count == 1 { "photo" } else { "photos" };
        if let Some(VirtualGrid::Person { name, .. }) = &self.person_grid {
            return format!("All {count} {noun} of {name}");
        }
        if let Some(sel_name) = self.viewer_selection_name() {
            if self.recursive_grid.is_some() {
                return format!("All {count} {noun} in selection “{sel_name}” (recursive)");
            }
            return format!("All {count} {noun} in selection “{sel_name}”");
        }
        if self.recursive_grid.is_some() {
            let folder = path_display_name(&self.model.node(self.selected).path);
            return format!("All {count} {noun} in “{folder}” (recursive)");
        }
        let folder = path_display_name(&self.model.node(self.selected).path);
        format!("All {count} {noun} in “{folder}”")
    }

    /// Action handler for `File > Export…` (`Cmd/Ctrl+Shift+E`). Exports the
    /// active image (in single-image view), the current multi-selection (in the
    /// grid), or all visible grid images when none are selected.
    pub(crate) fn trigger_export_action(
        &mut self,
        _: &ExportPhotos,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_overlay() || self.directory_view_mode != DirectoryViewMode::Grid {
            return;
        }
        self.show_file_menu = false;
        match &self.main_view {
            MainView::Image(view) => {
                let path = view.path.clone();
                let scope = path_display_name(&path);
                self.open_export_dialog(vec![path], scope, window, cx);
            }
            MainView::Dir(_, _) => {
                let selected = self.selected_grid_paths();
                if !selected.is_empty() {
                    let count = selected.len();
                    let scope = if count == 1 {
                        path_display_name(&selected[0])
                    } else {
                        format!("{count} selected photos")
                    };
                    self.open_export_dialog(selected, scope, window, cx);
                } else {
                    let all = self.selected_images().to_vec();
                    if !all.is_empty() {
                        let scope = self.grid_all_export_scope_label();
                        self.open_export_dialog(all, scope, window, cx);
                    }
                }
            }
        }
    }

    /// Opens the modal export configuration dialog for `paths`.
    pub(crate) fn open_export_dialog(
        &mut self,
        paths: Vec<PathBuf>,
        scope_label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_context_menu = None;
        self.selection_context_menu = None;
        self.selections_menu_open = false;
        self.show_file_menu = false;
        self.show_view_menu = false;
        if paths.is_empty() {
            return;
        }
        let sources: Vec<(PathBuf, Option<SystemTime>)> = paths
            .into_iter()
            .map(|path| {
                let time = self.capture_time_for(&path);
                (path, time)
            })
            .collect();
        self.export_dialog = Some(ExportDialogState::new(
            sources,
            scope_label,
            self.settings.export.clone(),
        ));
        self.export_dialog_focus.focus(window);
        cx.notify();
    }

    pub(crate) fn dismiss_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.export_dialog = None;
        window.focus(&self.main_focus);
        cx.notify();
    }

    pub(crate) fn choose_export_destination(&mut self, cx: &mut Context<Self>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose export folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let path = match selection.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            if let Some(path) = path {
                this.update(cx, |this, cx| {
                    if let Some(dialog) = &mut this.export_dialog {
                        dialog
                            .destination_input
                            .set_text(path.to_string_lossy().into_owned());
                        dialog.draft.destination = Some(path);
                        dialog.error = None;
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn export_dialog_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.dismiss_export_dialog(window, cx);
                return;
            }
            "enter" => {
                self.submit_export_dialog(window, cx);
                return;
            }
            "tab" => {
                if let Some(dialog) = &mut self.export_dialog {
                    let fields = dialog.visible_fields();
                    if !fields.is_empty() {
                        let reverse = event.keystroke.modifiers.shift;
                        let next = match dialog
                            .active_field
                            .and_then(|active| fields.iter().position(|&f| f == active))
                        {
                            Some(idx) if reverse => {
                                if idx == 0 {
                                    fields.len() - 1
                                } else {
                                    idx - 1
                                }
                            }
                            Some(idx) => (idx + 1) % fields.len(),
                            None if reverse => fields.len() - 1,
                            None => 0,
                        };
                        dialog.active_field = Some(fields[next]);
                        cx.notify();
                    }
                }
                return;
            }
            _ => {}
        }

        let Some(active) = self.export_dialog.as_ref().and_then(|d| d.active_field) else {
            return;
        };
        let clipboard_read = cx.read_from_clipboard().and_then(|item| item.text());
        let mut clipboard_written: Option<String> = None;
        let outcome = if let Some(dialog) = &mut self.export_dialog {
            let outcome = dialog.field_mut(active).handle_key_down(
                event,
                || clipboard_read,
                |copied| clipboard_written = Some(copied),
            );
            if outcome == ui::TextFieldKeyOutcome::Changed {
                dialog.sync_for_preview();
                dialog.error = None;
            }
            outcome
        } else {
            ui::TextFieldKeyOutcome::Ignored
        };
        if let Some(copied) = clipboard_written {
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
        }
        if outcome != ui::TextFieldKeyOutcome::Ignored {
            cx.notify();
        }
    }

    pub(crate) fn submit_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.export_dialog else {
            return;
        };
        if let Err(message) = dialog.sync_inputs_into_draft() {
            dialog.error = Some(message);
            cx.notify();
            return;
        }
        let settings = dialog.draft.clone();
        let sources = dialog.sources.clone();
        let scope_label = dialog.scope_label.clone();

        // Remember last export settings both in memory and in settings.json.
        self.settings.export = settings.clone();
        if let Err(error) = config::save(&self.settings_path, &self.settings) {
            eprintln!("cannot save export settings: {error:#}");
        }

        self.dismiss_export_dialog(window, cx);
        self.start_export_job(sources, scope_label, settings, cx);
    }

    pub(crate) fn start_export_job(
        &mut self,
        sources: Vec<(PathBuf, Option<SystemTime>)>,
        scope_label: String,
        settings: ExportSettings,
        cx: &mut Context<Self>,
    ) {
        let Some(destination) = settings.destination.clone() else {
            return;
        };
        let items: Vec<ExportJobItem> = sources
            .into_iter()
            .map(|(path, capture_time)| {
                let recipe = settings
                    .apply_develop_edits
                    .then(|| self.recipes.as_ref()?.get(&path))
                    .flatten()
                    .map(|entry| entry.recipe.clone());
                let render_identity = if let Some(entry) = settings
                    .apply_develop_edits
                    .then(|| self.recipes.as_ref()?.get(&path))
                    .flatten()
                {
                    rendering::RenderIdentity {
                        mode: rendering::RenderMode::Developed,
                        recipe_digest: entry.digest,
                        renderer_model: catalog::RENDERER_MODEL_VERSION,
                    }
                } else {
                    rendering::RenderIdentity::default()
                };
                ExportJobItem {
                    path,
                    capture_time,
                    render_identity,
                    recipe,
                }
            })
            .collect();

        self.next_export_job_id = self.next_export_job_id.wrapping_add(1).max(1);
        let id = self.next_export_job_id;
        let state = ExportJobState::new(id, scope_label, destination, &settings, items.len());
        let progress = Arc::new(Mutex::new(state));
        let cancelled = Arc::new(AtomicBool::new(false));
        self.export_jobs.insert(
            0,
            ExportJobHandle {
                id,
                progress: Arc::clone(&progress),
                cancelled: Arc::clone(&cancelled),
            },
        );
        // Keep the activity history bounded to recent sessions while never
        // dropping running exports.
        if self.export_jobs.len() > 20 {
            while self.export_jobs.len() > 20 {
                if let Some(pos) = self.export_jobs.iter().rposition(|job| !job.is_running()) {
                    self.export_jobs.remove(pos);
                } else {
                    break;
                }
            }
        }

        let pipeline = self.render_pipeline.pipeline.clone();
        let background = cx.background_executor().clone();
        let job_progress = Arc::clone(&progress);
        let job_cancelled = Arc::clone(&cancelled);
        let task = background.spawn(async move {
            export::run_export_session(
                &pipeline,
                &items,
                &settings,
                &job_progress,
                &job_cancelled,
                || {},
            );
        });
        cx.spawn(async move |this, cx| {
            task.await;
            this.update(cx, |this, cx| {
                if let Some(job) = this.export_jobs.iter().find(|job| job.id == id) {
                    let snapshot = job.snapshot();
                    this.settings_status = Some(snapshot.completion_banner());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.schedule_scheduler_refresh(cx);
        cx.notify();
    }

    pub(crate) fn cancel_export_job(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(job) = self.export_jobs.iter().find(|job| job.id == id) {
            job.cancelled.store(true, Ordering::Release);
            cx.notify();
        }
    }

    pub(crate) fn dismiss_export_job(&mut self, id: u64, cx: &mut Context<Self>) {
        self.export_jobs
            .retain(|job| job.id != id || job.is_running());
        cx.notify();
    }

    pub(crate) fn running_export_count(&self) -> usize {
        self.export_jobs
            .iter()
            .filter(|job| job.is_running())
            .count()
    }

    /// Aggregated progress across all active export sessions for the status
    /// bar: `(completed, total, primary_label)`.
    pub(crate) fn active_export_status(&self) -> Option<(usize, usize, String)> {
        let mut running: Vec<ExportJobState> = self
            .export_jobs
            .iter()
            .map(ExportJobHandle::snapshot)
            .filter(|s| s.status == ExportStatus::Running)
            .collect();
        if running.is_empty() {
            return None;
        }
        let completed: usize = running.iter().map(|s| s.completed).sum();
        let total: usize = running.iter().map(|s| s.total).sum();
        let label = if running.len() == 1 {
            running.remove(0).status_bar_label()
        } else {
            let current = running.iter().find_map(|s| s.current_file.as_deref());
            match current {
                Some(file) => format!(
                    "Exporting ({} sessions)… {completed}/{total} photos · {file}",
                    running.len()
                ),
                None => format!(
                    "Exporting ({} sessions)… {completed}/{total} photos",
                    running.len()
                ),
            }
        };
        Some((completed, total, label))
    }

    pub(crate) fn render_export_dialog(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.export_dialog.as_ref()?;
        let dialog_focused = self.export_dialog_focus.is_focused(window);
        let is_focused =
            |field: ExportInputField| dialog_focused && dialog.active_field == Some(field);
        let count = dialog.sources.len();
        let title = if count == 1 {
            "Export 1 photo".to_owned()
        } else {
            format!("Export {count} photos")
        };
        let submit_label = if count == 1 {
            "Export photo".to_owned()
        } else {
            format!("Export {count} photos")
        };

        let previews = export::preview_filenames(&dialog.draft, &dialog.sources, 3);
        let preview_line = if previews.is_empty() {
            "—".to_owned()
        } else if count > previews.len() {
            format!(
                "{}  (+{} more)",
                previews.join(", "),
                count - previews.len()
            )
        } else {
            previews.join(", ")
        };

        let make_focusable_input = |id: &'static str,
                                    field: ExportInputField,
                                    state: &ui::TextFieldState,
                                    placeholder: &'static str,
                                    cx: &mut Context<Self>| {
            ui::text_input(id, state, placeholder, is_focused(field), false).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if let Some(dialog) = &mut this.export_dialog {
                        dialog.active_field = Some(field);
                    }
                    window.focus(&this.export_dialog_focus);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
        };

        // Section 1: Destination
        let destination_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::section_heading("DESTINATION"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        make_focusable_input(
                            "export-destination-input",
                            ExportInputField::Destination,
                            &dialog.destination_input,
                            "/path/to/export/folder",
                            cx,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(
                        ui::button(
                            "export-browse-destination",
                            "Browse…",
                            ui::ButtonVariant::Default,
                        )
                        .h(px(34.0))
                        .flex()
                        .items_center()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.choose_export_destination(cx);
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(ui::TEXT))
                            .child("Existing files"),
                    )
                    .child({
                        let mut track = ui::segmented_track("export-conflict-policy");
                        for policy in ExportConflictPolicy::ALL {
                            let id = match policy {
                                ExportConflictPolicy::AutoRename => "export-conflict-auto-rename",
                                ExportConflictPolicy::Overwrite => "export-conflict-overwrite",
                                ExportConflictPolicy::Skip => "export-conflict-skip",
                            };
                            track = track.child(
                                ui::segmented_option(
                                    id,
                                    policy.label(),
                                    dialog.draft.conflict_policy == policy,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(dialog) = &mut this.export_dialog {
                                            dialog.draft.conflict_policy = policy;
                                            dialog.error = None;
                                        }
                                        cx.notify();
                                    },
                                )),
                            );
                        }
                        track
                    }),
            );

        // Section 2: File Naming
        let mut naming_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::section_heading("FILE NAMING"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().text_sm().text_color(rgb(ui::TEXT)).child("Rule"))
                    .child({
                        let mut track = ui::segmented_track("export-naming-rule");
                        for rule in ExportNamingRule::ALL {
                            let id = match rule {
                                ExportNamingRule::Original => "export-naming-original",
                                ExportNamingRule::Sequence => "export-naming-sequence",
                                ExportNamingRule::Template => "export-naming-template",
                            };
                            track = track.child(
                                ui::segmented_option(
                                    id,
                                    rule.label(),
                                    dialog.draft.naming_rule == rule,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(dialog) = &mut this.export_dialog {
                                            dialog.draft.naming_rule = rule;
                                            dialog.error = None;
                                        }
                                        cx.notify();
                                    },
                                )),
                            );
                        }
                        track
                    }),
            );

        match dialog.draft.naming_rule {
            ExportNamingRule::Original => {}
            ExportNamingRule::Sequence => {
                naming_section = naming_section.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(ui::TEXT_DIM))
                                        .child("Prefix"),
                                )
                                .child(make_focusable_input(
                                    "export-sequence-prefix-input",
                                    ExportInputField::SequencePrefix,
                                    &dialog.sequence_prefix_input,
                                    "photo",
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .w(px(110.0))
                                .flex_none()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(ui::TEXT_DIM))
                                        .child("Start number"),
                                )
                                .child(make_focusable_input(
                                    "export-sequence-start-input",
                                    ExportInputField::SequenceStart,
                                    &dialog.sequence_start_input,
                                    "1",
                                    cx,
                                )),
                        ),
                );
            }
            ExportNamingRule::Template => {
                let tokens: &[(&'static str, &'static str)] = &[
                    ("export-token-name", "{name}"),
                    ("export-token-index", "{index}"),
                    ("export-token-index4", "{index:04}"),
                    ("export-token-date", "{date}"),
                    ("export-token-album", "{album}"),
                ];
                let mut token_row = div().flex().items_center().flex_wrap().gap_1();
                token_row = token_row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(ui::TEXT_DIM))
                        .mr_1()
                        .child("Insert:"),
                );
                for &(btn_id, token) in tokens {
                    token_row = token_row.child(
                        div()
                            .id(btn_id)
                            .debug_selector(move || format!("#{btn_id}"))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(ui::DEFAULT_SURFACE))
                            .border_1()
                            .border_color(rgb(ui::BORDER_STRONG))
                            .hover(|s| s.bg(rgb(ui::DEFAULT_HOVER)))
                            .text_xs()
                            .text_color(rgb(ui::ACCENT_TEXT))
                            .cursor_pointer()
                            .child(token)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(dialog) = &mut this.export_dialog {
                                    dialog.naming_template_input.replace_selection(token);
                                    dialog.sync_for_preview();
                                    dialog.active_field = Some(ExportInputField::NamingTemplate);
                                    dialog.error = None;
                                }
                                window.focus(&this.export_dialog_focus);
                                cx.notify();
                            })),
                    );
                }

                naming_section = naming_section
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(ui::TEXT_DIM))
                                            .child("Template"),
                                    )
                                    .child(make_focusable_input(
                                        "export-naming-template-input",
                                        ExportInputField::NamingTemplate,
                                        &dialog.naming_template_input,
                                        "{date}_{name}",
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(110.0))
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(ui::TEXT_DIM))
                                            .child("Start number"),
                                    )
                                    .child(make_focusable_input(
                                        "export-sequence-start-input",
                                        ExportInputField::SequenceStart,
                                        &dialog.sequence_start_input,
                                        "1",
                                        cx,
                                    )),
                            ),
                    )
                    .child(token_row);
            }
        }

        naming_section = naming_section.child(
            div()
                .id("export-filename-preview")
                .debug_selector(|| "#export-filename-preview".to_owned())
                .px_3()
                .py_2()
                .rounded_sm()
                .bg(rgb(ui::PANEL_SUNK))
                .border_1()
                .border_color(rgb(ui::BORDER_STRONG))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui::TEXT_DIM))
                        .child("Preview"),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(ui::TEXT))
                        .child(preview_line),
                ),
        );

        // Section 3: Format & Quality
        let mut format_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::section_heading("FORMAT & QUALITY"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().text_sm().text_color(rgb(ui::TEXT)).child("Format"))
                    .child({
                        let mut track = ui::segmented_track("export-format");
                        for format in ExportFormat::ALL {
                            let id = match format {
                                ExportFormat::Jpeg => "export-format-jpeg",
                                ExportFormat::Png => "export-format-png",
                                ExportFormat::Webp => "export-format-webp",
                                ExportFormat::Tiff => "export-format-tiff",
                            };
                            track = track.child(
                                ui::segmented_option(
                                    id,
                                    format.label(),
                                    dialog.draft.format == format,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(dialog) = &mut this.export_dialog {
                                            dialog.draft.format = format;
                                            dialog.error = None;
                                        }
                                        cx.notify();
                                    },
                                )),
                            );
                        }
                        track
                    }),
            );

        if dialog.draft.format.supports_quality() {
            let quality_presets: &[(&'static str, u8)] = &[
                ("export-quality-75", 75),
                ("export-quality-85", 85),
                ("export-quality-90", 90),
                ("export-quality-95", 95),
                ("export-quality-100", 100),
            ];
            let mut presets_row = div().flex().items_center().gap_1();
            for &(preset_id, preset_val) in quality_presets {
                let selected = dialog.draft.jpeg_quality == preset_val;
                presets_row = presets_row.child(
                    div()
                        .id(preset_id)
                        .debug_selector(move || format!("#{preset_id}"))
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_xs()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(if selected {
                            ui::ACCENT_BORDER
                        } else {
                            ui::BORDER_STRONG
                        }))
                        .bg(rgb(if selected {
                            ui::ACCENT_SURFACE
                        } else {
                            ui::DEFAULT_SURFACE
                        }))
                        .text_color(rgb(if selected {
                            ui::TEXT_EMPHASIS
                        } else {
                            ui::TEXT_DIM
                        }))
                        .hover(|s| s.bg(rgb(ui::DEFAULT_HOVER)))
                        .child(format!("{preset_val}%"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(dialog) = &mut this.export_dialog {
                                dialog.draft.jpeg_quality = preset_val;
                                dialog.jpeg_quality_input.set_text(preset_val.to_string());
                                dialog.error = None;
                            }
                            cx.notify();
                        })),
                );
            }
            format_section = format_section.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().text_sm().text_color(rgb(ui::TEXT)).child("Quality"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(presets_row)
                            .child(
                                make_focusable_input(
                                    "export-jpeg-quality-input",
                                    ExportInputField::JpegQuality,
                                    &dialog.jpeg_quality_input,
                                    "90",
                                    cx,
                                )
                                .w(px(62.0)),
                            )
                            .child(div().text_xs().text_color(rgb(ui::TEXT_DIM)).child("%")),
                    ),
            );
        } else {
            format_section = format_section.child(
                div()
                    .text_xs()
                    .text_color(rgb(ui::TEXT_DIM))
                    .child("Lossless compression — full image detail preserved."),
            );
        }

        format_section = format_section.child(
            div().pt_1().child(
                ui::checkbox(
                    "export-apply-develop",
                    "Apply develop edits (uncheck for original baseline)",
                    dialog.draft.apply_develop_edits,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(dialog) = &mut this.export_dialog {
                        dialog.draft.apply_develop_edits = !dialog.draft.apply_develop_edits;
                    }
                    cx.notify();
                })),
            ),
        );

        // Section 4: Resize
        let mut resize_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::section_heading("RESIZE"))
            .child(
                ui::checkbox(
                    "export-resize-enabled",
                    "Resize exported photos",
                    dialog.draft.resize_enabled,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(dialog) = &mut this.export_dialog {
                        dialog.draft.resize_enabled = !dialog.draft.resize_enabled;
                        dialog.error = None;
                    }
                    cx.notify();
                })),
            );

        if dialog.draft.resize_enabled {
            let mut mode_track = ui::segmented_track("export-resize-mode");
            for mode in ExportResizeMode::ALL {
                let id = match mode {
                    ExportResizeMode::LongEdge => "export-resize-mode-long-edge",
                    ExportResizeMode::FitBounds => "export-resize-mode-fit-bounds",
                    ExportResizeMode::Percentage => "export-resize-mode-percentage",
                };
                mode_track = mode_track.child(
                    ui::segmented_option(id, mode.label(), dialog.draft.resize_mode == mode)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(dialog) = &mut this.export_dialog {
                                dialog.draft.resize_mode = mode;
                                dialog.error = None;
                            }
                            cx.notify();
                        })),
                );
            }

            let dimension_row = match dialog.draft.resize_mode {
                ExportResizeMode::LongEdge => div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(ui::TEXT))
                            .child("Max long edge"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                make_focusable_input(
                                    "export-resize-long-edge-input",
                                    ExportInputField::ResizeLongEdge,
                                    &dialog.long_edge_input,
                                    "2048",
                                    cx,
                                )
                                .w(px(110.0)),
                            )
                            .child(div().text_xs().text_color(rgb(ui::TEXT_DIM)).child("px")),
                    ),
                ExportResizeMode::FitBounds => div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(ui::TEXT))
                            .child("Fit within"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                make_focusable_input(
                                    "export-resize-width-input",
                                    ExportInputField::ResizeMaxWidth,
                                    &dialog.max_width_input,
                                    "1920",
                                    cx,
                                )
                                .w(px(96.0)),
                            )
                            .child(div().text_sm().text_color(rgb(ui::TEXT_DIM)).child("×"))
                            .child(
                                make_focusable_input(
                                    "export-resize-height-input",
                                    ExportInputField::ResizeMaxHeight,
                                    &dialog.max_height_input,
                                    "1080",
                                    cx,
                                )
                                .w(px(96.0)),
                            )
                            .child(div().text_xs().text_color(rgb(ui::TEXT_DIM)).child("px")),
                    ),
                ExportResizeMode::Percentage => div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().text_sm().text_color(rgb(ui::TEXT)).child("Scale"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                make_focusable_input(
                                    "export-resize-percent-input",
                                    ExportInputField::ResizePercent,
                                    &dialog.percent_input,
                                    "50",
                                    cx,
                                )
                                .w(px(90.0)),
                            )
                            .child(div().text_xs().text_color(rgb(ui::TEXT_DIM)).child("%")),
                    ),
            };

            resize_section = resize_section
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(div().text_sm().text_color(rgb(ui::TEXT)).child("Mode"))
                        .child(mode_track),
                )
                .child(dimension_row)
                .child(
                    ui::checkbox(
                        "export-dont-enlarge",
                        "Don’t enlarge smaller images",
                        dialog.draft.dont_enlarge,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(dialog) = &mut this.export_dialog {
                            dialog.draft.dont_enlarge = !dialog.draft.dont_enlarge;
                        }
                        cx.notify();
                    })),
                );
        }

        let body_scroll = div()
            .id("export-dialog-body")
            .debug_selector(|| "#export-dialog-body".to_owned())
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.export_dialog_scroll)
            .px_5()
            .py_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(destination_section)
            .child(div().h(px(1.0)).w_full().bg(rgb(ui::ROW_DIVIDER)))
            .child(naming_section)
            .child(div().h(px(1.0)).w_full().bg(rgb(ui::ROW_DIVIDER)))
            .child(format_section)
            .child(div().h(px(1.0)).w_full().bg(rgb(ui::ROW_DIVIDER)))
            .child(resize_section);

        let card = ui::dialog_card("export-dialog-card", 600.0)
            .max_h(px(780.0))
            .min_h_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if let Some(dialog) = &mut this.export_dialog {
                        dialog.active_field = None;
                    }
                    window.focus(&this.export_dialog_focus);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            // Header
            .child(
                div()
                    .flex_none()
                    .px_5()
                    .pt_4()
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(ui::ROW_DIVIDER))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::dialog_title(title))
                    .child(ui::dialog_subtitle(dialog.scope_label.clone())),
            )
            // Scrollable form body with visible draggable scrollbar
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(body_scroll)
                    .child(self.render_scroll_handle_scrollbar(
                        "export-dialog-scrollbar",
                        self.export_dialog_scroll.clone(),
                        ScrollbarTarget::ExportDialog,
                        cx,
                    )),
            )
            // Inline validation error (if any)
            .when_some(dialog.error.clone(), |card, error| {
                card.child(
                    div()
                        .flex_none()
                        .px_5()
                        .pb_3()
                        .child(ui::inline_error(error)),
                )
            })
            // Footer
            .child(
                div()
                    .flex_none()
                    .px_5()
                    .py_3()
                    .border_t_1()
                    .border_color(rgb(ui::ROW_DIVIDER))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(ui::TEXT_DIM))
                            .child(dialog.footer_summary()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                ui::button(
                                    "export-dialog-cancel",
                                    "Cancel",
                                    ui::ButtonVariant::Default,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.dismiss_export_dialog(window, cx);
                                    },
                                )),
                            )
                            .child(
                                ui::button(
                                    "export-dialog-submit",
                                    submit_label,
                                    ui::ButtonVariant::Primary,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.submit_export_dialog(window, cx);
                                    },
                                )),
                            ),
                    ),
            );

        Some(
            ui::dialog_backdrop("export-dialog-backdrop")
                .track_focus(&self.export_dialog_focus)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    this.export_dialog_key_down(event, window, cx);
                    cx.stop_propagation();
                }))
                .child(card)
                .into_any_element(),
        )
    }
}
