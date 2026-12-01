//! Durable catalog face-analysis workflow, error classification, and face reconciliation.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

#[cfg(test)]
use crate::config::FaceGpuPolicy;
use crate::{
    catalog,
    rendering::{
        DECODER_MODEL_ID, RenderIdentity, RenderVariant,
        pipeline::{RenderInvocation, RenderPipeline},
    },
    scheduler::{MaintenanceAdmission, ResourceBroker, ResourceKind, ResourcePermit, TaskPriority},
};

use super::{
    ANALYSIS_MAX_DIMENSION, ANALYSIS_MAX_SOURCE_BYTES, ANALYSIS_MODEL_ID, DetectedFace,
    FaceAnalysisInstrumentation, FaceAnalysisStage, FaceAnalyzeJob, FaceEngine,
    MAX_AUTOMATIC_ANALYSIS_ATTEMPTS, MIN_ANALYSIS_FACE_PIXELS,
};

pub(super) fn defer_identity_mismatch(
    connection: &Connection,
    asset_id: i64,
    source_size: i64,
    source_modified_ns: i64,
    source_fingerprint: &[u8],
    message: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO face_analysis_state(asset_id, detector_model_id, recognizer_model_id,
             decoder_model_id, source_size, source_modified_ns, source_fingerprint,
             status, attempts, error, failure_class, retry_after, updated_at)
         VALUES(?1, ?2, 'sface-2021dec', ?3, ?4, ?5, ?6, 'error', 0, ?7,
                'deterministic', datetime('now', '+60 seconds'), datetime('now'))
         ON CONFLICT(asset_id) DO UPDATE SET status='error', error=excluded.error,
           detector_model_id=excluded.detector_model_id,
           recognizer_model_id=excluded.recognizer_model_id,
           decoder_model_id=excluded.decoder_model_id,
           source_size=excluded.source_size, source_modified_ns=excluded.source_modified_ns,
           source_fingerprint=excluded.source_fingerprint,
           failure_class=excluded.failure_class, retry_after=excluded.retry_after,
           worker_id=NULL, lease_expires_at=NULL,
           updated_at=excluded.updated_at WHERE face_analysis_state.status!='running'",
        params![
            asset_id,
            ANALYSIS_MODEL_ID,
            DECODER_MODEL_ID,
            source_size,
            source_modified_ns,
            source_fingerprint,
            message
        ],
    )?;
    Ok(())
}

pub(super) struct ClaimGuard<'a> {
    connection: &'a Connection,
    asset_id: i64,
    worker_id: &'a str,
    source_size: i64,
    source_modified_ns: i64,
    source_fingerprint: Vec<u8>,
}

pub(super) struct AnalysisCandidate {
    asset_id: i64,
    relative_path: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(super) struct AnalyzedSourceIdentity<'a> {
    pub(super) size: i64,
    pub(super) modified_ns: i64,
    pub(super) fingerprint: &'a [u8],
    pub(super) path: Option<&'a Path>,
}

pub(super) struct AnalysisFailure<'a> {
    category: &'a str,
    class: AnalysisFailureClass,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AnalysisFailureClass {
    Transient,
    Deterministic,
}

impl AnalysisFailureClass {
    fn as_db(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::Deterministic => "deterministic",
        }
    }
}

pub(super) fn record_analysis_failure(
    connection: &Connection,
    asset_id: i64,
    worker_id: &str,
    source: AnalyzedSourceIdentity<'_>,
    failure: AnalysisFailure<'_>,
) -> Result<()> {
    connection.execute(
        "UPDATE face_analysis_state SET status='error', error=?1,
            attempts=attempts+1, worker_id=NULL, lease_expires_at=NULL,
            failure_class=CASE WHEN ?6='deterministic' THEN 'deterministic'
              WHEN attempts+1>=?7 THEN 'exhausted' ELSE 'transient' END,
            retry_after=CASE WHEN ?6='deterministic' OR attempts+1>=?7 THEN NULL
              ELSE datetime('now', printf('+%d seconds',
                min(3600, 1 << min(10, attempts+1)))) END,
            updated_at=datetime('now') WHERE asset_id=?2 AND worker_id=?3
            AND source_size=?4 AND source_modified_ns=?5 AND source_fingerprint=?8",
        params![
            failure.category,
            asset_id,
            worker_id,
            source.size,
            source.modified_ns,
            failure.class.as_db(),
            MAX_AUTOMATIC_ANALYSIS_ATTEMPTS,
            source.fingerprint
        ],
    )?;
    Ok(())
}

pub(super) struct AnalysisStageGuard {
    pub(super) stages: Arc<Mutex<HashMap<FaceAnalyzeJob, FaceAnalysisStage>>>,
    pub(super) job: FaceAnalyzeJob,
}

/// Injectable boundary observer used by the production analysis control flow.
/// The live implementation is a no-op; deterministic tests use it to stop a
/// real claimed job exactly between expensive stages.
pub(crate) trait ProductionAnalysisStages: Send + Sync {
    fn reached(&self, _stage: FaceAnalysisStage, _cancelled: &Arc<AtomicBool>) {}
    fn inference_started(&self) {}
    fn inference_completed(&self) {}
}

pub(super) struct LiveAnalysisStages;

impl ProductionAnalysisStages for LiveAnalysisStages {}

pub(super) struct InstrumentedAnalysisStages {
    pub(super) observer: Arc<dyn ProductionAnalysisStages>,
    pub(super) instrumentation: Arc<FaceAnalysisInstrumentation>,
}

impl ProductionAnalysisStages for InstrumentedAnalysisStages {
    fn reached(&self, stage: FaceAnalysisStage, cancelled: &Arc<AtomicBool>) {
        self.observer.reached(stage, cancelled);
    }

    fn inference_started(&self) {
        self.instrumentation
            .inference_started
            .fetch_add(1, Ordering::AcqRel);
        self.observer.inference_started();
    }

    fn inference_completed(&self) {
        self.instrumentation
            .inference_completed
            .fetch_add(1, Ordering::AcqRel);
        self.observer.inference_completed();
    }
}

#[derive(Clone, Copy)]
pub(super) struct AnalysisProgress<'a> {
    pub(super) display: Option<(
        &'a Mutex<HashMap<FaceAnalyzeJob, FaceAnalysisStage>>,
        &'a FaceAnalyzeJob,
    )>,
    pub(super) hooks: &'a dyn ProductionAnalysisStages,
}

impl Drop for AnalysisStageGuard {
    fn drop(&mut self) {
        self.stages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.job);
    }
}

pub(super) struct JobPermitScope<'a> {
    pub(super) broker: &'a ResourceBroker,
    pub(super) permit: Option<ResourcePermit>,
}

impl JobPermitScope<'_> {
    pub(super) fn release(&mut self) {
        self.permit.take();
    }

    pub(super) fn ensure_acquired(&mut self, cancelled: &AtomicBool) -> bool {
        if self.permit.is_some() {
            return true;
        }
        let Some(permit) =
            self.broker
                .acquire(ResourceKind::Cpu, TaskPriority::Maintenance, cancelled)
        else {
            return false;
        };
        self.permit = Some(permit);
        true
    }

    fn checkpoint(&mut self, admission: &MaintenanceAdmission, cancelled: &AtomicBool) -> bool {
        let had_permit = self.permit.is_some();
        let mut yielded = false;
        let resumed = admission.checkpoint_with_yield(cancelled, || {
            self.permit.take();
            yielded = true;
        });
        if !resumed {
            return false;
        }
        if yielded && had_permit && self.permit.is_none() {
            return self.ensure_acquired(cancelled);
        }
        true
    }
}

