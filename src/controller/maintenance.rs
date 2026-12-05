//! Background maintenance coordination, face-inventory progress, activity
//! labels, and work-progress accounting.

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Result;

use crate::{
    catalog,
    config::AppSettings,
    discovery, face_engine,
    rendering::{self, RenderMode, RenderVariant},
    scheduler::{
        self, JobSnapshotStatus, PriorityClass, SchedulerSnapshot, TrackedTaskSnapshot,
        TrackedTaskStatus,
    },
    trace,
};

use super::library::path_display_name;
use super::map::{MapJob, MapJobStatus};

pub const FACE_OS_MEMORY_RESERVE: u64 = 512 * 1024 * 1024;
pub const FACE_INVENTORY_ADMISSION_RANK: i32 = 1_000;
pub const SCHEDULER_REFRESH_INTERVAL: Duration = Duration::from_millis(100);
pub const FULL_IDENTITY_VERIFICATION_INTERVAL: u64 = 1_440;

pub fn admitted_face_workers(available: u64, per_worker: u64, requested: usize) -> usize {
    let reserve = FACE_OS_MEMORY_RESERVE.saturating_add(available / 5);
    let usable = available.saturating_sub(reserve);
    usize::try_from(usable / per_worker.max(1))
        .unwrap_or(usize::MAX)
        .min(requested)
}

pub struct AtomicFlagGuard(pub Arc<AtomicBool>);

impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RefreshThrottle {
    pub in_flight: bool,
    pub dirty: bool,
}

impl RefreshThrottle {
    pub fn request(&mut self) -> bool {
        if self.in_flight {
            self.dirty = true;
            false
        } else {
            self.in_flight = true;
            true
        }
    }

