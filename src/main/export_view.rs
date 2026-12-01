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

use gpui::{AnyElement, Context, Entity, KeyDownEvent, PathPromptOptions, Window};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};

use super::*;
use rekesz::export::{
    self, ExportConflictPolicy, ExportFormat, ExportJobItem, ExportJobState, ExportNamingRule,
    ExportResizeMode, ExportSettings, ExportStatus,
};

/// Active modal export dialog state backed by `gpui-kit` `InputState`s and a
/// `SliderState` for JPEG quality.
pub(crate) struct ExportDialogState {
    pub(crate) sources: Vec<(PathBuf, Option<SystemTime>)>,
    pub(crate) scope_label: String,
    pub(crate) draft: ExportSettings,
    pub(crate) destination_input: Entity<InputState>,
    pub(crate) sequence_prefix_input: Entity<InputState>,
    pub(crate) naming_template_input: Entity<InputState>,
    pub(crate) sequence_start_input: Entity<InputState>,
    pub(crate) jpeg_quality_input: Entity<InputState>,
    pub(crate) jpeg_quality_slider: Entity<SliderState>,
    pub(crate) long_edge_input: Entity<InputState>,
    pub(crate) max_width_input: Entity<InputState>,
    pub(crate) max_height_input: Entity<InputState>,
    pub(crate) percent_input: Entity<InputState>,
    pub(crate) error: Option<String>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl ExportDialogState {
    pub(crate) fn new(
        sources: Vec<(PathBuf, Option<SystemTime>)>,
        scope_label: String,
        mut settings: ExportSettings,
        window: &mut Window,
        cx: &mut Context<PictureBrowser>,
    ) -> Self {
        settings.normalize();
        let destination = settings.destination.clone().unwrap_or_else(|| {
            ExportSettings::fallback_destination(sources.first().map(|(p, _)| p.as_path()))
        });
        settings.destination = Some(destination.clone());

        let destination_input = ui::new_input_state(
            window,
            cx,
            "/path/to/export/folder",
            destination.to_string_lossy().into_owned(),
            false,
        );
        let sequence_prefix_input =
            ui::new_input_state(window, cx, "photo", settings.sequence_prefix.clone(), false);
        let naming_template_input = ui::new_input_state(
            window,
            cx,
            "{date}_{name}",
            settings.naming_template.clone(),
            false,
        );
        let sequence_start_input =
            ui::new_input_state(window, cx, "1", settings.sequence_start.to_string(), false);
        let jpeg_quality_input =
            ui::new_input_state(window, cx, "90", settings.jpeg_quality.to_string(), false);
        let jpeg_quality_slider = cx.new(|_| {
            SliderState::new()
                .min(1.0)
                .max(100.0)
                .step(1.0)
                .default_value(f32::from(settings.jpeg_quality))
        });
        let long_edge_input = ui::new_input_state(
            window,
            cx,
            "2048",
            settings.resize_long_edge.to_string(),
            false,
        );
        let max_width_input = ui::new_input_state(
            window,
            cx,
            "1920",
            settings.resize_max_width.to_string(),
            false,
        );
        let max_height_input = ui::new_input_state(
            window,
            cx,
            "1080",
            settings.resize_max_height.to_string(),
            false,
        );
        let percent_input =
            ui::new_input_state(window, cx, "50", settings.resize_percent.to_string(), false);

        let mut subscriptions = Vec::new();
        for input in [
            &destination_input,
            &sequence_prefix_input,
            &naming_template_input,
            &sequence_start_input,
            &jpeg_quality_input,
            &long_edge_input,
            &max_width_input,
            &max_height_input,
            &percent_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        if let Some(dialog) = this.export_dialog.as_mut() {
                            dialog.error = None;
                        }
                        this.sync_export_dialog_preview(window, cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.submit_export_dialog(window, cx);
                    }
                    _ => {}
                },
            ));
        }
        subscriptions.push(cx.subscribe_in(
            &jpeg_quality_slider,
            window,
            |this, _, event: &SliderEvent, window, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                let quality = value.start().round().clamp(1.0, 100.0) as u8;
                let input = this
                    .export_dialog
                    .as_ref()
                    .map(|dialog| dialog.jpeg_quality_input.clone());
                if let Some(dialog) = &mut this.export_dialog {
                    dialog.draft.jpeg_quality = quality;
                    dialog.error = None;
                }
                if let Some(input) = input {
                    input.update(cx, |state, cx| {
                        state.set_value(quality.to_string(), window, cx);
                    });
                }
                cx.notify();
            },
        ));

        Self {
            sources,
            scope_label,
            destination_input,
            sequence_prefix_input,
            naming_template_input,
            sequence_start_input,
            jpeg_quality_input,
            jpeg_quality_slider,
            long_edge_input,
            max_width_input,
            max_height_input,
            percent_input,
            draft: settings,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    /// Synchronizes parsed text-input values into `self.draft` (for live
    /// preview) and returns a validation error if any visible numeric input is
    /// unparseable or out of range.
    pub(crate) fn sync_inputs_into_draft(&mut self, cx: &App) -> Result<(), String> {
        let dest_val = self.destination_input.read(cx).value();
        let dest_trimmed = dest_val.trim();
        self.draft.destination = if dest_trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(dest_trimmed))
        };
        self.draft.sequence_prefix = self.sequence_prefix_input.read(cx).value().to_string();
        self.draft.naming_template = self.naming_template_input.read(cx).value().to_string();

        if matches!(
            self.draft.naming_rule,
            ExportNamingRule::Sequence | ExportNamingRule::Template
        ) {
            self.draft.sequence_start = self
                .sequence_start_input
                .read(cx)
                .value()
                .trim()
                .parse::<u32>()
                .map_err(|_| "Start number must be a whole number.".to_owned())?;
        }
        if self.draft.format.supports_quality() {
            let quality = self
                .jpeg_quality_input
                .read(cx)
                .value()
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
                        .read(cx)
                        .value()
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| "Long edge must be a whole number of pixels.".to_owned())?;
                }
                ExportResizeMode::FitBounds => {
                    self.draft.resize_max_width = self
                        .max_width_input
                        .read(cx)
                        .value()
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| "Max width must be a whole number of pixels.".to_owned())?;
                    self.draft.resize_max_height = self
                        .max_height_input
                        .read(cx)
                        .value()
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| "Max height must be a whole number of pixels.".to_owned())?;
                }
                ExportResizeMode::Percentage => {
                    self.draft.resize_percent = self
                        .percent_input
                        .read(cx)
                        .value()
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
    fn sync_for_preview(&mut self, cx: &App) -> Option<u8> {
        let dest_val = self.destination_input.read(cx).value();
        let dest_trimmed = dest_val.trim();
        self.draft.destination = if dest_trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(dest_trimmed))
        };
        self.draft.sequence_prefix = self.sequence_prefix_input.read(cx).value().to_string();
        self.draft.naming_template = self.naming_template_input.read(cx).value().to_string();
        if let Ok(start) = self
            .sequence_start_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
        {
            self.draft.sequence_start = start;
        }
        let mut updated_quality = None;
        if let Ok(q) = self
            .jpeg_quality_input
            .read(cx)
            .value()
            .trim()
            .parse::<u8>()
            && (1..=100).contains(&q)
        {
            if self.draft.jpeg_quality != q {
                updated_quality = Some(q);
            }
            self.draft.jpeg_quality = q;
        }
        if let Ok(v) = self.long_edge_input.read(cx).value().trim().parse::<u32>()
            && v > 0
        {
            self.draft.resize_long_edge = v;
        }
        if let Ok(v) = self.max_width_input.read(cx).value().trim().parse::<u32>()
            && v > 0
        {
            self.draft.resize_max_width = v;
        }
        if let Ok(v) = self.max_height_input.read(cx).value().trim().parse::<u32>()
            && v > 0
        {
            self.draft.resize_max_height = v;
        }
        if let Ok(v) = self.percent_input.read(cx).value().trim().parse::<u16>()
            && v > 0
        {
            self.draft.resize_percent = v;
        }
        updated_quality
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

