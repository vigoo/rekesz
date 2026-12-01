//! Background maintenance services for face analysis, recognition refresh, and people summary rebuilds.

use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    catalog,
    config::FaceGpuPolicy,
    jobs::JobLimiter,
    rendering::pipeline::RenderPipeline,
    scheduler::{
        MaintenanceAdmission, MaintenanceJobStatus, MaintenanceScheduler, MaintenanceStats,
    },
};

use super::{
    FaceEngine,
    analysis::{
        AnalysisProgress, AnalysisStageGuard, InstrumentedAnalysisStages, JobPermitScope,
        LiveAnalysisStages, ProductionAnalysisStages, analyze_asset, checkpoint_analysis,
        persist_setup_failure, set_analysis_stage, snooze_analysis_job,
    },
};

#[cfg(test)]
static FORCED_SETUP_FAILURE: std::sync::LazyLock<Mutex<Option<(PathBuf, i64)>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
pub(crate) fn install_face_engine_setup_failure(root: PathBuf, asset_id: i64) {
    *FORCED_SETUP_FAILURE.lock().unwrap() = Some((root, asset_id));
}

#[cfg(test)]
fn take_face_engine_setup_failure(job: &FaceAnalyzeJob) -> bool {
    let mut forced = FORCED_SETUP_FAILURE.lock().unwrap();
    if forced.as_ref() == Some(&(job.root.clone(), job.asset_id)) {
        forced.take();
        true
    } else {
        false
    }
}

#[derive(Clone, Debug, Eq)]
pub struct FaceAnalyzeJob {
    pub root: PathBuf,
    pub asset_id: i64,
    /// Asset's library-relative path, for queue display; not part of the
    /// job's identity.
    pub label: Option<Arc<str>>,
}

impl PartialEq for FaceAnalyzeJob {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && self.asset_id == other.asset_id
    }
}

impl Hash for FaceAnalyzeJob {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.root.hash(state);
        self.asset_id.hash(state);
    }
}

/// Typed background service for face analysis. It shares the application's
/// admission limiter, so maintenance inference leaves a slot for foreground
/// work. One engine/session pair is created per active worker and the scheduler
/// parallelism is therefore also the explicit inference-session cap.
pub struct FaceAnalysisService {
    pub(super) scheduler: MaintenanceScheduler<FaceAnalyzeJob>,
    pub(super) paused: Arc<AtomicBool>,
    pub(super) enabled: bool,
    pub(super) stages: Arc<Mutex<HashMap<FaceAnalyzeJob, FaceAnalysisStage>>>,
    pub(super) instrumentation: Arc<FaceAnalysisInstrumentation>,
}

/// Runtime counters for validating and diagnosing the bounded inference pool.
/// These counters instrument the production worker pool itself (one
/// session per worker, up to `parallelism` concurrent inferences), and are
/// intentionally cheap enough to leave on.
#[derive(Default)]
pub struct FaceAnalysisInstrumentation {
    engines_constructed: std::sync::atomic::AtomicUsize,
    active_inference: std::sync::atomic::AtomicUsize,
    max_active_inference: std::sync::atomic::AtomicUsize,
    pub(super) inference_started: std::sync::atomic::AtomicUsize,
    pub(super) inference_completed: std::sync::atomic::AtomicUsize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FaceAnalysisInstrumentationSnapshot {
    pub engines_constructed: usize,
    pub active_inference: usize,
    pub max_active_inference: usize,
    pub inference_started: usize,
    pub inference_completed: usize,
}

pub(super) struct ActiveInferenceGuard<'a>(pub(super) &'a FaceAnalysisInstrumentation);

impl Drop for ActiveInferenceGuard<'_> {
    fn drop(&mut self) {
        self.0.active_inference.fetch_sub(1, Ordering::AcqRel);
    }
}