    pub fn complete(&mut self) -> bool {
        self.in_flight = false;
        if self.dirty {
            self.dirty = false;
            self.in_flight = true;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaintenanceCoordinator {
    pub refill_active: Duration,
    pub refill_error: Duration,
    pub inventory_watch: Duration,
    pub inventory_error: Duration,
    pub throughput_window: Duration,
}

pub type MaintenanceBatch = Vec<(face_engine::FaceAnalyzeJob, i32)>;
pub type MaintenanceRefill = (MaintenanceBatch, Option<Duration>);

#[derive(Default)]
pub struct FaceInventoryProgress {
    pub stage: AtomicUsize,
    pub discovered: AtomicUsize,
    pub processed: AtomicUsize,
    pub scan_directories: AtomicUsize,
    pub scan_pending: AtomicUsize,
    pub scan_images: AtomicUsize,
    pub current_file: Mutex<Option<PathBuf>>,
    /// Assets added/changed/removed by the last pass; zero means the
    /// library was unchanged and the next pass can back off.
    pub changes: AtomicU64,
}

impl FaceInventoryProgress {
    pub fn label(&self) -> Option<String> {
        let total = self.discovered.load(Ordering::Acquire);
        let processed = self.processed.load(Ordering::Acquire).min(total);
        let file = self
            .current_file
            .lock()
            .ok()
            .and_then(|path| path.clone())
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "preparing…".to_owned());
        match self.stage.load(Ordering::Acquire) {
            1 => {
                let directories = self.scan_directories.load(Ordering::Acquire);
                let pending = self.scan_pending.load(Ordering::Acquire);
                let images = self.scan_images.load(Ordering::Acquire);
                Some(format!(
                    "Scanning library · {directories} folders scanned · {pending} queued · {images} images found · {file}"
                ))
            }
            5 => Some("Waiting for a free background slot…".to_owned()),
            2 => Some(format!(
                "Checking image identity {processed}/{total} · {file}"
            )),
            3 => Some(format!(
                "Updating face-analysis inventory {processed}/{total} · {file}"
            )),
            4 => Some(format!(
                "Prioritizing pending face analysis across {total} images…"
            )),
            _ => None,
        }
    }

    pub fn fraction(&self) -> Option<f32> {
        if self.stage.load(Ordering::Acquire) == 1 {
            let scanned = self.scan_directories.load(Ordering::Acquire);
            let pending = self.scan_pending.load(Ordering::Acquire);
            return (scanned + pending > 0).then_some(scanned as f32 / (scanned + pending) as f32);
        }
        let total = self.discovered.load(Ordering::Acquire);
        let processed = self.processed.load(Ordering::Acquire).min(total);
        (total > 0 && matches!(self.stage.load(Ordering::Acquire), 2 | 3))
            .then_some(processed as f32 / total as f32)
    }
}

pub trait MaintenanceDriver: Send + Sync {
    fn inventory(
        &self,
        root: &Path,
        hidden: &HashSet<PathBuf>,
        pair_preference: discovery::RawJpegPreference,
        preferred_subtree: &Path,
        recent_assets: &[PathBuf],
        coordination: InventoryCoordination<'_>,
    ) -> Result<MaintenanceBatch>;

    fn refill(
        &self,
        root: &Path,
        preferred_subtree: &Path,
        recent_assets: &[PathBuf],
    ) -> Result<MaintenanceRefill>;
}

#[derive(Clone, Copy)]
pub struct InventoryCoordination<'a> {
    pub progress: &'a FaceInventoryProgress,
    pub admission: &'a scheduler::MaintenanceAdmission,
    pub cancelled: &'a AtomicBool,
    pub identity_mode: catalog::InventoryIdentityMode,
}

pub fn owns_inventory_progress(current_generation: u64, completed_generation: u64) -> bool {
    current_generation == completed_generation
}

pub fn claim_inventory_run(active: &mut bool) -> bool {
    if *active {
        false
    } else {
        *active = true;
        true
    }
}

pub struct ProductionMaintenanceDriver;

impl MaintenanceDriver for ProductionMaintenanceDriver {
    fn inventory(
        &self,
        root: &Path,
        hidden: &HashSet<PathBuf>,
        pair_preference: discovery::RawJpegPreference,
        preferred_subtree: &Path,
        recent_assets: &[PathBuf],
        coordination: InventoryCoordination<'_>,
    ) -> Result<MaintenanceBatch> {
        let InventoryCoordination {
            progress,
            admission,
            cancelled,
            identity_mode,
        } = coordination;
        // Keep the calibrated inference module's legacy inventory entry point
        // linked without changing that source file's release-bound digest.
        let _calibrated_inventory_entry_point = face_engine::sync_analysis_inventory;
        let pass_started = std::time::Instant::now();
        trace::event("face inventory: permit acquired · scanning");
        progress.stage.store(1, Ordering::Release);
        let paths = discovery::scan_library_inventory_with_progress(
            root,
            hidden,
            pair_preference,
            cancelled,
            |directories, pending, images, path| {
                progress
                    .scan_directories
                    .store(directories, Ordering::Release);
                progress.scan_pending.store(pending, Ordering::Release);
                progress.scan_images.store(images, Ordering::Release);
                if let Ok(mut current) = progress.current_file.lock() {
                    *current = Some(path.to_path_buf());
                }
                admission.checkpoint(cancelled);
            },
        )?;
        progress.discovered.store(paths.len(), Ordering::Release);
        progress.processed.store(0, Ordering::Release);
        progress.stage.store(2, Ordering::Release);
        trace::slow_event(&format!(
            "face inventory: scan finished in {} · {} images · checking identities",
            trace::secs(pass_started.elapsed()),
            paths.len(),
        ));
        let sync = catalog::sync_asset_inventory_with_progress(
            root,
            &paths,
            "yunet-2023mar+sface-2021dec",
            "sface-2021dec",
            identity_mode,
            |processed, total, path| {
                let previous = progress.processed.swap(processed, Ordering::AcqRel);
                if processed < previous {
                    progress.stage.store(3, Ordering::Release);
                }
                progress.discovered.store(total, Ordering::Release);
                if let Ok(mut current) = progress.current_file.lock() {
                    *current = Some(path.to_path_buf());
                }
            },
            || admission.checkpoint(cancelled),
        )?;
        progress.changes.store(
            (sync.added + sync.invalidated + sync.removed) as u64,
            Ordering::Release,
        );
        progress.stage.store(4, Ordering::Release);
        trace::slow_event(&format!(
            "face inventory: identity + sync finished in {} · {} added, {} changed, {} removed",
            trace::secs(pass_started.elapsed()),
            sync.added,
            sync.invalidated,
            sync.removed,
        ));
        const ANALYSIS_REFILL_BATCH: usize = 64;
        face_engine::pending_analysis_jobs_prioritized(
            root,
            ANALYSIS_REFILL_BATCH,
            Some(preferred_subtree),
            recent_assets,
        )
    }