pub(super) fn checkpoint_analysis(
    admission: &MaintenanceAdmission,
    permit_scope: &mut Option<JobPermitScope<'_>>,
    cancelled: &AtomicBool,
) -> bool {
    match permit_scope {
        Some(scope) => scope.checkpoint(admission, cancelled),
        None => admission.checkpoint(cancelled),
    }
}

impl Drop for ClaimGuard<'_> {
    fn drop(&mut self) {
        let _ = self.connection.execute(
            "UPDATE face_analysis_state SET status='pending', worker_id=NULL,
             lease_expires_at=NULL, updated_at=datetime('now') WHERE asset_id=?1
             AND status='running' AND worker_id=?2 AND source_size=?3
             AND source_modified_ns=?4 AND source_fingerprint=?5",
            params![
                self.asset_id,
                self.worker_id,
                self.source_size,
                self.source_modified_ns,
                self.source_fingerprint
            ],
        );
    }
}

pub fn snooze_analysis_job(root: &Path, asset_id: i64) -> Result<bool> {
    let path = catalog::catalog_path(root);
    if !path.is_file() {
        return Ok(false);
    }
    let connection = catalog::open_catalog_writer(&path, catalog::DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    Ok(connection.execute(
        "UPDATE face_analysis_state SET status='error', error='manual-cancelled',
           failure_class='manual', worker_id=NULL, lease_expires_at=NULL, retry_after=NULL,
           updated_at=datetime('now') WHERE asset_id=?1",
        [asset_id],
    )? > 0)
}

pub(super) fn set_analysis_stage(
    stages: &Mutex<HashMap<FaceAnalyzeJob, FaceAnalysisStage>>,
    job: &FaceAnalyzeJob,
    stage: FaceAnalysisStage,
) {
    let subject = job
        .label
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("asset {}", job.asset_id));
    crate::trace::event(&format!("face analysis: {subject} → {stage:?}"));
    stages.lock().unwrap().insert(job.clone(), stage);
}

pub(super) fn reach_analysis_stage(
    display: Option<(
        &Mutex<HashMap<FaceAnalyzeJob, FaceAnalysisStage>>,
        &FaceAnalyzeJob,
    )>,
    hooks: &dyn ProductionAnalysisStages,
    stage: FaceAnalysisStage,
    cancelled: &Arc<AtomicBool>,
) -> bool {
    if let Some((stages, job)) = display {
        set_analysis_stage(stages, job, stage);
    }
    hooks.reached(stage, cancelled);
    !cancelled.load(Ordering::Acquire)
}

#[doc(hidden)]
pub fn pending_analysis_jobs(root: &Path, limit: usize) -> Result<Vec<FaceAnalyzeJob>> {
    Ok(pending_analysis_jobs_prioritized(root, limit, None, &[])?
        .into_iter()
        .map(|(job, _)| job)
        .collect())
}