impl FaceAnalysisInstrumentation {
    fn enter(&self) -> ActiveInferenceGuard<'_> {
        let active = self.active_inference.fetch_add(1, Ordering::AcqRel) + 1;
        self.max_active_inference
            .fetch_max(active, Ordering::AcqRel);
        ActiveInferenceGuard(self)
    }

    fn snapshot(&self) -> FaceAnalysisInstrumentationSnapshot {
        FaceAnalysisInstrumentationSnapshot {
            engines_constructed: self.engines_constructed.load(Ordering::Acquire),
            active_inference: self.active_inference.load(Ordering::Acquire),
            max_active_inference: self.max_active_inference.load(Ordering::Acquire),
            inference_started: self.inference_started.load(Ordering::Acquire),
            inference_completed: self.inference_completed.load(Ordering::Acquire),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FaceAnalysisStage {
    Queued,
    Initializing,
    Claiming,
    Decoding,
    Detecting,
    Embedding,
    Reconciling,
    Committing,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FaceAnalysisJobSnapshot {
    pub job: FaceAnalyzeJob,
    pub status: MaintenanceJobStatus,
    pub stage: FaceAnalysisStage,
    pub rank: i32,
    pub cancelled: bool,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RecognitionRefreshJob {
    pub root: PathBuf,
}

/// Runs durable recognition refresh batches under the same foreground admission
/// policy as face inference. Each submitted catalog is a deduplicated job and
/// processes one bounded batch, allowing periodic refill to yield between batches.
pub struct RecognitionRefreshService {
    scheduler: Arc<MaintenanceScheduler<RecognitionRefreshJob>>,
    paused: Arc<AtomicBool>,
    sensitivity: Arc<Mutex<crate::config::FaceRecognitionSensitivity>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecognitionRefreshJobSnapshot {
    pub job: RecognitionRefreshJob,
    pub status: MaintenanceJobStatus,
    pub rank: i32,
    pub cancelled: bool,
}

impl Clone for RecognitionRefreshService {
    fn clone(&self) -> Self {
        Self {
            scheduler: self.scheduler.clone(),
            paused: self.paused.clone(),
            sensitivity: self.sensitivity.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct PeopleSummaryRebuildJob {
    pub root: PathBuf,
}

/// Typed scheduler integration for the durable schema-v5 People summary queue.
/// The queue is authoritative: periodic callers use `refill`, so mutations made
/// only by SQLite triggers are observed without opening the People view.
pub struct PeopleSummaryRebuildService {
    scheduler: MaintenanceScheduler<PeopleSummaryRebuildJob>,
    paused: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeopleSummaryRebuildJobSnapshot {
    pub job: PeopleSummaryRebuildJob,
    pub status: MaintenanceJobStatus,
    pub rank: i32,
    pub cancelled: bool,
}

impl PeopleSummaryRebuildService {
    pub fn new(admission: MaintenanceAdmission) -> Self {
        let paused = Arc::new(AtomicBool::new(false));
        let executor_paused = paused.clone();
        let executor_admission = admission.clone();
        let scheduler = MaintenanceScheduler::new_with_admission(
            1,
            admission,
            Arc::new(move |job: &PeopleSummaryRebuildJob, cancelled| {
                if executor_paused.load(Ordering::Acquire)
                    || !executor_admission.checkpoint(cancelled)
                {
                    return Ok(());
                }
                let preempt_admission = executor_admission.clone();
                catalog::people::rebuild_people_summary_with_preemption(
                    &job.root,
                    cancelled.clone(),
                    &|cancelled| executor_admission.checkpoint(cancelled),
                    Arc::new(move || preempt_admission.is_foreground_blocked()),
                )?;
                let _ = executor_admission.checkpoint(cancelled);
                Ok(())
            }),
        );
        Self { scheduler, paused }
    }

    pub fn enqueue(&self, root: PathBuf, rank: i32) -> bool {
        !self.paused.load(Ordering::Acquire)
            && self
                .scheduler
                .submit(PeopleSummaryRebuildJob { root }, rank)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if paused {
            self.scheduler.cancel_all();
        }
    }

    pub fn cancel(&self, root: &Path) -> bool {
        self.scheduler.cancel(&PeopleSummaryRebuildJob {
            root: root.to_path_buf(),
        })
    }

    pub fn stats(&self) -> MaintenanceStats {
        self.scheduler.stats()
    }

    pub fn snapshot(&self) -> Vec<PeopleSummaryRebuildJobSnapshot> {
        self.scheduler
            .snapshot()
            .into_iter()
            .map(|snapshot| PeopleSummaryRebuildJobSnapshot {
                job: snapshot.key,
                status: snapshot.status,
                rank: snapshot.rank,
                cancelled: snapshot.cancelled,
            })
            .collect()
    }
}

impl RecognitionRefreshService {
    pub fn new(parallelism: usize, admission: MaintenanceAdmission) -> Self {
        let paused = Arc::new(AtomicBool::new(false));
        let sensitivity = Arc::new(Mutex::new(
            crate::config::FaceRecognitionSensitivity::default(),
        ));
        let executor_paused = paused.clone();
        let executor_sensitivity = sensitivity.clone();
        let executor_admission = admission.clone();
        let worker_sequence = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let scheduler = Arc::new(MaintenanceScheduler::new_with_admission(
            parallelism.clamp(1, 2),
            admission,
            Arc::new(move |job: &RecognitionRefreshJob, cancelled| {
                if executor_paused.load(Ordering::Acquire)
                    || !executor_admission.checkpoint(cancelled)
                {
                    return Ok(());
                }
                let sequence = worker_sequence.fetch_add(1, Ordering::Relaxed);
                let worker_id = format!("recognition-{}-{sequence}", std::process::id());
                let active_sensitivity = *executor_sensitivity
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                catalog::recognition::ensure_production_calibration_with_sensitivity(
                    &job.root,
                    active_sensitivity,
                )?;
                loop {
                    catalog::recognition::process_pending_refresh_batch(
                        &job.root,
                        &worker_id,
                        &executor_admission,
                        cancelled,
                    )?;
                    if executor_paused.load(Ordering::Acquire)
                        || !executor_admission.checkpoint(cancelled)
                        || !catalog::recognition::has_immediately_eligible_refresh_work(&job.root)?
                    {
                        break;
                    }
                    // Make every durable batch a cooperative scheduling boundary.
                    std::thread::yield_now();
                }
                let _ = executor_admission.checkpoint(cancelled);
                Ok(())
            }),
        ));
        Self {
            scheduler,
            paused,
            sensitivity,
        }
    }

    pub fn set_sensitivity(&self, sensitivity: crate::config::FaceRecognitionSensitivity) {
        *self
            .sensitivity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sensitivity;
    }

    pub fn enqueue(&self, root: PathBuf, rank: i32) -> bool {
        !self.paused.load(Ordering::Acquire)
            && self.scheduler.submit(RecognitionRefreshJob { root }, rank)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if paused {
            self.scheduler.cancel_all();
        }
    }

    pub fn stats(&self) -> MaintenanceStats {
        self.scheduler.stats()
    }

    pub fn snapshot(&self) -> Vec<RecognitionRefreshJobSnapshot> {
        self.scheduler
            .snapshot()
            .into_iter()
            .map(|snapshot| RecognitionRefreshJobSnapshot {
                job: snapshot.key,
                status: snapshot.status,
                rank: snapshot.rank,
                cancelled: snapshot.cancelled,
            })
            .collect()
    }

    pub fn cancel(&self, root: &Path) -> bool {
        self.scheduler.cancel(&RecognitionRefreshJob {
            root: root.to_path_buf(),
        })
    }
}

impl FaceAnalysisService {
    /// Uses the application's shared renderer, including its bounded decoded
    /// source cache and JPEG/RAW/HEIF orientation-aware decode paths.
    #[doc(hidden)]
    pub fn new_with_pipeline(
        parallelism: usize,
        limiter: JobLimiter,
        admission: MaintenanceAdmission,
        pipeline: RenderPipeline,
    ) -> Self {
        Self::new_with_pipeline_and_stages(
            parallelism,
            limiter,
            admission,
            pipeline,
            FaceGpuPolicy::Off,
            Arc::new(LiveAnalysisStages),
            None,
        )
    }

    pub fn new_with_pipeline_and_recognition(
        parallelism: usize,
        limiter: JobLimiter,
        admission: MaintenanceAdmission,
        pipeline: RenderPipeline,
        recognition: RecognitionRefreshService,
        gpu_policy: FaceGpuPolicy,
    ) -> Self {
        let wake = Arc::new(move |root: PathBuf| {
            recognition.enqueue(root, 0);
        });
        Self::new_with_pipeline_and_stages(
            parallelism,
            limiter,
            admission,
            pipeline,
            gpu_policy,
            Arc::new(LiveAnalysisStages),
            Some(wake),
        )
    }

    pub(crate) fn new_with_pipeline_and_stages(
        parallelism: usize,
        limiter: JobLimiter,
        admission: MaintenanceAdmission,
        pipeline: RenderPipeline,
        gpu_policy: FaceGpuPolicy,
        analysis_stages: Arc<dyn ProductionAnalysisStages>,
        recognition_wake: Option<Arc<dyn Fn(PathBuf) + Send + Sync>>,
    ) -> Self {
        let paused = Arc::new(AtomicBool::new(false));
        let executor_paused = paused.clone();
        let executor_admission = admission.clone();
        let stages = Arc::new(Mutex::new(HashMap::new()));
        let executor_stages = stages.clone();
        let instrumentation = Arc::new(FaceAnalysisInstrumentation::default());
        let executor_instrumentation = instrumentation.clone();
        let executor_analysis_stages: Arc<dyn ProductionAnalysisStages> =
            Arc::new(InstrumentedAnalysisStages {
                observer: analysis_stages,
                instrumentation: instrumentation.clone(),
            });
        // One stateful engine per worker: the scheduler parallelism is also
        // the explicit inference-session cap, and the shared maintenance
        // admission (widened to the worker count) keeps that many executors
        // running at once.
        let scheduler = MaintenanceScheduler::new_with_admission_factory(
            parallelism,
            admission,
            Arc::new(move |_| {
                let executor_paused = executor_paused.clone();
                let executor_admission = executor_admission.clone();
                let limiter = limiter.clone();
                let pipeline = pipeline.clone();
                let gpu_policy = gpu_policy;
                let stages = executor_stages.clone();
                let instrumentation = executor_instrumentation.clone();
                let analysis_stages = executor_analysis_stages.clone();
                let recognition_wake = recognition_wake.clone();
                let mut engine = None;
                Box::new(move |job: &FaceAnalyzeJob, cancelled: &Arc<AtomicBool>| {
                    let _stage_guard = AnalysisStageGuard {
                        stages: stages.clone(),
                        job: job.clone(),
                    };
                    let job_started = std::time::Instant::now();
                    let job_label = job
                        .label
                        .clone()
                        .unwrap_or_else(|| format!("asset {}", job.asset_id).into());
                    crate::trace::event(&format!("face analysis: {job_label} starting"));
                    if executor_paused.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let Some(permit) = limiter.acquire(false, cancelled) else {
                        return Ok(());
                    };
                    let mut permit_scope = Some(JobPermitScope {
                        limiter: &limiter,
                        permit: Some(permit),
                    });
                    if !checkpoint_analysis(&executor_admission, &mut permit_scope, cancelled) {
                        return Ok(());
                    }
                    if engine.is_none() {
                        set_analysis_stage(&stages, job, FaceAnalysisStage::Initializing);
                        // Release the background JobPermit while initializing / benchmarking
                        // ONNX Runtime sessions so interactive decode work is never blocked.
                        let held_permit = permit_scope.as_mut().and_then(|s| s.permit.take());
                        drop(held_permit);
                        #[cfg(test)]
                        let forced_failure = take_face_engine_setup_failure(job);
                        #[cfg(not(test))]
                        let forced_failure = false;
                        let initialized = if forced_failure {
                            Err(anyhow::anyhow!("injected face-engine setup failure"))
                        } else {
                            FaceEngine::with_gpu_policy(gpu_policy)
                        };
                        engine = Some(match initialized {
                            Ok(engine) => engine,
                            Err(error) => {
                                persist_setup_failure(&job.root, job.asset_id, &error)?;
                                return Err(error);
                            }
                        });
                        instrumentation
                            .engines_constructed
                            .fetch_add(1, Ordering::AcqRel);
                        if let Some(scope) = permit_scope.as_mut() {
                            let Some(permit) = scope.limiter.acquire(false, cancelled) else {
                                return Ok(());
                            };
                            scope.permit = Some(permit);
                        }
                        if !checkpoint_analysis(&executor_admission, &mut permit_scope, cancelled) {
                            return Ok(());
                        }
                    }
                    set_analysis_stage(&stages, job, FaceAnalysisStage::Claiming);
                    let _active = instrumentation.enter();
                    let result = analyze_asset(
                        &job.root,
                        job.asset_id,
                        engine.as_mut().expect("face engine initialized"),
                        &pipeline,
                        &executor_admission,
                        &mut permit_scope,
                        cancelled,
                        AnalysisProgress {
                            display: Some((&stages, job)),
                            hooks: analysis_stages.as_ref(),
                        },
                    );
                    let job_elapsed = job_started.elapsed();
                    match &result {
                        Ok(()) if job_elapsed >= std::time::Duration::from_secs(5) => {
                            crate::trace::slow_event(&format!(
                                "face analysis: {job_label} completed slowly in {}",
                                crate::trace::secs(job_elapsed),
                            ));
                        }
                        Ok(()) => {
                            crate::trace::event(&format!(
                                "face analysis: {job_label} completed in {}",
                                crate::trace::secs(job_elapsed),
                            ));
                        }
                        Err(error) => {
                            crate::trace::slow_event(&format!(
                                "face analysis: {job_label} failed after {}: {error}",
                                crate::trace::secs(job_elapsed),
                            ));
                        }
                    }
                    if result.is_ok()
                        && !cancelled.load(Ordering::Acquire)
                        && let Some(wake) = &recognition_wake
                    {
                        wake(job.root.clone());
                    }
                    result
                })
            }),
        );
        Self {
            scheduler,
            paused,
            enabled: parallelism > 0,
            stages,
            instrumentation,
        }
    }

    pub fn enqueue(&self, job: FaceAnalyzeJob, rank: i32) -> bool {
        if !self.enabled || self.paused.load(Ordering::Acquire) {
            return false;
        }
        let submitted = self.scheduler.submit(job.clone(), rank);
        if submitted {
            self.stages
                .lock()
                .unwrap()
                .entry(job)
                .or_insert(FaceAnalysisStage::Queued);
        }
        submitted
    }

    /// Drops queued (not yet running) analysis jobs so a subsequent refill can
    /// re-seed the queue with updated folder/recency ranks without interrupting
    /// in-flight inference.
    pub fn clear_queued(&self) -> usize {
        let cleared = self.scheduler.clear_queued();
        if !cleared.is_empty() {
            let mut stages = self.stages.lock().unwrap();
            for key in &cleared {
                if stages.get(key) == Some(&FaceAnalysisStage::Queued) {
                    stages.remove(key);
                }
            }
        }
        cleared.len()
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if paused {
            self.scheduler.cancel_all();
            // Keep stage entries for still-running workers until their
            // AnalysisStageGuard drops; only clear queued jobs.
            let running: std::collections::HashSet<FaceAnalyzeJob> = self
                .scheduler
                .snapshot()
                .into_iter()
                .filter(|s| s.status == MaintenanceJobStatus::Running)
                .map(|s| s.key)
                .collect();
            self.stages
                .lock()
                .unwrap()
                .retain(|job, _| running.contains(job));
        }
    }

    pub fn stats(&self) -> MaintenanceStats {
        self.scheduler.stats()
    }

    pub fn instrumentation(&self) -> FaceAnalysisInstrumentationSnapshot {
        self.instrumentation.snapshot()
    }

    pub fn snapshot(&self) -> Vec<FaceAnalysisJobSnapshot> {
        let scheduler = self.scheduler.snapshot();
        let stages = self.stages.lock().unwrap();
        scheduler
            .into_iter()
            .map(|snapshot| FaceAnalysisJobSnapshot {
                stage: stages
                    .get(&snapshot.key)
                    .copied()
                    .unwrap_or(FaceAnalysisStage::Queued),
                job: snapshot.key,
                status: snapshot.status,
                rank: snapshot.rank,
                cancelled: snapshot.cancelled,
            })
            .collect()
    }

    pub fn cancel(&self, job: &FaceAnalyzeJob) -> bool {
        let durable = snooze_analysis_job(&job.root, job.asset_id).unwrap_or(false);
        let cancelled_status = self.scheduler.cancel_and_status(job);
        let was_running = cancelled_status == Some(MaintenanceJobStatus::Running);
        if !was_running {
            self.stages.lock().unwrap().remove(job);
        }
        durable || cancelled_status.is_some()
    }
}