    fn refill(
        &self,
        root: &Path,
        preferred_subtree: &Path,
        recent_assets: &[PathBuf],
    ) -> Result<MaintenanceRefill> {
        const ANALYSIS_REFILL_BATCH: usize = 64;
        Ok((
            face_engine::pending_analysis_jobs_prioritized(
                root,
                ANALYSIS_REFILL_BATCH,
                Some(preferred_subtree),
                recent_assets,
            )?,
            face_engine::next_analysis_wake(root)?,
        ))
    }
}

impl MaintenanceCoordinator {
    pub const PRODUCTION: Self = Self {
        refill_active: Duration::from_secs(2),
        refill_error: Duration::from_secs(30),
        inventory_watch: Duration::from_secs(60),
        inventory_error: Duration::from_secs(120),
        throughput_window: Duration::from_secs(61),
    };

    pub fn refill_after(
        self,
        paused: bool,
        had_jobs: bool,
        retry_deadline: Option<Duration>,
        failed: bool,
    ) -> Option<Duration> {
        if paused {
            None
        } else if failed {
            Some(self.refill_error)
        } else if had_jobs {
            Some(self.refill_active)
        } else {
            retry_deadline
        }
    }

    pub fn inventory_after(
        self,
        paused: bool,
        failed: bool,
        last_run: Option<Duration>,
        found_changes: bool,
    ) -> Option<Duration> {
        if paused {
            return None;
        }
        if failed {
            return Some(self.inventory_error);
        }
        match (last_run, found_changes) {
            (None, _) => Some(self.inventory_watch),
            (Some(_), false) => Some(Duration::from_secs(30 * 60)),
            (Some(last), true) => {
                let scaled = last.saturating_mul(6);
                Some(scaled.clamp(self.inventory_watch, Duration::from_secs(30 * 60)))
            }
        }
    }

    pub fn throughput_after(self, completed_last_minute: usize) -> Option<Duration> {
        (completed_last_minute > 0).then_some(self.throughput_window)
    }
}

#[derive(Default)]
pub struct WorkProgress {
    pub active: usize,
    pub completed: usize,
    pub total: usize,
    pub next_id: u64,
    pub activities: BTreeMap<u64, String>,
}

impl WorkProgress {
    pub fn start(&mut self, activity: impl Into<String>) -> u64 {
        if self.active == 0 {
            self.completed = 0;
            self.total = 0;
        }
        self.active += 1;
        self.total += 1;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.activities.insert(id, activity.into());
        id
    }

    pub fn finish(&mut self, id: u64) {
        if self.activities.remove(&id).is_none() {
            return;
        }
        self.active = self.active.saturating_sub(1);
        self.completed = (self.completed + 1).min(self.total);
    }

    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            self.completed as f32 / self.total as f32
        }
    }

    pub fn current_activity(&self) -> Option<&str> {
        self.activities
            .last_key_value()
            .map(|(_, label)| label.as_str())
    }
}

pub fn should_start_automatic_face_inventory(settings: &AppSettings) -> bool {
    settings.automatic_face_analysis && settings.face_workers > 0
}

/// UTC timestamp in the SQLite `datetime('now')` textual format.
pub fn chrono_now_string() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn durable_render_cache_write(
    face_crop_policy: &AtomicBool,
    variant: RenderVariant,
    normal_background_durability: bool,
) -> bool {
    match variant {
        RenderVariant::FaceCrop { .. } => face_crop_policy.load(Ordering::Acquire),
        _ => normal_background_durability,
    }
}

pub fn render_activity_label(
    path: &Path,
    variant: RenderVariant,
    mode: RenderMode,
    status: JobSnapshotStatus,
) -> String {
    let action = match status {
        JobSnapshotStatus::Running => "Rendering",
        JobSnapshotStatus::Queued | JobSnapshotStatus::PendingSuccessor => "Preparing",
    };
    let stage = match (variant, mode) {
        (RenderVariant::Full, RenderMode::Developed) => "developed image",
        (RenderVariant::Full, RenderMode::Baseline) => "full image",
        (RenderVariant::Preview { .. }, RenderMode::Developed) => "developed preview",
        (RenderVariant::Preview { .. }, RenderMode::Baseline) => "preview",
        (RenderVariant::Thumbnail { .. }, RenderMode::Developed) => "developed thumbnail",
        (RenderVariant::Thumbnail { .. }, RenderMode::Baseline) => "thumbnail",
        (RenderVariant::FaceCrop { .. }, _) => "face crop",
        (RenderVariant::FaceContext { .. }, _) => "face context",
    };
    format!("{action} {stage}: {}…", path_display_name(path))
}