/// Export session queued behind an already-running export so multiple sessions
/// execute sequentially rather than contending on `UserBatch` permits.
pub(crate) struct QueuedExportJob {
    pub(crate) id: u64,
    pub(crate) items: Vec<ExportJobItem>,
    pub(crate) settings: ExportSettings,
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
        matches!(
            self.snapshot().status,
            ExportStatus::Queued | ExportStatus::Running
        )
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
            window,
            cx,
        ));
        self.export_dialog_focus.focus(window, cx);
        cx.notify();
    }

    fn sync_export_dialog_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (slider, updated_quality) = {
            let Some(dialog) = self.export_dialog.as_mut() else {
                return;
            };
            let q = dialog.sync_for_preview(cx);
            (dialog.jpeg_quality_slider.clone(), q)
        };
        if let Some(q) = updated_quality {
            slider.update(cx, |state, cx| {
                state.set_value(f32::from(q), window, cx);
            });
        }
    }

    pub(crate) fn dismiss_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.export_dialog = None;
        window.focus(&self.main_focus, cx);
        cx.notify();
    }

    pub(crate) fn choose_export_destination(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose export folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match selection.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            if let Some(path) = path {
                this.update_in(cx, |this, window, cx| {
                    let input = this
                        .export_dialog
                        .as_ref()
                        .map(|dialog| dialog.destination_input.clone());
                    if let Some(dialog) = &mut this.export_dialog {
                        dialog.draft.destination = Some(path.clone());
                        dialog.error = None;
                    }
                    if let Some(input) = input {
                        input.update(cx, |state, cx| {
                            state.set_value(path.to_string_lossy().into_owned(), window, cx);
                        });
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
            }
            "enter" => {
                self.submit_export_dialog(window, cx);
            }
            _ => {}
        }
    }

    pub(crate) fn submit_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = {
            let Some(dialog) = &mut self.export_dialog else {
                return;
            };
            dialog.sync_inputs_into_draft(cx)
        };
        if let Err(message) = result {
            if let Some(dialog) = &mut self.export_dialog {
                dialog.error = Some(message);
            }
            cx.notify();
            return;
        }
        let Some(dialog) = &self.export_dialog else {
            return;
        };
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
        let mut state = ExportJobState::new(id, scope_label, destination, &settings, items.len());
        if self.export_running {
            state.status = ExportStatus::Queued;
        }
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
        // dropping running or queued exports.
        if self.export_jobs.len() > 20 {
            while self.export_jobs.len() > 20 {
                if let Some(pos) = self.export_jobs.iter().rposition(|job| !job.is_running()) {
                    self.export_jobs.remove(pos);
                } else {
                    break;
                }
            }
        }

        let job = QueuedExportJob {
            id,
            items,
            settings,
            progress,
            cancelled,
        };
        if self.export_running {
            self.queued_export_jobs.push_back(job);
        } else {
            self.spawn_export_session(job, cx);
        }
        self.schedule_scheduler_refresh(cx);
        cx.notify();
    }

    fn spawn_export_session(&mut self, job: QueuedExportJob, cx: &mut Context<Self>) {
        self.export_running = true;
        if let Ok(mut state) = job.progress.lock() {
            state.status = ExportStatus::Running;
        }
        let id = job.id;
        let items = job.items;
        let settings = job.settings;
        let job_progress = job.progress;
        let job_cancelled = job.cancelled;
        let pipeline = self.render_pipeline.pipeline.clone();
        let background = cx.background_executor().clone();
        let task = background.spawn(async move {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                export::run_export_session(
                    &pipeline,
                    &items,
                    &settings,
                    &job_progress,
                    &job_cancelled,
                    || {},
                );
            }));
            if outcome.is_err() {
                let mut state = job_progress
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.current_file = None;
                state.failed = state.failed.max(1);
                state.completed = state.total;
                state.status = ExportStatus::Completed;
                state.errors.push(export::ExportFileError {
                    source: PathBuf::new(),
                    message: "Export worker panicked unexpectedly.".to_owned(),
                });
            }
        });
        cx.spawn(async move |this, cx| {
            task.await;
            this.update(cx, |this, cx| {
                this.export_running = false;
                if let Some(job) = this.export_jobs.iter().find(|job| job.id == id) {
                    let snapshot = job.snapshot();
                    this.settings_status = Some(snapshot.completion_banner());
                }
                this.start_next_queued_export(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn start_next_queued_export(&mut self, cx: &mut Context<Self>) {
        if self.export_running {
            return;
        }
        while let Some(next) = self.queued_export_jobs.pop_front() {
            if next.cancelled.load(Ordering::Acquire) {
                if let Ok(mut state) = next.progress.lock() {
                    state.status = ExportStatus::Cancelled;
                }
                continue;
            }
            self.spawn_export_session(next, cx);
            break;
        }
    }

    pub(crate) fn cancel_export_job(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(job) = self.export_jobs.iter().find(|job| job.id == id) {
            job.cancelled.store(true, Ordering::Release);
            if let Some(pos) = self.queued_export_jobs.iter().position(|q| q.id == id) {
                let queued = self.queued_export_jobs.remove(pos).unwrap();
                if let Ok(mut state) = queued.progress.lock() {
                    state.status = ExportStatus::Cancelled;
                }
            } else {
                // Wake any ResourceBroker pool waiters so a running export
                // blocked on permit acquisition observes cancellation immediately.
                let broker = self.render_pipeline.broker();
                broker.notify_pool(scheduler::ResourceKind::Cpu);
                broker.notify_pool(scheduler::ResourceKind::RawDecode);
                broker.notify_pool(scheduler::ResourceKind::DiskIo);
            }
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
            .filter(|job| job.snapshot().status == ExportStatus::Running)
            .count()
    }

    pub(crate) fn queued_export_count(&self) -> usize {
        self.export_jobs
            .iter()
            .filter(|job| job.snapshot().status == ExportStatus::Queued)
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
        let queued_count = self.queued_export_count();
        if running.is_empty() {
            let queued = self
                .export_jobs
                .iter()
                .map(ExportJobHandle::snapshot)
                .find(|s| s.status == ExportStatus::Queued)?;
            return Some((0, queued.total, queued.status_bar_label()));
        }
        let completed: usize = running.iter().map(|s| s.completed).sum();
        let total: usize = running.iter().map(|s| s.total).sum();
        let mut label = if running.len() == 1 {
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
        if queued_count > 0 {
            label.push_str(&format!(" · {queued_count} queued"));
        }
        Some((completed, total, label))
    }

    pub(crate) fn render_export_dialog(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.export_dialog.as_ref()?;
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
                        ui::input_field("export-destination-input", &dialog.destination_input)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        ui::button(
                            "export-browse-destination",
                            "Browse…",
                            ui::ButtonVariant::Default,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.choose_export_destination(window, cx);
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
                                .child(ui::input_field(
                                    "export-sequence-prefix-input",
                                    &dialog.sequence_prefix_input,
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
                                .child(ui::input_field(
                                    "export-sequence-start-input",
                                    &dialog.sequence_start_input,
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
                        ui::button(btn_id, token, ui::ButtonVariant::Default).on_click(
                            cx.listener(move |this, _, window, cx| {
                                let input = this
                                    .export_dialog
                                    .as_ref()
                                    .map(|dialog| dialog.naming_template_input.clone());
                                if let Some(input) = input {
                                    input.update(cx, |state, cx| {
                                        state.insert(token, window, cx);
                                    });
                                    input.read(cx).focus_handle(cx).focus(window, cx);
                                }
                                if let Some(dialog) = &mut this.export_dialog {
                                    dialog.error = None;
                                }
                                this.sync_export_dialog_preview(window, cx);
                                cx.notify();
                            }),
                        ),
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
                                    .child(ui::input_field(
                                        "export-naming-template-input",
                                        &dialog.naming_template_input,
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
                                    .child(ui::input_field(
                                        "export-sequence-start-input",
                                        &dialog.sequence_start_input,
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
            let mut presets_row = ui::segmented_track("export-quality-presets");
            for &(preset_id, preset_val) in quality_presets {
                let selected = dialog.draft.jpeg_quality == preset_val;
                presets_row = presets_row.child(
                    ui::segmented_option(preset_id, format!("{preset_val}%"), selected).on_click(
                        cx.listener(move |this, _, window, cx| {
                            let handles = this.export_dialog.as_ref().map(|dialog| {
                                (
                                    dialog.jpeg_quality_input.clone(),
                                    dialog.jpeg_quality_slider.clone(),
                                )
                            });
                            if let Some(dialog) = &mut this.export_dialog {
                                dialog.draft.jpeg_quality = preset_val;
                                dialog.error = None;
                            }
                            if let Some((input, slider)) = handles {
                                input.update(cx, |s, cx| {
                                    s.set_value(preset_val.to_string(), window, cx);
                                });
                                slider.update(cx, |s, cx| {
                                    s.set_value(f32::from(preset_val), window, cx);
                                });
                            }
                            cx.notify();
                        }),
                    ),
                );
            }
            format_section = format_section
                .child(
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
                                    ui::input_field(
                                        "export-jpeg-quality-input",
                                        &dialog.jpeg_quality_input,
                                    )
                                    .w(px(62.0)),
                                )
                                .child(div().text_xs().text_color(rgb(ui::TEXT_DIM)).child("%")),
                        ),
                )
                .child(
                    div()
                        .id("export-jpeg-quality-slider")
                        .debug_selector(|| "#export-jpeg-quality-slider".to_owned())
                        .w_full()
                        .px_1()
                        .child(
                            Slider::new(&dialog.jpeg_quality_slider)
                                .accessibility_label("JPEG quality"),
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
                                ui::input_field(
                                    "export-resize-long-edge-input",
                                    &dialog.long_edge_input,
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
                                ui::input_field(
                                    "export-resize-width-input",
                                    &dialog.max_width_input,
                                )
                                .w(px(96.0)),
                            )
                            .child(div().text_sm().text_color(rgb(ui::TEXT_DIM)).child("×"))
                            .child(
                                ui::input_field(
                                    "export-resize-height-input",
                                    &dialog.max_height_input,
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
                                ui::input_field(
                                    "export-resize-percent-input",
                                    &dialog.percent_input,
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
                .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                    this.dismiss_export_dialog(window, cx);
                    cx.stop_propagation();
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "escape" | "enter") {
                        this.export_dialog_key_down(event, window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(card)
                .focus_trap("export-dialog-trap", &self.export_dialog_focus)
                .into_any_element(),
        )
    }
}