pub fn pending_analysis_jobs_prioritized(
    root: &Path,
    limit: usize,
    preferred_subtree: Option<&Path>,
    recent_assets: &[PathBuf],
) -> Result<Vec<(FaceAnalyzeJob, i32)>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let path = catalog::catalog_path(root);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let connection = catalog::open_catalog_reader(&path)?;
    let preferred_scope = preferred_subtree
        .and_then(|path| path.strip_prefix(root).ok())
        .filter(|path| !path.as_os_str().is_empty())
        .map(catalog::scope_key)
        .transpose()?;
    let recent_paths = recent_assets
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok())
        .map(catalog::encode_relative_path)
        .collect::<Result<Vec<_>>>()?;
    connection.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS recent_analysis_assets(
             relative_path BLOB PRIMARY KEY, rank INTEGER NOT NULL);
         DELETE FROM recent_analysis_assets;",
    )?;
    for (position, path) in recent_paths.iter().enumerate() {
        connection.execute(
            "INSERT OR IGNORE INTO recent_analysis_assets VALUES(?1, ?2)",
            params![path, 100_i32.saturating_sub(position as i32)],
        )?;
    }
    let preferred_upper = preferred_scope
        .as_deref()
        .and_then(catalog::scope_prefix_upper_bound);
    let mut query = connection.prepare(
        "SELECT asset.id, asset.relative_path,
                CASE WHEN ?4 IS NOT NULL AND asset.scope_key>=?4
                          AND (?5 IS NULL OR asset.scope_key<?5)
                     THEN 200 ELSE coalesce(recent.rank, 0) END AS rank
         FROM analysis_asset_inventory inventory
         JOIN assets asset ON asset.id=inventory.asset_id
         LEFT JOIN recent_analysis_assets recent ON recent.relative_path=asset.relative_path
         LEFT JOIN face_analysis_state state ON state.asset_id=asset.id
         WHERE asset.missing_since IS NULL
           AND (state.asset_id IS NULL OR NOT(state.status='error'
                    AND coalesce(state.error, '')='manual-cancelled'))
           AND (state.asset_id IS NULL OR NOT(state.status='error'
                   AND coalesce(state.error, '') LIKE 'filesystem identity differs from inventory%'
                   AND state.retry_after>datetime('now')))
           AND (state.asset_id IS NULL
            OR state.detector_model_id<>?1
            OR state.recognizer_model_id<>'sface-2021dec'
            OR state.decoder_model_id<>?3
            OR state.source_size<>inventory.source_size
            OR state.source_modified_ns<>inventory.source_modified_ns
            OR state.source_fingerprint<>inventory.source_fingerprint
            OR state.status='pending'
            OR (state.status='error' AND state.failure_class='transient' AND
                (state.retry_after IS NULL OR state.retry_after<=datetime('now')))
            OR (state.status='running' AND
                (state.lease_expires_at IS NULL OR state.lease_expires_at<=datetime('now'))))
         ORDER BY rank DESC, asset.id LIMIT ?2",
    )?;
    query
        .query_map(
            params![
                ANALYSIS_MODEL_ID,
                limit as i64,
                DECODER_MODEL_ID,
                preferred_scope,
                preferred_upper.as_deref()
            ],
            |row| {
                Ok((
                    FaceAnalyzeJob {
                        root: root.to_path_buf(),
                        asset_id: row.get(0)?,
                        label: row
                            .get::<_, Vec<u8>>(1)
                            .ok()
                            .and_then(|encoded| crate::catalog::decode_relative_path(&encoded).ok())
                            .map(|path| Arc::from(path.to_string_lossy().into_owned().as_str())),
                    },
                    row.get::<_, i32>(2)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Delay until durable retry or abandoned-lease recovery becomes eligible.
/// `None` means the queue is fully drained and no polling wake is necessary.
pub fn next_analysis_wake(root: &Path) -> Result<Option<std::time::Duration>> {
    let path = catalog::catalog_path(root);
    if !path.is_file() {
        return Ok(None);
    }
    let connection = catalog::open_catalog_reader(&path)?;
    let seconds = connection
        .query_row(
            "SELECT min(max(1, unixepoch(deadline)-unixepoch('now'))) FROM (
               SELECT retry_after AS deadline FROM face_analysis_state
                 WHERE status='error' AND retry_after>datetime('now')
                   AND failure_class='transient'
               UNION ALL
               SELECT lease_expires_at FROM face_analysis_state
                 WHERE status='running' AND lease_expires_at>datetime('now'))",
            [],
            |row| row.get::<_, Option<i64>>(0),
        )?
        .map(|seconds| std::time::Duration::from_secs(seconds.clamp(1, 3600) as u64));
    Ok(seconds)
}

pub fn sync_analysis_inventory(
    root: &Path,
    eligible_paths: &[PathBuf],
) -> Result<catalog::AssetInventorySync> {
    catalog::sync_asset_inventory(root, eligible_paths, ANALYSIS_MODEL_ID, "sface-2021dec")
}

pub(super) fn persist_setup_failure(root: &Path, asset_id: i64, _: &anyhow::Error) -> Result<()> {
    let path = catalog::catalog_path(root);
    if !path.is_file() {
        return Ok(());
    }
    let connection = catalog::open_catalog_writer(&path, catalog::DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    persist_inventory_transient_failure(&connection, asset_id, "face-engine-unavailable")
}

pub(super) fn persist_inventory_transient_failure(
    connection: &Connection,
    asset_id: i64,
    category: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO face_analysis_state(
             asset_id, detector_model_id, recognizer_model_id, decoder_model_id,
             source_size, source_modified_ns, source_fingerprint,
             status, attempts, error, failure_class, retry_after, updated_at
         )
         SELECT inventory.asset_id, ?1, 'sface-2021dec', ?2,
                inventory.source_size, inventory.source_modified_ns, inventory.source_fingerprint,
                'error', 1, ?3,
                CASE WHEN 1>=?5 THEN 'exhausted' ELSE 'transient' END,
                CASE WHEN 1>=?5 THEN NULL ELSE datetime('now', '+2 seconds') END,
                datetime('now')
         FROM analysis_asset_inventory inventory
         WHERE inventory.asset_id=?4
         ON CONFLICT(asset_id) DO UPDATE SET
           status='error',
           attempts=CASE WHEN face_analysis_state.detector_model_id<>excluded.detector_model_id
                              OR face_analysis_state.recognizer_model_id<>excluded.recognizer_model_id
                              OR face_analysis_state.decoder_model_id<>excluded.decoder_model_id
                              OR face_analysis_state.source_size<>excluded.source_size
                              OR face_analysis_state.source_modified_ns<>excluded.source_modified_ns
                              OR face_analysis_state.source_fingerprint<>excluded.source_fingerprint
                         THEN 1 ELSE face_analysis_state.attempts+1 END,
           detector_model_id=excluded.detector_model_id,
           recognizer_model_id=excluded.recognizer_model_id,
           decoder_model_id=excluded.decoder_model_id,
           source_size=excluded.source_size,
           source_modified_ns=excluded.source_modified_ns,
           source_fingerprint=excluded.source_fingerprint,
           worker_id=NULL, lease_expires_at=NULL,
           failure_class=CASE WHEN (CASE WHEN face_analysis_state.detector_model_id<>excluded.detector_model_id
                                              OR face_analysis_state.recognizer_model_id<>excluded.recognizer_model_id
                                              OR face_analysis_state.decoder_model_id<>excluded.decoder_model_id
                                              OR face_analysis_state.source_size<>excluded.source_size
                                              OR face_analysis_state.source_modified_ns<>excluded.source_modified_ns
                                              OR face_analysis_state.source_fingerprint<>excluded.source_fingerprint
                                         THEN 1 ELSE face_analysis_state.attempts+1 END)>=?5
                              THEN 'exhausted' ELSE 'transient' END,
           retry_after=CASE WHEN (CASE WHEN face_analysis_state.detector_model_id<>excluded.detector_model_id
                                            OR face_analysis_state.recognizer_model_id<>excluded.recognizer_model_id
                                            OR face_analysis_state.decoder_model_id<>excluded.decoder_model_id
                                            OR face_analysis_state.source_size<>excluded.source_size
                                            OR face_analysis_state.source_modified_ns<>excluded.source_modified_ns
                                            OR face_analysis_state.source_fingerprint<>excluded.source_fingerprint
                                       THEN 1 ELSE face_analysis_state.attempts+1 END)>=?5 THEN NULL
             ELSE datetime('now', printf('+%d seconds', min(3600,
               1 << min(10, CASE WHEN face_analysis_state.detector_model_id<>excluded.detector_model_id
                                      OR face_analysis_state.recognizer_model_id<>excluded.recognizer_model_id
                                      OR face_analysis_state.decoder_model_id<>excluded.decoder_model_id
                                      OR face_analysis_state.source_size<>excluded.source_size
                                      OR face_analysis_state.source_modified_ns<>excluded.source_modified_ns
                                      OR face_analysis_state.source_fingerprint<>excluded.source_fingerprint
                                 THEN 1 ELSE face_analysis_state.attempts+1 END)))) END,
           error=excluded.error,
           updated_at=excluded.updated_at
         WHERE NOT(face_analysis_state.status='running' AND face_analysis_state.lease_expires_at>datetime('now'))
           AND NOT(
             face_analysis_state.status='complete'
             AND face_analysis_state.detector_model_id=excluded.detector_model_id
             AND face_analysis_state.recognizer_model_id=excluded.recognizer_model_id
             AND face_analysis_state.decoder_model_id=excluded.decoder_model_id
             AND face_analysis_state.source_size=excluded.source_size
             AND face_analysis_state.source_modified_ns=excluded.source_modified_ns
             AND face_analysis_state.source_fingerprint=excluded.source_fingerprint
           )",
        params![
            ANALYSIS_MODEL_ID,
            DECODER_MODEL_ID,
            category,
            asset_id,
            MAX_AUTOMATIC_ANALYSIS_ATTEMPTS
        ],
    )?;
    Ok(())
}

/// Indexes a small, bounded batch so startup remains responsive. Repeated app
/// sessions continue where the durable analysis state left off.
#[cfg(test)]
pub fn index_batch(root: &Path, limit: usize) -> Result<usize> {
    let catalog_path = catalog::catalog_path(root);
    if !catalog_path.is_file() || limit == 0 {
        return Ok(0);
    }
    let mut engine = FaceEngine::with_gpu_policy(FaceGpuPolicy::Auto)?;
    let mut indexed = 0;
    while indexed < limit && index_next_asset(root, &catalog_path, &mut engine)? {
        indexed += 1;
    }
    Ok(indexed)
}

#[cfg(test)]
fn index_next_asset(root: &Path, catalog_path: &Path, engine: &mut FaceEngine) -> Result<bool> {
    let connection = Connection::open(catalog_path)?;
    let candidate = connection
        .query_row(
            "SELECT asset.id, asset.relative_path FROM assets asset \
             WHERE NOT EXISTS (SELECT 1 FROM face_analysis_state state \
                               WHERE state.asset_id=asset.id AND state.status IN ('complete', 'error')) \
             ORDER BY asset.id LIMIT 1",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((asset_id, relative_path)) = candidate else {
        return Ok(false);
    };
    let pipeline = RenderPipeline::with_source_cache_capacity(
        root.join(catalog::CATALOG_DIR).join("analysis-cache"),
        1,
        1,
        1,
    );
    analyze_asset_with_candidate(
        root,
        AnalysisCandidate {
            asset_id,
            relative_path,
        },
        engine,
        &pipeline,
        &MaintenanceAdmission::new(),
        &mut None,
        &Arc::new(AtomicBool::new(false)),
        AnalysisProgress {
            display: None,
            hooks: &LiveAnalysisStages,
        },
    )?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn analyze_asset(
    root: &Path,
    asset_id: i64,
    engine: &mut FaceEngine,
    pipeline: &RenderPipeline,
    admission: &MaintenanceAdmission,
    permit_scope: &mut Option<JobPermitScope<'_>>,
    cancelled: &Arc<AtomicBool>,
    progress: AnalysisProgress<'_>,
) -> Result<()> {
    let catalog_path = catalog::catalog_path(root);
    let connection = catalog::open_catalog_reader(&catalog_path)?;
    let relative_path = connection
        .query_row(
            "SELECT relative_path FROM assets WHERE id=?1",
            [asset_id],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    let Some(relative_path) = relative_path else {
        return Ok(());
    };
    analyze_asset_with_candidate(
        root,
        AnalysisCandidate {
            asset_id,
            relative_path,
        },
        engine,
        pipeline,
        admission,
        permit_scope,
        cancelled,
        progress,
    )
}

pub(super) fn claim_analysis_state(
    connection: &Connection,
    asset_id: i64,
    worker_id: &str,
    source: AnalyzedSourceIdentity<'_>,
) -> Result<bool> {
    connection.execute(
        "INSERT INTO face_analysis_state(asset_id, detector_model_id, recognizer_model_id,
           decoder_model_id, source_size, source_modified_ns, source_fingerprint, status,
           attempts, worker_id, lease_expires_at, failure_class, updated_at)
         VALUES(?1, ?2, 'sface-2021dec', ?3, ?4, ?5, ?6, 'running', 0, ?7,
                datetime('now', '+30 minutes'), NULL, datetime('now'))
         ON CONFLICT(asset_id) DO UPDATE SET status='running', worker_id=excluded.worker_id,
           attempts=CASE WHEN face_analysis_state.detector_model_id<>excluded.detector_model_id
                    OR face_analysis_state.recognizer_model_id<>excluded.recognizer_model_id
                    OR face_analysis_state.decoder_model_id<>excluded.decoder_model_id
                    OR face_analysis_state.source_size<>excluded.source_size
                    OR face_analysis_state.source_modified_ns<>excluded.source_modified_ns
                    OR face_analysis_state.source_fingerprint<>excluded.source_fingerprint
                  THEN 0 ELSE face_analysis_state.attempts END,
           detector_model_id=excluded.detector_model_id,
           recognizer_model_id=excluded.recognizer_model_id,
           decoder_model_id=excluded.decoder_model_id, source_size=excluded.source_size,
           source_modified_ns=excluded.source_modified_ns,
           source_fingerprint=excluded.source_fingerprint,
           lease_expires_at=datetime('now', '+30 minutes'), error=NULL,
           failure_class=NULL, retry_after=NULL, updated_at=datetime('now')
         WHERE face_analysis_state.detector_model_id<>excluded.detector_model_id
            OR face_analysis_state.recognizer_model_id<>excluded.recognizer_model_id
            OR face_analysis_state.decoder_model_id<>excluded.decoder_model_id
            OR face_analysis_state.source_size<>excluded.source_size
            OR face_analysis_state.source_modified_ns<>excluded.source_modified_ns
            OR face_analysis_state.source_fingerprint<>excluded.source_fingerprint
            OR face_analysis_state.status='pending'
            OR (face_analysis_state.status='error' AND face_analysis_state.failure_class='transient'
                AND (face_analysis_state.retry_after IS NULL
                     OR face_analysis_state.retry_after<=datetime('now')))
            OR (face_analysis_state.status='running' AND
                (face_analysis_state.lease_expires_at IS NULL
                 OR face_analysis_state.lease_expires_at<=datetime('now'))) ",
        params![
            asset_id,
            ANALYSIS_MODEL_ID,
            DECODER_MODEL_ID,
            source.size,
            source.modified_ns,
            source.fingerprint,
            worker_id
        ],
    )?;
    Ok(connection.changes() != 0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn analyze_asset_with_candidate(
    root: &Path,
    candidate: AnalysisCandidate,
    engine: &mut FaceEngine,
    pipeline: &RenderPipeline,
    admission: &MaintenanceAdmission,
    permit_scope: &mut Option<JobPermitScope<'_>>,
    cancelled: &Arc<AtomicBool>,
    progress: AnalysisProgress<'_>,
) -> Result<()> {
    let AnalysisCandidate {
        asset_id,
        relative_path,
    } = candidate;
    if cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    let catalog_path = catalog::catalog_path(root);
    let connection =
        catalog::open_catalog_writer(&catalog_path, catalog::DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    let path = root.join(catalog::decode_relative_path(&relative_path)?);
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) => {
            let _ = persist_inventory_transient_failure(&connection, asset_id, "source-io-failed");
            return Err(error)
                .with_context(|| format!("read source identity for {}", path.display()));
        }
    };
    let source_size = metadata.len().min(i64::MAX as u64) as i64;
    let source_modified_ns = catalog::modified_ns(&metadata);
    // The inventory pass verified this file's content fingerprint moments
    // ago; when its recorded size and mtime still match, reuse that
    // fingerprint instead of re-reading (and re-hashing) the whole file per
    // analysis. Any mismatch falls back to the full content hash, and the
    // existing inventory-currency check defers the asset.
    let inventory_row: Option<(i64, i64, Vec<u8>)> = connection
        .query_row(
            "SELECT source_size, source_modified_ns, source_fingerprint
             FROM analysis_asset_inventory WHERE asset_id=?1 AND decoder_model_id=?2",
            params![asset_id, DECODER_MODEL_ID],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    // A NULL/malformed stored fingerprint degrades to the hashing fallback
    // instead of failing the asset permanently.
    let identity_matches_inventory =
        inventory_row
            .as_ref()
            .and_then(|(stored_size, stored_modified, fingerprint)| {
                let fingerprint: [u8; 32] = fingerprint.as_slice().try_into().ok()?;
                (*stored_size == source_size && *stored_modified == source_modified_ns)
                    .then_some(fingerprint)
            });
    let (source_identity, inventory_current) = if let Some(fingerprint) = identity_matches_inventory
    {
        (
            catalog::SourceContentIdentity {
                size: source_size,
                modified_ns: source_modified_ns,
                fingerprint,
            },
            true,
        )
    } else {
        let identity = {
            let _disk_permit = if let Some(scope) = permit_scope.as_ref() {
                let Some(permit) = scope.broker.acquire(
                    ResourceKind::DiskIo,
                    TaskPriority::Maintenance,
                    cancelled,
                ) else {
                    return Ok(());
                };
                Some(permit)
            } else {
                None
            };
            catalog::stable_content_identity(&path)?
        };
        let inventory_current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM analysis_asset_inventory WHERE asset_id=?1
               AND source_size=?2 AND source_modified_ns=?3 AND decoder_model_id=?4
               AND source_fingerprint=?5)",
            params![
                asset_id,
                identity.size,
                identity.modified_ns,
                DECODER_MODEL_ID,
                identity.fingerprint.as_slice()
            ],
            |row| row.get(0),
        )?;
        (identity, inventory_current)
    };
    let source_fingerprint = source_identity.fingerprint;
    if source_size as u64 > ANALYSIS_MAX_SOURCE_BYTES {
        defer_identity_mismatch(
            &connection,
            asset_id,
            source_size,
            source_modified_ns,
            &source_fingerprint,
            "source exceeds the face-analysis byte budget",
        )?;
        return Ok(());
    }
    if !inventory_current {
        defer_identity_mismatch(
            &connection,
            asset_id,
            source_size,
            source_modified_ns,
            &source_fingerprint,
            "filesystem identity differs from inventory; waiting for inventory refresh",
        )?;
        return Ok(());
    }
    let worker_id = format!(
        "{:?}-{}",
        std::thread::current().id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |value| value.as_nanos())
    );
    let claimed = claim_analysis_state(
        &connection,
        asset_id,
        &worker_id,
        AnalyzedSourceIdentity {
            size: source_size,
            modified_ns: source_modified_ns,
            fingerprint: &source_fingerprint,
            path: Some(&path),
        },
    )?;
    if !claimed {
        return Ok(());
    }
    let _claim_guard = ClaimGuard {
        connection: &connection,
        asset_id,
        worker_id: &worker_id,
        source_size,
        source_modified_ns,
        source_fingerprint: source_fingerprint.to_vec(),
    };
    if !checkpoint_analysis(admission, permit_scope, cancelled) {
        return Ok(());
    }
    if !reach_analysis_stage(
        progress.display,
        progress.hooks,
        FaceAnalysisStage::Decoding,
        cancelled,
    ) {
        return Ok(());
    }
    // Release any outer CPU permit before `render_analysis`, which acquires
    // its own `Cpu` (and `RawDecode` for RAW) permits from the same broker.
    if let Some(scope) = permit_scope.as_mut() {
        scope.release();
    }
    let analysis = pipeline
        .render_analysis(
            RenderInvocation {
                path: path.clone(),
                // A dedicated bounded analysis derivative avoids retaining a
                // full-resolution raster in the inference job. Normalized
                // face coordinates remain invariant under this resize.
                variant: RenderVariant::Preview {
                    max_width: ANALYSIS_MAX_DIMENSION,
                    max_height: ANALYSIS_MAX_DIMENSION,
                },
                render_identity: RenderIdentity {
                    recipe_digest: source_fingerprint,
                    ..RenderIdentity::default()
                },
                recipe: None,
                priority: TaskPriority::Maintenance,
                durable_cache_write: false,
            },
            cancelled,
        )
        .map_err(|error| anyhow::anyhow!("decode {} for face analysis: {error}", path.display()))
        .and_then(|image| {
            anyhow::ensure!(
                u64::from(image.image.width()) * u64::from(image.image.height())
                    <= u64::from(ANALYSIS_MAX_DIMENSION).pow(2),
                "analysis decoder exceeded its pixel budget"
            );
            if !checkpoint_analysis(admission, permit_scope, cancelled) {
                return Ok(None);
            }
            if cancelled.load(Ordering::Acquire) {
                return Ok(None);
            }
            let inverse = image
                .metadata
                .face_transform
                .and_then(|transform| transform.inverse())
                .context("decoder returned a non-invertible face coordinate transform")?;
            if !reach_analysis_stage(
                progress.display,
                progress.hooks,
                FaceAnalysisStage::Detecting,
                cancelled,
            ) {
                return Ok(None);
            }
            if let Some(scope) = permit_scope.as_mut()
                && !scope.ensure_acquired(cancelled)
            {
                return Ok(None);
            }
            progress.hooks.inference_started();
            let detections = engine.detect(&image.image)?;
            progress.hooks.inference_completed();
            if cancelled.load(Ordering::Acquire) {
                return Ok(None);
            }
            let mut results = Vec::with_capacity(detections.len());
            if !reach_analysis_stage(
                progress.display,
                progress.hooks,
                FaceAnalysisStage::Embedding,
                cancelled,
            ) {
                return Ok(None);
            }
            let image_w = image.image.width() as f32;
            let image_h = image.image.height() as f32;
            for detection in detections {
                if !checkpoint_analysis(admission, permit_scope, cancelled) {
                    return Ok(None);
                }
                if cancelled.load(Ordering::Acquire) {
                    return Ok(None);
                }
                if !face_meets_min_analysis_size(&detection, image_w, image_h) {
                    continue;
                }
                let embedding = engine.embedding(&image.image, &detection)?;
                let canonical = DetectedFace {
                    bounds: inverse
                        .bounds(detection.bounds)
                        .map(|value| value.clamp(0.0, 1.0)),
                    landmarks: detection.landmarks.map(|point| {
                        inverse
                            .mapped_point(point)
                            .map(|value| value.clamp(0.0, 1.0))
                    }),
                    confidence: detection.confidence,
                };
                if canonical.bounds[0] < canonical.bounds[2]
                    && canonical.bounds[1] < canonical.bounds[3]
                {
                    results.push((canonical, embedding));
                }
            }
            Ok(Some(results))
        });
    if let Some(scope) = permit_scope.as_mut() {
        scope.release();
    }
    match analysis {
        Ok(Some(results)) => {
            if !cancelled.load(Ordering::Acquire) {
                if !checkpoint_analysis(admission, permit_scope, cancelled) {
                    return Ok(());
                }
                if !reach_analysis_stage(
                    progress.display,
                    progress.hooks,
                    FaceAnalysisStage::Reconciling,
                    cancelled,
                ) || !reach_analysis_stage(
                    progress.display,
                    progress.hooks,
                    FaceAnalysisStage::Committing,
                    cancelled,
                ) {
                    return Ok(());
                }
                // `store_analysis` verifies the full content identity before
                // acquiring SQLite's `BEGIN IMMEDIATE` write lock; if the
                // source changed on disk, reset the claim to pending rather
                // than recording an error.
                let stored = store_analysis_with_broker(
                    &connection,
                    asset_id,
                    AnalyzedSourceIdentity {
                        size: source_size,
                        modified_ns: source_modified_ns,
                        fingerprint: &source_fingerprint,
                        path: Some(&path),
                    },
                    &worker_id,
                    &results,
                    cancelled,
                    permit_scope.as_ref().map(|scope| scope.broker),
                );
                if !cancelled.load(Ordering::Acquire)
                    && let Err(error) = stored
                {
                    if error
                        .to_string()
                        .contains("source identity changed before face-analysis commit")
                    {
                        connection.execute(
                            "UPDATE face_analysis_state SET status='pending', worker_id=NULL,
                             lease_expires_at=NULL, updated_at=datetime('now') WHERE asset_id=?1
                             AND worker_id=?2 AND source_size=?3 AND source_modified_ns=?4
                             AND source_fingerprint=?5",
                            params![
                                asset_id,
                                worker_id,
                                source_size,
                                source_modified_ns,
                                source_fingerprint.as_slice()
                            ],
                        )?;
                        return Ok(());
                    }
                    return Err(error);
                }
            }
        }
        Ok(None) => {}
        Err(error) => {
            let (category, class) = analysis_error_category(&error);
            record_analysis_failure(
                &connection,
                asset_id,
                &worker_id,
                AnalyzedSourceIdentity {
                    size: source_size,
                    modified_ns: source_modified_ns,
                    fingerprint: &source_fingerprint,
                    path: Some(&path),
                },
                AnalysisFailure { category, class },
            )?;
        }
    }
    Ok(())
}

pub(super) fn analysis_error_category(
    error: &anyhow::Error,
) -> (&'static str, AnalysisFailureClass) {
    let message = error.to_string().to_ascii_lowercase();
    if message.contains("unsupported") {
        ("unsupported-format", AnalysisFailureClass::Deterministic)
    } else if message.contains("allocation budget")
        || message.contains("memory budget")
        || message.contains("pixel budget")
    {
        ("source-exceeds-budget", AnalysisFailureClass::Deterministic)
    } else if message.contains("corrupt")
        || message.contains("invalid image")
        || message.contains("non-invertible")
    {
        ("source-decode-failed", AnalysisFailureClass::Deterministic)
    } else if message.contains("model") || message.contains("onnx") {
        ("inference-model-failed", AnalysisFailureClass::Transient)
    } else if message.contains("decode") || message.contains("source identity") {
        ("source-io-failed", AnalysisFailureClass::Transient)
    } else {
        ("analysis-failed", AnalysisFailureClass::Transient)
    }
}

pub(super) fn face_meets_min_analysis_size(
    face: &DetectedFace,
    image_width: f32,
    image_height: f32,
) -> bool {
    let face_w = (face.bounds[2] - face.bounds[0]) * image_width;
    let face_h = (face.bounds[3] - face.bounds[1]) * image_height;
    face_w >= MIN_ANALYSIS_FACE_PIXELS && face_h >= MIN_ANALYSIS_FACE_PIXELS
}

#[cfg(test)]
pub(super) fn store_analysis(
    connection: &Connection,
    asset_id: i64,
    source: AnalyzedSourceIdentity<'_>,
    worker_id: &str,
    results: &[(DetectedFace, Vec<f32>)],
    cancelled: &AtomicBool,
) -> Result<()> {
    store_analysis_with_broker(
        connection, asset_id, source, worker_id, results, cancelled, None,
    )
}

pub(super) fn store_analysis_with_broker(
    connection: &Connection,
    asset_id: i64,
    source: AnalyzedSourceIdentity<'_>,
    worker_id: &str,
    results: &[(DetectedFace, Vec<f32>)],
    cancelled: &AtomicBool,
    broker: Option<&ResourceBroker>,
) -> Result<()> {
    let AnalyzedSourceIdentity {
        size: source_size,
        modified_ns: source_modified_ns,
        fingerprint: source_fingerprint,
        path: source_path,
    } = source;
    // Revalidate source size, mtime, and content fingerprint before acquiring
    // SQLite's write lock so in-place edits that preserve size and mtime cannot
    // commit stale analysis, without holding the write lock during hashing.
    if let Some(source_path) = source_path {
        let current = {
            let _disk_permit = if let Some(broker) = broker {
                let Some(permit) =
                    broker.acquire(ResourceKind::DiskIo, TaskPriority::Maintenance, cancelled)
                else {
                    return Ok(());
                };
                Some(permit)
            } else {
                None
            };
            catalog::stable_content_identity(source_path)?
        };
        if current.size != source_size
            || current.modified_ns != source_modified_ns
            || current.fingerprint.as_slice() != source_fingerprint
        {
            bail!("source identity changed before face-analysis commit");
        }
    }
    connection.execute("BEGIN IMMEDIATE", [])?;
    let result = (|| {
        if let Some(source_path) = source_path {
            let metadata = std::fs::metadata(source_path)?;
            let current_size = i64::try_from(metadata.len())
                .context("source file length exceeds SQLite integer range")?;
            let current_modified_ns = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
                .unwrap_or(0);
            if current_size != source_size || current_modified_ns != source_modified_ns {
                bail!("source identity changed before face-analysis commit");
            }
        }
        let identity_is_current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM analysis_asset_inventory
               WHERE asset_id=?1 AND source_size=?2 AND source_modified_ns=?3
                 AND decoder_model_id=?4 AND source_fingerprint=?5)",
            params![
                asset_id,
                source_size,
                source_modified_ns,
                DECODER_MODEL_ID,
                source_fingerprint
            ],
            |row| row.get(0),
        )?;
        if !identity_is_current {
            bail!("source identity changed before face-analysis commit");
        }
        let owns_claim: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM face_analysis_state WHERE asset_id=?1
               AND status='running' AND worker_id=?2 AND detector_model_id=?3
               AND recognizer_model_id='sface-2021dec' AND decoder_model_id=?4
               AND source_size=?5 AND source_modified_ns=?6
               AND source_fingerprint=?7
               AND lease_expires_at>datetime('now'))",
            params![
                asset_id,
                worker_id,
                ANALYSIS_MODEL_ID,
                DECODER_MODEL_ID,
                source_size,
                source_modified_ns,
                source_fingerprint
            ],
            |row| row.get(0),
        )?;
        if !owns_claim {
            bail!("face-analysis claim is stale or owned by another worker");
        }
        let existing = {
            let mut query = connection.prepare(
                "SELECT face.id, face.left, face.top, face.right, face.bottom,
                        face.provenance, embedding.landmarks
                   FROM faces face
                   LEFT JOIN face_embeddings embedding
                     ON embedding.face_id=face.id AND embedding.model_id='sface-2021dec'
                  WHERE face.asset_id=?1
                    AND face.provenance IN ('lightroom', 'rekesz')
                    AND face.retired=0",
            )?;
            let rows = query.query_map([asset_id], |row| {
                let provenance = row.get::<_, String>(5)?;
                let landmarks = match row.get::<_, Option<Vec<u8>>>(6)? {
                    None => StoredLandmarks::Missing,
                    Some(bytes) => decode_stored_landmarks(&bytes)
                        .map_or(StoredLandmarks::Invalid, StoredLandmarks::Valid),
                };
                Ok(ReconciliationFace {
                    id: row.get(0)?,
                    bounds: [row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?],
                    provenance: FaceProvenance::parse(&provenance),
                    landmarks,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let detections = results.iter().map(|(face, _)| face).collect::<Vec<_>>();
        let reconciled = conservative_reconciliation(&detections, &existing);
        let mut reconciliation_conflicts = 0_i64;
        let mut matched_existing = Vec::new();
        for (index, (face, embedding)) in results.iter().enumerate() {
            if cancelled.load(Ordering::Acquire) {
                bail!("face analysis cancelled before commit");
            }
            let face_id = if let ReconciliationMatch::Reuse(face_id) = &reconciled[index] {
                let face_id = *face_id;
                matched_existing.push(face_id);
                connection.execute(
                    "UPDATE faces SET left=?1, top=?2, right=?3, bottom=?4,
                       detector_model_id=?5, detection_confidence=?6, retired=0,
                       updated_at=datetime('now') WHERE id=?7 AND provenance='rekesz'",
                    params![
                        face.bounds[0],
                        face.bounds[1],
                        face.bounds[2],
                        face.bounds[3],
                        ANALYSIS_MODEL_ID,
                        face.confidence,
                        face_id
                    ],
                )?;
                connection.execute(
                    "UPDATE faces SET detector_model_id=?1, detection_confidence=?2,
                       updated_at=datetime('now') WHERE id=?3 AND provenance!='rekesz'",
                    params![ANALYSIS_MODEL_ID, face.confidence, face_id],
                )?;
                face_id
            } else if let ReconciliationMatch::Conflict(face_ids) = &reconciled[index] {
                reconciliation_conflicts += 1;
                matched_existing.extend(face_ids.iter().copied());
                continue;
            } else {
                connection.execute(
                    "INSERT INTO faces(asset_id, provenance, source_key, left, top, right, bottom, \
                                       origin, ignored, retired, detector_model_id,
                                       detection_confidence, updated_at) \
                     VALUES(?1, 'rekesz', 'detected:' || lower(hex(randomblob(16))),
                            ?2, ?3, ?4, ?5, 'rekesz-detected', 0, 0, ?6, ?7, datetime('now'))",
                    params![asset_id, face.bounds[0], face.bounds[1], face.bounds[2],
                        face.bounds[3], ANALYSIS_MODEL_ID, face.confidence],
                )?;
                connection.last_insert_rowid()
            };
            if !matched_existing.contains(&face_id) {
                matched_existing.push(face_id);
            }
            let bytes: Vec<u8> = embedding
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            let landmarks: Vec<u8> = face
                .landmarks
                .iter()
                .flatten()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            connection.execute(
                "INSERT INTO face_embeddings(face_id, model_id, dimensions, vector, landmarks,
                                               source_size, source_modified_ns,
                                               source_fingerprint, created_at) \
                 VALUES(?1, 'sface-2021dec', ?2, ?3, ?4, ?5, ?6, ?7, datetime('now')) \
                 ON CONFLICT(face_id, model_id) DO UPDATE SET dimensions=excluded.dimensions, \
                    vector=excluded.vector, landmarks=excluded.landmarks,
                    source_size=excluded.source_size,
                    source_modified_ns=excluded.source_modified_ns,
                    source_fingerprint=excluded.source_fingerprint,
                    created_at=excluded.created_at",
                params![
                    face_id,
                    embedding.len() as i64,
                    bytes,
                    landmarks,
                    source_size,
                    source_modified_ns,
                    source_fingerprint
                ],
            )?;
            let confirmed_people = effective_confirmed_people(connection, face_id)?;
            catalog::recognition::enqueue_refresh_for_models_in_connection(
                connection,
                &["sface-2021dec".to_owned()],
                &confirmed_people,
                &[face_id],
            )?;
        }
        let stale = existing
            .iter()
            .map(|face| face.id)
            .filter(|face_id| !matched_existing.contains(face_id))
            .collect::<Vec<_>>();
        for face_id in stale {
            // Retain imported data and durable local decisions. Only derived
            // Rekesz inference artifacts become stale with a new detector run.
            connection.execute(
                "DELETE FROM face_assignments WHERE face_id=?1
                   AND provenance='rekesz' AND kind='suggested'",
                [face_id],
            )?;
            let confirmed_people = effective_confirmed_people(connection, face_id)?;
            let embedding_models = {
                let mut query =
                    connection.prepare("SELECT model_id FROM face_embeddings WHERE face_id=?1")?;
                query
                    .query_map([face_id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for model_id in embedding_models {
                catalog::recognition::enqueue_refresh_for_models_in_connection(
                    connection,
                    &[model_id],
                    &confirmed_people,
                    &[face_id],
                )?;
            }
            connection.execute("DELETE FROM face_embeddings WHERE face_id=?1", [face_id])?;
            connection.execute(
                "UPDATE faces SET retired=1, updated_at=datetime('now')
                   WHERE id=?1 AND provenance='rekesz' AND origin!='rekesz-manual'
                     AND NOT EXISTS (SELECT 1 FROM face_assignments assignment
                         WHERE assignment.face_id=faces.id AND assignment.provenance='rekesz'
                           AND assignment.kind='confirmed')",
                [face_id],
            )?;
        }
        if reconciliation_conflicts == 0 {
            connection.execute(
                "DELETE FROM face_reconciliation_conflicts WHERE asset_id=?1",
                [asset_id],
            )?;
        } else {
            connection.execute(
                "INSERT INTO face_reconciliation_conflicts(asset_id, detector_model_id,
                    conflict_count, updated_at)
                 VALUES(?1, ?2, ?3, datetime('now'))
                 ON CONFLICT(asset_id) DO UPDATE SET detector_model_id=excluded.detector_model_id,
                    conflict_count=excluded.conflict_count, updated_at=excluded.updated_at",
                params![asset_id, ANALYSIS_MODEL_ID, reconciliation_conflicts],
            )?;
        }
        connection.execute(
            "INSERT INTO face_analysis_state(asset_id, detector_model_id, recognizer_model_id, \
                                              decoder_model_id, source_size, \
                                              source_modified_ns, source_fingerprint, \
                                              status, attempts, error, failure_class, updated_at) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'complete', 0, NULL, NULL, datetime('now')) \
             ON CONFLICT(asset_id) DO UPDATE SET status='complete', error=NULL, failure_class=NULL, \
                attempts=0, detector_model_id=excluded.detector_model_id, \
                recognizer_model_id=excluded.recognizer_model_id, \
                decoder_model_id=excluded.decoder_model_id, \
                source_size=excluded.source_size, source_modified_ns=excluded.source_modified_ns, \
                source_fingerprint=excluded.source_fingerprint, \
                worker_id=NULL, lease_expires_at=NULL, retry_after=NULL, updated_at=excluded.updated_at",
            params![
                asset_id,
                ANALYSIS_MODEL_ID,
                catalog::recognition::PRODUCTION_SFACE_MODEL_ID,
                DECODER_MODEL_ID,
                source_size,
                source_modified_ns,
                source_fingerprint
            ],
        )?;
        Ok::<_, anyhow::Error>(())
    })();
    if result.is_ok() {
        connection.execute("COMMIT", [])?;
    } else {
        let _ = connection.execute("ROLLBACK", []);
    }
    result
}

fn effective_confirmed_people(connection: &Connection, face_id: i64) -> Result<Vec<i64>> {
    let mut query = connection.prepare(
        "SELECT person_id FROM effective_confirmations WHERE face_id=?1 ORDER BY person_id",
    )?;
    Ok(query
        .query_map([face_id], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

#[cfg(test)]
pub(crate) fn store_test_analysis(
    root: &Path,
    asset_id: i64,
    bounds: [f32; 4],
    landmarks: [[f32; 2]; 5],
) -> Result<()> {
    let connection = catalog::open_catalog_writer(
        &catalog::catalog_path(root),
        catalog::DEFAULT_CATALOG_BUSY_TIMEOUT,
    )?;
    let identity: (i64, i64, Vec<u8>, Vec<u8>) = connection.query_row(
        "SELECT inventory.source_size, inventory.source_modified_ns,
                inventory.source_fingerprint, asset.relative_path
           FROM analysis_asset_inventory inventory JOIN assets asset ON asset.id=inventory.asset_id
          WHERE inventory.asset_id=?1",
        [asset_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let source_path = root.join(catalog::decode_relative_path(&identity.3)?);
    connection.execute(
        "UPDATE face_analysis_state SET status='running', worker_id='catalog-integration-test',
         lease_expires_at=datetime('now', '+30 minutes') WHERE asset_id=?1",
        [asset_id],
    )?;
    store_analysis(
        &connection,
        asset_id,
        AnalyzedSourceIdentity {
            size: identity.0,
            modified_ns: identity.1,
            fingerprint: &identity.2,
            path: Some(&source_path),
        },
        "catalog-integration-test",
        &[(
            DetectedFace {
                bounds,
                landmarks,
                confidence: 0.95,
            },
            vec![1.0, 0.0],
        )],
        &AtomicBool::new(false),
    )
}

#[cfg(test)]
pub(crate) fn record_test_analysis_failure(
    root: &Path,
    asset_id: i64,
    deterministic: bool,
) -> Result<()> {
    let connection = catalog::open_catalog_writer(
        &catalog::catalog_path(root),
        catalog::DEFAULT_CATALOG_BUSY_TIMEOUT,
    )?;
    let (size, modified_ns, fingerprint): (i64, i64, Vec<u8>) = connection.query_row(
        "SELECT source_size,source_modified_ns,source_fingerprint
           FROM analysis_asset_inventory WHERE asset_id=?1",
        [asset_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    connection.execute(
        "UPDATE face_analysis_state SET retry_after=datetime('now','-1 second')
           WHERE asset_id=?1 AND failure_class='transient'",
        [asset_id],
    )?;
    if !claim_analysis_state(
        &connection,
        asset_id,
        "catalog-failure-test",
        AnalyzedSourceIdentity {
            size,
            modified_ns,
            fingerprint: &fingerprint,
            path: None,
        },
    )? {
        bail!("test analysis row was not claimable");
    }
    record_analysis_failure(
        &connection,
        asset_id,
        "catalog-failure-test",
        AnalyzedSourceIdentity {
            size,
            modified_ns,
            fingerprint: &fingerprint,
            path: None,
        },
        AnalysisFailure {
            category: if deterministic {
                "unsupported-format"
            } else {
                "analysis-failed"
            },
            class: if deterministic {
                AnalysisFailureClass::Deterministic
            } else {
                AnalysisFailureClass::Transient
            },
        },
    )
}

pub(super) fn intersection_over_union(left: [f32; 4], right: [f32; 4]) -> f32 {
    let width = (left[2].min(right[2]) - left[0].max(right[0])).max(0.0);
    let height = (left[3].min(right[3]) - left[1].max(right[1])).max(0.0);
    let intersection = width * height;
    let left_area = (left[2] - left[0]).max(0.0) * (left[3] - left[1]).max(0.0);
    let right_area = (right[2] - right[0]).max(0.0) * (right[3] - right[1]).max(0.0);
    intersection / (left_area + right_area - intersection).max(f32::EPSILON)
}

#[derive(Clone, Copy)]
pub(super) struct ReconciliationFace {
    pub(super) id: i64,
    pub(super) bounds: [f32; 4],
    pub(super) provenance: FaceProvenance,
    pub(super) landmarks: StoredLandmarks,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum FaceProvenance {
    Lightroom,
    Rekesz,
}

impl FaceProvenance {
    fn parse(value: &str) -> Self {
        if value == "lightroom" {
            Self::Lightroom
        } else {
            Self::Rekesz
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum StoredLandmarks {
    Missing,
    Valid([[f32; 2]; 5]),
    Invalid,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ReconciliationMatch {
    Reuse(i64),
    Conflict(Vec<i64>),
    New,
}

pub(super) fn decode_stored_landmarks(bytes: &[u8]) -> Option<[[f32; 2]; 5]> {
    if bytes.len() != 5 * 2 * std::mem::size_of::<f32>() {
        return None;
    }
    let mut result = [[0.0_f32; 2]; 5];
    for (value, chunk) in result.iter_mut().flatten().zip(bytes.as_chunks::<4>().0) {
        *value = f32::from_le_bytes(*chunk);
        if !value.is_finite() {
            return None;
        }
    }
    Some(result)
}

fn landmarks_are_consistent(detection: &DetectedFace, existing: &ReconciliationFace) -> bool {
    let existing_landmarks = match existing.landmarks {
        StoredLandmarks::Missing => return existing.provenance == FaceProvenance::Lightroom,
        StoredLandmarks::Valid(landmarks) => landmarks,
        StoredLandmarks::Invalid => return false,
    };
    let width = (existing.bounds[2] - existing.bounds[0]).max(f32::EPSILON);
    let height = (existing.bounds[3] - existing.bounds[1]).max(f32::EPSILON);
    let diagonal = width.hypot(height);
    let normalized_rms = detection
        .landmarks
        .iter()
        .zip(existing_landmarks)
        .map(|(left, right)| (left[0] - right[0]).powi(2) + (left[1] - right[1]).powi(2))
        .sum::<f32>()
        / 5.0;
    let normalized_rms = normalized_rms.sqrt() / diagonal;
    normalized_rms.is_finite() && normalized_rms <= 0.15
}

// Calibration policy: 0.55 IoU tolerates the small detector jitter observed
// across supported decoders without joining adjacent faces. The independent
// quarter-diagonal center guard protects unequal/aspect-shifted boxes whose IoU
// alone can still be misleading. Boundary tests below lock both inclusive
// thresholds and representative scale/aspect cases.
pub(super) const RECONCILIATION_MIN_IOU: f32 = 0.55;
pub(super) const RECONCILIATION_MAX_CENTER_DISTANCE: f32 = 0.25;
// Lightroom face regions frequently include hair, chin, and shoulders, making
// them looser than YuNet's tight facial box. When all 5 detected landmarks fall
// inside a landmark-less Lightroom box with high containment (IoMin >= 0.65)
// and moderate IoU (>= 0.35), match them cleanly instead of creating duplicates.
const RECONCILIATION_LIGHTROOM_MIN_IOU: f32 = 0.35;
const RECONCILIATION_LIGHTROOM_MIN_IOMIN: f32 = 0.65;

pub(super) fn intersection_over_min(left: [f32; 4], right: [f32; 4]) -> f32 {
    let width = (left[2].min(right[2]) - left[0].max(right[0])).max(0.0);
    let height = (left[3].min(right[3]) - left[1].max(right[1])).max(0.0);
    let intersection = width * height;
    let left_area = (left[2] - left[0]).max(0.0) * (left[3] - left[1]).max(0.0);
    let right_area = (right[2] - right[0]).max(0.0) * (right[3] - right[1]).max(0.0);
    intersection / left_area.min(right_area).max(f32::EPSILON)
}

fn all_landmarks_inside_box(landmarks: &[[f32; 2]; 5], bounds: [f32; 4]) -> bool {
    landmarks.iter().all(|point| {
        point[0] >= bounds[0]
            && point[0] <= bounds[2]
            && point[1] >= bounds[1]
            && point[1] <= bounds[3]
    })
}

fn detection_matches_existing(detection: &DetectedFace, face: &ReconciliationFace) -> bool {
    if normalized_center_distance(detection.bounds, face.bounds)
        > RECONCILIATION_MAX_CENTER_DISTANCE
    {
        return false;
    }
    let iou = intersection_over_union(detection.bounds, face.bounds);
    if iou >= RECONCILIATION_MIN_IOU && landmarks_are_consistent(detection, face) {
        return true;
    }
    face.provenance == FaceProvenance::Lightroom
        && matches!(face.landmarks, StoredLandmarks::Missing)
        && iou >= RECONCILIATION_LIGHTROOM_MIN_IOU
        && intersection_over_min(detection.bounds, face.bounds)
            >= RECONCILIATION_LIGHTROOM_MIN_IOMIN
        && all_landmarks_inside_box(&detection.landmarks, face.bounds)
}

/// Reuses an existing row only when the overlap establishes an unambiguous
/// one-to-one relationship in both directions. A greedy best-match can attach
/// durable decisions to the wrong face when two detections overlap or their
/// detector ordering changes, so ambiguous rows deliberately become new faces.
pub(super) fn conservative_reconciliation(
    detections: &[&DetectedFace],
    existing: &[ReconciliationFace],
) -> Vec<ReconciliationMatch> {
    let detection_candidates = detections
        .iter()
        .map(|detection| {
            existing
                .iter()
                .enumerate()
                .filter(|(_, face)| detection_matches_existing(detection, face))
                .map(|(index, _)| index)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let cross_provenance_conflicts = detection_candidates
        .iter()
        .filter(|candidates| {
            candidates
                .iter()
                .any(|index| existing[*index].provenance == FaceProvenance::Lightroom)
                && candidates
                    .iter()
                    .any(|index| existing[*index].provenance == FaceProvenance::Rekesz)
        })
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>();

    detection_candidates
        .iter()
        .enumerate()
        .map(|(detection_index, candidates)| {
            if candidates
                .iter()
                .any(|index| cross_provenance_conflicts.contains(index))
            {
                return ReconciliationMatch::Conflict(
                    candidates.iter().map(|index| existing[*index].id).collect(),
                );
            }
            let [existing_index] = candidates.as_slice() else {
                return ReconciliationMatch::New;
            };
            let reverse_matches = detection_candidates
                .iter()
                .enumerate()
                .filter(|(_, other)| other.contains(existing_index))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            if reverse_matches.as_slice() == [detection_index] {
                ReconciliationMatch::Reuse(existing[*existing_index].id)
            } else {
                ReconciliationMatch::New
            }
        })
        .collect()
}

pub(super) fn normalized_center_distance(left: [f32; 4], right: [f32; 4]) -> f32 {
    let left_center = [(left[0] + left[2]) * 0.5, (left[1] + left[3]) * 0.5];
    let right_center = [(right[0] + right[2]) * 0.5, (right[1] + right[3]) * 0.5];
    let scale = (right[2] - right[0])
        .max(f32::EPSILON)
        .hypot((right[3] - right[1]).max(f32::EPSILON));
    (left_center[0] - right_center[0]).hypot(left_center[1] - right_center[1]) / scale
}