pub fn face_queue_progress_label(
    snapshot: &[face_engine::FaceAnalysisJobSnapshot],
    progress: Option<(u64, u64)>,
) -> Option<String> {
    let queued = snapshot
        .iter()
        .filter(|job| !job.cancelled && job.status == scheduler::MaintenanceJobStatus::Queued)
        .count();
    if let Some(running) = snapshot
        .iter()
        .find(|job| !job.cancelled && job.status == scheduler::MaintenanceJobStatus::Running)
    {
        let stage = format!("{:?}", running.stage).to_lowercase();
        let subject = running
            .job
            .label
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("asset {}", running.job.asset_id));
        let mut label = format!("Analyzing faces · {stage} {subject}");
        if queued > 0 {
            label.push_str(&format!(" · {queued} queued"));
        }
        if let Some((done, pending)) = progress {
            label.push_str(&format!(" · {done} done · {pending} pending"));
        }
        return Some(label);
    }
    (queued > 0).then(|| {
        let mut label = format!("Analyzing faces · waiting to admit · {queued} queued");
        if let Some((done, pending)) = progress {
            label.push_str(&format!(" · {done} done · {pending} pending"));
        }
        label
    })
}

pub fn scheduler_progress_label(snapshot: &SchedulerSnapshot) -> Option<String> {
    let jobs = snapshot
        .jobs
        .iter()
        .filter(|job| !job.cancelled)
        .collect::<Vec<_>>();
    let current = jobs
        .iter()
        .find(|job| {
            job.status == JobSnapshotStatus::Running && job.priority.class >= PriorityClass::Visible
        })
        .or_else(|| {
            jobs.iter()
                .find(|job| job.status == JobSnapshotStatus::Running)
        })
        .or_else(|| {
            jobs.iter()
                .find(|job| job.priority.class >= PriorityClass::Visible)
        })
        .or_else(|| jobs.first())?;
    let mut label = render_activity_label(
        &current.key.path,
        current.key.variant,
        current.key.render_identity.mode,
        current.status,
    );
    if current.priority.class < PriorityClass::Visible {
        label = match current.status {
            JobSnapshotStatus::Running => label.replacen("Rendering", "Pre-rendering", 1),
            JobSnapshotStatus::Queued | JobSnapshotStatus::PendingSuccessor => {
                label.replacen("Preparing", "Waiting to pre-render", 1)
            }
        };
    }
    if jobs.len() > 1 {
        label.push_str(&format!(" ({} more)", jobs.len() - 1));
    }
    Some(label)
}

pub fn map_job_progress_label(job: &MapJob) -> String {
    match job.status {
        MapJobStatus::Queued => job.label.replacen("Rendering", "Preparing", 1),
        MapJobStatus::Running => job.label.clone(),
    }
}

pub fn format_slow_interactive_render(
    path: &Path,
    variant: RenderVariant,
    elapsed: Duration,
    broker: scheduler::BrokerSnapshot,
    cache_writer: rendering::pipeline::CacheWriterSnapshot,
    tracked_tasks: &[TrackedTaskSnapshot],
) -> String {
    let tasks = if tracked_tasks.is_empty() {
        "none".to_owned()
    } else {
        tracked_tasks
            .iter()
            .take(4)
            .map(|task| format!("{} [{}]", task.label, task.priority.label()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "slow interactive render: {} ({variant:?}) took {} · pools cpu {}/{}({}q) raw {}/{}({}q) disk {}/{}({}q) cache {}/{} · tasks: {tasks}",
        path_display_name(path),
        trace::secs(elapsed),
        broker.cpu.active,
        broker.cpu.capacity,
        broker.cpu.waiters,
        broker.raw_decode.active,
        broker.raw_decode.capacity,
        broker.raw_decode.waiters,
        broker.disk_io.active,
        broker.disk_io.capacity,
        broker.disk_io.waiters,
        cache_writer.queued,
        cache_writer.capacity,
    )
}

pub fn tracked_task_progress_label(tasks: &[TrackedTaskSnapshot]) -> Option<String> {
    let current = tasks
        .iter()
        .find(|task| task.status == TrackedTaskStatus::Running && task.priority.is_foreground())
        .or_else(|| {
            tasks
                .iter()
                .find(|task| task.status == TrackedTaskStatus::Running)
        })
        .or_else(|| tasks.first())?;
    let mut label = match current.status {
        TrackedTaskStatus::Running => current.label.to_string(),
        TrackedTaskStatus::Queued => format!("Queued: {}", current.label),
    };
    if tasks.len() > 1 {
        label.push_str(&format!(" ({} more)", tasks.len() - 1));
    }
    Some(label)
}
