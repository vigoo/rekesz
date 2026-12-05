//! Local, rebuildable face-recognition suggestions.
//!
//! Catalog-scale candidate retrieval uses a rebuildable in-memory HNSW index
//! over person centroids, followed by exact centroid and exemplar scoring of a
//! bounded shortlist. The persisted assignments remain the source of truth;
//! prototypes, the ANN graph, and suggestion metadata are derived caches.

use std::collections::{BTreeMap, HashMap, HashSet, hash_map::Entry};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use super::catalog_path;
use crate::scheduler::MaintenanceAdmission;
use anyhow::{Context, Result, bail};
use hnsw_rs::prelude::{DistCosine, Hnsw};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub use super::recognition_policy::RecognitionPolicy;
use super::recognition_policy::{
    MAX_SUB_CENTROIDS_PER_PERSON, accepted_margin, dot, multi_modal_centroids, normalize,
    select_diverse_exemplars,
};

pub const RECOGNITION_POLICY_VERSION: i64 = 2;
pub const PROTOTYPE_ALGORITHM_VERSION: i64 = 2;
pub const ANN_INDEX_VERSION: i64 = 1;
pub const PRODUCTION_SFACE_MODEL_ID: &str = "sface-2021dec";
const PRODUCTION_SFACE_MODEL_DIGEST: &str =
    "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79";
const PRODUCTION_SFACE_POLICY: &[u8] =
    include_bytes!("../../assets/face/sface_2021dec_policy_v1.json");

const MAX_PEOPLE: usize = 100_000;
const MAX_EXEMPLARS: usize = 250_000;
const MAX_EXEMPLARS_PER_PERSON: usize = 64;
const MAX_TRAINING_EXEMPLARS_PER_PERSON: usize = 1_024;
#[cfg(test)]
const MAX_INCREMENTAL_FACES: usize = 10_000;
const DEFAULT_REFRESH_BATCH: usize = 16;
const RESCORE_EXPANSION_BATCH: usize = 64;
const MAX_QUEUED_FACES: usize = 256;
const EXACT_SEARCH_LIMIT: usize = 256;
const ANN_CANDIDATES: usize = 128;
const ANN_EF_SEARCH: usize = 1_024;
const MAX_ANN_CANDIDATES: usize = 512;

#[derive(Deserialize)]
struct BundledPolicyArtifact {
    artifact_format: i64,
    policy_version: i64,
    prototype_algorithm_version: i64,
    model_id: String,
    model_sha256: String,
    calibration_report: CalibrationReport,
    license: PolicyLicense,
}

#[derive(Deserialize)]
struct CalibrationReport {
    operating_point: RecognitionPolicy,
}

#[derive(Deserialize)]
struct PolicyLicense {
    model: String,
    file: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CalibrationStatus {
    pub active: bool,
    pub policy_version: i64,
    pub artifact_digest: String,
}

fn semantic_policy_digest(
    model_id: &str,
    model_sha256: &str,
    policy_version: i64,
    prototype_algorithm_version: i64,
    policy: RecognitionPolicy,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"rekesz-recognition-policy-semantic-v1\0");
    hasher.update(model_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(model_sha256.as_bytes());
    hasher.update(b"\0");
    hasher.update(policy_version.to_le_bytes());
    hasher.update(prototype_algorithm_version.to_le_bytes());
    hasher.update(policy.absolute_threshold.to_bits().to_le_bytes());
    hasher.update(policy.nearest_exemplar_threshold.to_bits().to_le_bytes());
    hasher.update(policy.second_best_margin.to_bits().to_le_bytes());
    hasher.finalize().into()
}

pub fn production_policy_digest() -> String {
    bundled_production_policy()
        .map(|(_, digest)| hex::encode(digest))
        .expect("bundled SFace policy artifact must be valid")
}

fn bundled_production_policy() -> Result<(RecognitionPolicy, [u8; 32])> {
    static CACHED: OnceLock<Result<(RecognitionPolicy, [u8; 32]), String>> = OnceLock::new();
    match CACHED.get_or_init(|| compute_bundled_production_policy().map_err(|e| format!("{e:#}"))) {
        Ok(value) => Ok(*value),
        Err(message) => bail!("{message}"),
    }
}

fn compute_bundled_production_policy() -> Result<(RecognitionPolicy, [u8; 32])> {
    let artifact: BundledPolicyArtifact =
        serde_json::from_slice(PRODUCTION_SFACE_POLICY).context("parse bundled SFace policy")?;
    if artifact.artifact_format != 2
        || artifact.policy_version != RECOGNITION_POLICY_VERSION
        || artifact.prototype_algorithm_version != PROTOTYPE_ALGORITHM_VERSION
        || artifact.model_id != PRODUCTION_SFACE_MODEL_ID
        || artifact.model_sha256 != PRODUCTION_SFACE_MODEL_DIGEST
    {
        bail!("bundled SFace calibration policy is incompatible with this recognizer");
    }
    if artifact.license.model != "Apache-2.0" || artifact.license.file != "LICENSE-SFACE" {
        bail!("bundled SFace calibration policy license metadata is unexpected");
    }
    let policy = validate_policy_value(artifact.calibration_report.operating_point)?;
    let digest = semantic_policy_digest(
        &artifact.model_id,
        &artifact.model_sha256,
        artifact.policy_version,
        artifact.prototype_algorithm_version,
        policy,
    );
    Ok((policy, digest))
}

pub fn validate_production_calibration_artifact() -> Result<()> {
    bundled_production_policy().map(|_| ())
}

/// Installs the shipped, model-bound production policy (Balanced sensitivity)
/// if the catalog does not already contain matching model, version, and
/// threshold parameters.
pub fn ensure_production_calibration(root: &Path) -> Result<bool> {
    ensure_production_calibration_with_sensitivity(
        root,
        crate::config::FaceRecognitionSensitivity::Balanced,
    )
}

/// Installs the shipped, model-bound production policy for the chosen
/// `sensitivity` preset if the catalog does not already match it.
/// Upgrading only the metadata digest on an otherwise identical policy updates
/// `calibration_digest` in place without rescoring the catalog.
pub fn ensure_production_calibration_with_sensitivity(
    root: &Path,
    sensitivity: crate::config::FaceRecognitionSensitivity,
) -> Result<bool> {
    let (base_policy, _) = bundled_production_policy()?;
    let policy = match sensitivity {
        crate::config::FaceRecognitionSensitivity::Balanced => base_policy,
        other => validate_policy_value(other.policy())?,
    };
    let digest = semantic_policy_digest(
        PRODUCTION_SFACE_MODEL_ID,
        PRODUCTION_SFACE_MODEL_DIGEST,
        RECOGNITION_POLICY_VERSION,
        PROTOTYPE_ALGORITHM_VERSION,
        policy,
    );
    let connection = writable_connection(root)?;
    ensure_recognition_schema(&connection)?;
    let existing_digest: Option<Vec<u8>> = connection
        .query_row(
            "SELECT calibration_digest FROM recognition_policy_artifacts
             WHERE model_id=?1 AND policy_version=?2 AND prototype_algorithm_version=?3
               AND enabled=1
               AND absolute_threshold=?4 AND nearest_exemplar_threshold=?5
               AND second_best_margin=?6",
            params![
                PRODUCTION_SFACE_MODEL_ID,
                RECOGNITION_POLICY_VERSION,
                PROTOTYPE_ALGORITHM_VERSION,
                policy.absolute_threshold,
                policy.nearest_exemplar_threshold,
                policy.second_best_margin
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(stored) = existing_digest {
        if stored.as_slice() != digest.as_slice() {
            connection.execute(
                "UPDATE recognition_policy_artifacts
                 SET calibration_digest=?1, installed_at=datetime('now')
                 WHERE model_id=?2 AND policy_version=?3 AND prototype_algorithm_version=?4",
                params![
                    digest.as_slice(),
                    PRODUCTION_SFACE_MODEL_ID,
                    RECOGNITION_POLICY_VERSION,
                    PROTOTYPE_ALGORITHM_VERSION
                ],
            )?;
        }
        return Ok(false);
    }
    install_calibration_artifact(root, PRODUCTION_SFACE_MODEL_ID, policy, &digest)?;
    Ok(true)
}

pub fn production_calibration_status(connection: &Connection) -> Result<CalibrationStatus> {
    let (base_policy, base_digest) = bundled_production_policy()?;
    for sensitivity in crate::config::FaceRecognitionSensitivity::ALL {
        let policy = match sensitivity {
            crate::config::FaceRecognitionSensitivity::Balanced => base_policy,
            other => validate_policy_value(other.policy())?,
        };
        let digest = semantic_policy_digest(
            PRODUCTION_SFACE_MODEL_ID,
            PRODUCTION_SFACE_MODEL_DIGEST,
            RECOGNITION_POLICY_VERSION,
            PROTOTYPE_ALGORITHM_VERSION,
            policy,
        );
        let active: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM recognition_policy_artifacts
             WHERE model_id=?1 AND policy_version=?2 AND prototype_algorithm_version=?3
               AND calibration_digest=?4 AND enabled=1
               AND absolute_threshold=?5 AND nearest_exemplar_threshold=?6
               AND second_best_margin=?7)",
            params![
                PRODUCTION_SFACE_MODEL_ID,
                RECOGNITION_POLICY_VERSION,
                PROTOTYPE_ALGORITHM_VERSION,
                digest.as_slice(),
                policy.absolute_threshold,
                policy.nearest_exemplar_threshold,
                policy.second_best_margin
            ],
            |row| row.get(0),
        )?;
        if active {
            return Ok(CalibrationStatus {
                active: true,
                policy_version: RECOGNITION_POLICY_VERSION,
                artifact_digest: hex::encode(digest),
            });
        }
    }
    Ok(CalibrationStatus {
        active: false,
        policy_version: RECOGNITION_POLICY_VERSION,
        artifact_digest: hex::encode(base_digest),
    })
}

fn calibrated_policy(connection: &Connection, model_id: &str) -> Result<Option<RecognitionPolicy>> {
    if model_id == PRODUCTION_SFACE_MODEL_ID && !production_calibration_status(connection)?.active {
        return Ok(None);
    }
    connection
        .query_row(
            "SELECT absolute_threshold, nearest_exemplar_threshold, second_best_margin
             FROM recognition_policy_artifacts WHERE model_id=?1 AND policy_version=?2
               AND prototype_algorithm_version=?3 AND enabled=1
               AND length(calibration_digest)>=32",
            params![
                model_id,
                RECOGNITION_POLICY_VERSION,
                PROTOTYPE_ALGORITHM_VERSION
            ],
            |row| {
                Ok(RecognitionPolicy {
                    absolute_threshold: row.get(0)?,
                    nearest_exemplar_threshold: row.get(1)?,
                    second_best_margin: row.get(2)?,
                })
            },
        )
        .optional()?
        .map(validate_policy_value)
        .transpose()
}

fn validate_policy_value(policy: RecognitionPolicy) -> Result<RecognitionPolicy> {
    validate_policy(policy)?;
    Ok(policy)
}

#[derive(Debug)]
struct MaintenanceYield;

impl std::fmt::Display for MaintenanceYield {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("recognition refresh cancelled or preempted")
    }
}

impl std::error::Error for MaintenanceYield {}

fn is_yield_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<MaintenanceYield>())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct PrototypeSnapshotFingerprint {
    count: i64,
    sum_generation: i64,
    sum_person_id: i64,
}

impl PrototypeSnapshotFingerprint {
    fn from_prototypes(prototypes: &[Prototype]) -> Self {
        let mut sum_generation = 0_i64;
        let mut sum_person_id = 0_i64;
        for prototype in prototypes {
            sum_generation = sum_generation.wrapping_add(prototype.generation);
            sum_person_id = sum_person_id.wrapping_add(prototype.person_id);
        }
        Self {
            count: prototypes.len() as i64,
            sum_generation,
            sum_person_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecognitionSuggestion {
    pub face_id: i64,
    pub person_id: i64,
    pub score: f32,
    pub nearest_exemplar_score: f32,
    pub second_best_margin: f32,
    pub recognizer_model_id: String,
    pub prototype_generation: i64,
    pub policy_version: i64,
    pub ann_index_version: i64,
    pub scored_index_generation: i64,
    policy: RecognitionPolicy,
}

#[derive(Clone)]
struct Prototype {
    person_id: i64,
    generation: i64,
    centroid: Vec<f32>,
    sub_centroids: Vec<Vec<f32>>,
    exemplars: Vec<Vec<f32>>,
}

impl Prototype {
    fn modes(&self) -> &[Vec<f32>] {
        if self.sub_centroids.is_empty() {
            std::slice::from_ref(&self.centroid)
        } else {
            &self.sub_centroids
        }
    }
}

struct PrototypeIndex {
    version: i64,
    generation: i64,
    prototypes: Vec<Prototype>,
    ann: Option<Hnsw<'static, f32, DistCosine>>,
    ann_entries: Vec<usize>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PrototypeChange {
    Removed,
    Created,
    Updated { shifted: bool },
    Unchanged,
}

#[derive(Clone)]
enum IndexBuildOutcome {
    Ready(Arc<PrototypeIndex>),
    Yielded,
    Failed(Arc<str>),
}

struct IndexBuild {
    result: Mutex<Option<IndexBuildOutcome>>,
    wake: Condvar,
}

type IndexCache = HashMap<(PathBuf, String, i64), Arc<IndexBuild>>;
type ModelBuildKey = (PathBuf, String);
type ModelBuildGates = HashMap<ModelBuildKey, Arc<BuildGate>>;
static PROTOTYPE_INDEX_CACHE: OnceLock<Mutex<IndexCache>> = OnceLock::new();
static MODEL_BUILD_GATES: OnceLock<Mutex<ModelBuildGates>> = OnceLock::new();

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TestBuildPhase {
    SqlRows,
    HnswInsertions,
}

#[cfg(test)]
struct TestBuildHook {
    requested: TestBuildPhase,
    reached: Mutex<bool>,
    released: Mutex<bool>,
    wake: Condvar,
}

#[cfg(test)]
static TEST_BUILD_HOOKS: OnceLock<Mutex<HashMap<PathBuf, Arc<TestBuildHook>>>> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static ACTIVE_TEST_BUILD_HOOK: std::cell::RefCell<Option<Arc<TestBuildHook>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn signal_test_build_phase(hook: &TestBuildHook, phase: TestBuildPhase) {
    if hook.requested == phase {
        *hook
            .reached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        hook.wake.notify_all();
        let mut released = hook
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*released {
            released = hook
                .wake
                .wait(released)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

struct BuildGate {
    active: Mutex<bool>,
    wake: Condvar,
}

struct BuildPermit(Arc<BuildGate>);

impl Drop for BuildPermit {
    fn drop(&mut self) {
        let mut active = self
            .0
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active = false;
        self.0.wake.notify_all();
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    person_id: i64,
    generation: i64,
    centroid_score: f32,
    nearest_score: f32,
}

type CertifiedBestTwo = (Option<(usize, f32)>, Option<(usize, f32)>, usize);

fn writable_connection(root: &Path) -> Result<Connection> {
    super::open_catalog_writer(&catalog_path(root), super::DEFAULT_CATALOG_BUSY_TIMEOUT)
}

pub fn enqueue_refresh_in_connection(
    connection: &Connection,
    person_ids: &[i64],
    face_ids: &[i64],
) -> Result<()> {
    ensure_recognition_schema(connection)?;
    let model_ids = model_ids_in_connection(connection)?;
    enqueue_refresh_for_models_in_connection(connection, &model_ids, person_ids, face_ids)
}

pub(crate) fn model_ids_in_connection(connection: &Connection) -> Result<Vec<String>> {
    // Fast path: query the tiny metadata tables first; only fall back to
    // scanning the indexed `face_embeddings(model_id)` column when no policy
    // or index state has been installed yet.
    let mut query = connection.prepare(
        "SELECT model_id FROM recognition_policy_artifacts
         UNION SELECT model_id FROM recognition_index_state",
    )?;
    let mut model_ids = query
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if model_ids.is_empty() {
        let mut fallback = connection.prepare(
            "SELECT DISTINCT model_id FROM face_embeddings
             UNION SELECT DISTINCT model_id FROM person_prototypes",
        )?;
        model_ids = fallback
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    Ok(model_ids)
}

pub(crate) fn enqueue_refresh_for_models_in_connection(
    connection: &Connection,
    model_ids: &[String],
    person_ids: &[i64],
    face_ids: &[i64],
) -> Result<()> {
    ensure_recognition_schema(connection)?;
    for model_id in model_ids {
        for person_id in person_ids {
            enqueue_one(connection, "person", *person_id, model_id)?;
        }
        for face_id in face_ids {
            enqueue_one(connection, "face", *face_id, model_id)?;
        }
    }
    Ok(())
}

pub fn install_calibration_artifact(
    root: &Path,
    model_id: &str,
    policy: RecognitionPolicy,
    calibration_digest: &[u8],
) -> Result<()> {
    validate_policy(policy)?;
    if calibration_digest.len() < 32 {
        bail!("calibration artifact digest must contain at least 32 bytes");
    }
    let mut connection = writable_connection(root)?;
    ensure_recognition_schema(&connection)?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    transaction.execute(
        "INSERT INTO recognition_policy_artifacts(model_id, policy_version,
         prototype_algorithm_version, absolute_threshold, nearest_exemplar_threshold,
         second_best_margin, calibration_digest, enabled, installed_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, datetime('now'))
         ON CONFLICT(model_id) DO UPDATE SET policy_version=excluded.policy_version,
         prototype_algorithm_version=excluded.prototype_algorithm_version,
         absolute_threshold=excluded.absolute_threshold,
         nearest_exemplar_threshold=excluded.nearest_exemplar_threshold,
         second_best_margin=excluded.second_best_margin,
         calibration_digest=excluded.calibration_digest, enabled=1,
         installed_at=excluded.installed_at",
        params![
            model_id,
            RECOGNITION_POLICY_VERSION,
            PROTOTYPE_ALGORITHM_VERSION,
            policy.absolute_threshold,
            policy.nearest_exemplar_threshold,
            policy.second_best_margin,
            calibration_digest
        ],
    )?;
    transaction.execute(
        "INSERT INTO recognition_refresh_queue(entity_kind, entity_id, model_id, status,
                                                attempts, updated_at)
         SELECT 'person', person_id, ?1, 'pending', 0, datetime('now')
         FROM effective_confirmations GROUP BY person_id
         ON CONFLICT(entity_kind, entity_id, model_id) DO UPDATE SET status='pending', attempts=0,
         worker_id=NULL, lease_expires_at=NULL, retry_after=NULL, error=NULL,
         updated_at=excluded.updated_at",
        [model_id],
    )?;
    enqueue_global_rescore(&transaction, model_id)?;
    transaction.commit()?;
    Ok(())
}

fn enqueue_global_rescore(connection: &Connection, model_id: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO recognition_rescore_state(model_id, after_face_id, updated_at)
         VALUES(?1, 0, datetime('now'))
         ON CONFLICT(model_id) DO UPDATE SET after_face_id=0, updated_at=excluded.updated_at",
        [model_id],
    )?;
    enqueue_one(connection, "person", 0, model_id)
}

/// Claims and processes one small durable refresh batch. Failures are retained
/// with capped exponential retry; a crashed worker's lease becomes claimable.
pub fn process_pending_refresh_batch(
    root: &Path,
    worker_id: &str,
    admission: &MaintenanceAdmission,
    cancelled: &AtomicBool,
) -> Result<usize> {
    if worker_id.trim().is_empty() || worker_id.len() > 128 {
        bail!("recognition worker id must contain 1 to 128 characters");
    }
    let mut connection = writable_connection(root)?;
    ensure_recognition_schema(&connection)?;
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let rows = {
        let mut query = transaction.prepare(
            "SELECT id, entity_kind, entity_id, model_id FROM recognition_refresh_queue
             WHERE (status='pending' AND (retry_after IS NULL OR retry_after<=datetime('now')))
                OR (status='running' AND lease_expires_at<=datetime('now'))
             ORDER BY CASE WHEN entity_kind='person' AND entity_id>0 THEN 0
                           WHEN entity_kind='person' THEN 1 ELSE 2 END,
                      id LIMIT ?1",
        )?;
        query
            .query_map([DEFAULT_REFRESH_BATCH as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if rows.is_empty() {
        transaction.commit()?;
        return Ok(0);
    }
    for (id, _, _, _) in &rows {
        transaction.execute(
            "UPDATE recognition_refresh_queue SET status='running', worker_id=?2,
                 lease_expires_at=datetime('now', '+5 minutes'), attempts=attempts+1,
                 updated_at=datetime('now') WHERE id=?1",
            params![id, worker_id],
        )?;
    }
    transaction.commit()?;

    let mut processed = 0;
    let mut prototype_cache: HashMap<String, Arc<PrototypeIndex>> = HashMap::new();
    let mut policy_cache: HashMap<String, Option<RecognitionPolicy>> = HashMap::new();
    for (index, (id, kind, entity_id, model_id)) in rows.iter().enumerate() {
        if cancelled.load(Ordering::Acquire) || !admission.checkpoint(cancelled) {
            let remaining = rows[index..].iter().map(|row| row.0).collect::<Vec<_>>();
            release_claims_in(&connection, worker_id, &remaining)?;
            break;
        }
        let policy = if let Some(cached) = policy_cache.get(model_id) {
            *cached
        } else {
            let loaded = calibrated_policy(&connection, model_id)?;
            policy_cache.insert(model_id.clone(), loaded);
            loaded
        };
        let Some(policy) = policy else {
            // Automatic suggestions are intentionally inert until an explicit,
            // version-matching calibration artifact has been installed.
            finish_claims_in(&connection, worker_id, &[*id])?;
            processed += 1;
            continue;
        };
        let operation = match kind.as_str() {
            "person" if *entity_id == 0 => {
                prototype_cache.remove(model_id);
                RefreshOperation::Catalog
            }
            "person" => {
                prototype_cache.remove(model_id);
                RefreshOperation::Person(*entity_id)
            }
            "face" => {
                let loaded = if let Some(prototypes) = prototype_cache.get(model_id) {
                    Ok(prototypes.clone())
                } else {
                    cached_prototype_index(
                        root,
                        &connection,
                        model_id,
                        Some((admission, cancelled)),
                    )
                    .inspect(|value| {
                        prototype_cache.insert(model_id.clone(), value.clone());
                    })
                };
                match loaded {
                    Ok(prototypes) => match calculate_face_suggestion(
                        &connection,
                        *entity_id,
                        model_id,
                        policy,
                        prototypes.as_ref(),
                        admission,
                        cancelled,
                    ) {
                        Ok(suggestion) => RefreshOperation::Face(
                            *entity_id,
                            FaceCalculation {
                                suggestion,
                                policy,
                                ann_index_version: prototypes.version,
                                index_generation: prototypes.generation,
                                prototype_fingerprint:
                                    PrototypeSnapshotFingerprint::from_prototypes(
                                        &prototypes.prototypes,
                                    ),
                            },
                        ),
                        Err(ref error)
                            if cancelled.load(Ordering::Acquire) || is_yield_error(error) =>
                        {
                            let remaining =
                                rows[index..].iter().map(|row| row.0).collect::<Vec<_>>();
                            release_claims_in(&connection, worker_id, &remaining)?;
                            break;
                        }
                        Err(error) => {
                            fail_claim_in(&connection, worker_id, *id, &bounded_error(&error))?;
                            continue;
                        }
                    },
                    Err(ref error)
                        if cancelled.load(Ordering::Acquire) || is_yield_error(error) =>
                    {
                        let remaining = rows[index..].iter().map(|row| row.0).collect::<Vec<_>>();
                        release_claims_in(&connection, worker_id, &remaining)?;
                        break;
                    }
                    Err(error) => {
                        fail_claim_in(&connection, worker_id, *id, &bounded_error(&error))?;
                        continue;
                    }
                }
            }
            _ => {
                fail_claim_in(
                    &connection,
                    worker_id,
                    *id,
                    "invalid recognition queue entity kind",
                )?;
                continue;
            }
        };
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let still_owned: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM recognition_refresh_queue WHERE id=?1 AND worker_id=?2
             AND status='running' AND lease_expires_at>datetime('now'))",
            params![id, worker_id],
            |row| row.get(0),
        )?;
        if !still_owned {
            transaction.rollback()?;
            continue;
        }
        transaction.execute_batch("SAVEPOINT recognition_refresh")?;
        let result = match operation {
            RefreshOperation::Person(person_id) => {
                rebuild_person_prototype_in(&transaction, person_id, model_id).and_then(|change| {
                    // Always re-score faces currently carrying a Rekesz suggestion
                    // for this person so stale suggestions update immediately.
                    enqueue_suggested_faces_for_person(&transaction, person_id, model_id)?;
                    // Trigger a global rolling rescore only when a person's prototype
                    // was created, removed, or meaningfully shifted — avoiding
                    // catalog-wide rescore churn on minor confirmation refinements.
                    if matches!(
                        change,
                        PrototypeChange::Created
                            | PrototypeChange::Removed
                            | PrototypeChange::Updated { shifted: true }
                    ) {
                        enqueue_global_rescore(&transaction, model_id)?;
                    }
                    Ok(None)
                })
            }
            RefreshOperation::Catalog => {
                expand_global_rescore(&transaction, model_id).map(|_| None)
            }
            RefreshOperation::Face(face_id, calculation) => store_calculated_suggestion(
                &transaction,
                face_id,
                model_id,
                &calculation,
                *id,
                worker_id,
            ),
        };
        match result {
            Ok(_) => {
                transaction.execute_batch("RELEASE recognition_refresh")?;
                transaction.execute(
                    "DELETE FROM recognition_refresh_queue WHERE id=?1 AND worker_id=?2",
                    params![id, worker_id],
                )?;
                processed += 1;
            }
            Err(error) => {
                transaction.execute_batch(
                    "ROLLBACK TO recognition_refresh; RELEASE recognition_refresh",
                )?;
                let message = bounded_error(&error);
                transaction.execute(
                    "UPDATE recognition_refresh_queue SET status=CASE WHEN attempts>=5 THEN 'error'
                         ELSE 'pending' END, worker_id=NULL, lease_expires_at=NULL,
                         retry_after=CASE WHEN attempts>=5 THEN NULL ELSE datetime('now',
                             printf('+%d seconds', min(300, 1 << min(attempts, 8)))) END,
                         error=?3, updated_at=datetime('now') WHERE id=?1 AND worker_id=?2",
                    params![id, worker_id, message],
                )?;
            }
        }
        transaction.commit()?;
    }
    Ok(processed)
}

pub fn has_immediately_eligible_refresh_work(root: &Path) -> Result<bool> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(false);
    }
    let connection = super::open_catalog_reader(&path)?;
    let has_table: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='recognition_refresh_queue')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(false);
    }
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM recognition_refresh_queue
             WHERE (status='pending' AND (retry_after IS NULL OR retry_after<=datetime('now')))
                OR (status='running' AND lease_expires_at<=datetime('now')))",
            [],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

enum RefreshOperation {
    Person(i64),
    Catalog,
    Face(i64, FaceCalculation),
}

struct FaceCalculation {
    suggestion: Option<RecognitionSuggestion>,
    policy: RecognitionPolicy,
    ann_index_version: i64,
    index_generation: i64,
    prototype_fingerprint: PrototypeSnapshotFingerprint,
}

fn expand_global_rescore(connection: &Connection, model_id: &str) -> Result<usize> {
    let queued: i64 = connection.query_row(
        "SELECT count(*) FROM recognition_refresh_queue WHERE model_id=?1
         AND entity_kind='face' AND status IN ('pending','running')",
        [model_id],
        |row| row.get(0),
    )?;
    let capacity = MAX_QUEUED_FACES.saturating_sub(usize::try_from(queued).unwrap_or(usize::MAX));
    if capacity == 0 {
        enqueue_one(connection, "person", 0, model_id)?;
        return Ok(0);
    }
    let after: i64 = connection.query_row(
        "SELECT after_face_id FROM recognition_rescore_state WHERE model_id=?1",
        [model_id],
        |row| row.get(0),
    )?;
    let mut query = connection.prepare(
        "SELECT face.id FROM faces face
         JOIN assets asset ON asset.id=face.asset_id
         JOIN face_embeddings embedding ON embedding.face_id=face.id AND embedding.model_id=?1
         WHERE face.id>?2 AND face.ignored=0 AND face.locally_ignored=0 AND face.retired=0
           AND asset.missing_since IS NULL
           AND NOT EXISTS (SELECT 1 FROM effective_confirmations confirmation
                           WHERE confirmation.face_id=face.id)
         ORDER BY face.id LIMIT ?3",
    )?;
    let faces = query
        .query_map(
            params![
                model_id,
                after,
                capacity.min(RESCORE_EXPANSION_BATCH) as i64
            ],
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    drop(query);
    for face_id in &faces {
        connection.execute(
            "INSERT OR IGNORE INTO recognition_refresh_queue(entity_kind, entity_id, model_id,
             status, attempts, updated_at) VALUES('face', ?1, ?2, 'pending', 0, datetime('now'))",
            params![face_id, model_id],
        )?;
    }
    if let Some(last) = faces.last() {
        connection.execute(
            "UPDATE recognition_rescore_state SET after_face_id=?2, updated_at=datetime('now')
             WHERE model_id=?1",
            params![model_id, last],
        )?;
        enqueue_one(connection, "person", 0, model_id)?;
    } else {
        connection.execute(
            "DELETE FROM recognition_rescore_state WHERE model_id=?1",
            [model_id],
        )?;
    }
    Ok(faces.len())
}

fn fail_claim_in(connection: &Connection, worker_id: &str, id: i64, message: &str) -> Result<()> {
    connection.execute(
        "UPDATE recognition_refresh_queue SET status='error', worker_id=NULL,
         lease_expires_at=NULL, retry_after=NULL, error=?3, updated_at=datetime('now')
         WHERE id=?1 AND worker_id=?2",
        params![id, worker_id, message],
    )?;
    Ok(())
}

fn enqueue_one(connection: &Connection, kind: &str, entity_id: i64, model_id: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO recognition_refresh_queue(entity_kind, entity_id, model_id, status, updated_at)
         VALUES(?1, ?2, ?3, 'pending', datetime('now'))
         ON CONFLICT(entity_kind, entity_id, model_id) DO UPDATE SET status='pending', attempts=0,
             worker_id=NULL, lease_expires_at=NULL, retry_after=NULL, error=NULL,
             updated_at=excluded.updated_at",
        params![kind, entity_id, model_id],
    )?;
    Ok(())
}

fn release_claims_in(connection: &Connection, worker_id: &str, ids: &[i64]) -> Result<()> {
    for id in ids {
        connection.execute(
            "UPDATE recognition_refresh_queue SET status='pending', worker_id=NULL,
             lease_expires_at=NULL, retry_after=NULL, attempts=max(0, attempts-1)
             WHERE id=?1 AND worker_id=?2",
            params![id, worker_id],
        )?;
    }
    Ok(())
}

fn finish_claims_in(connection: &Connection, worker_id: &str, ids: &[i64]) -> Result<()> {
    for id in ids {
        connection.execute(
            "DELETE FROM recognition_refresh_queue WHERE id=?1 AND worker_id=?2",
            params![id, worker_id],
        )?;
    }
    Ok(())
}

fn bounded_error(error: &anyhow::Error) -> String {
    error.to_string().chars().take(500).collect()
}

fn enqueue_suggested_faces_for_person(
    connection: &Connection,
    person_id: i64,
    model_id: &str,
) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO recognition_refresh_queue(entity_kind, entity_id, model_id,
             status, attempts, updated_at)
         SELECT 'face', face_id, ?2, 'pending', 0, datetime('now')
         FROM face_assignments
         WHERE person_id=?1 AND provenance='rekesz' AND kind='suggested'",
        params![person_id, model_id],
    )?;
    Ok(())
}

#[cfg(test)]
fn rebuild_person_prototype(root: &Path, person_id: i64, model_id: &str) -> Result<bool> {
    let connection = writable_connection(root)?;
    ensure_recognition_schema(&connection)?;
    Ok(!matches!(
        rebuild_person_prototype_in(&connection, person_id, model_id)?,
        PrototypeChange::Removed | PrototypeChange::Unchanged
    ))
}

#[cfg(test)]
fn refresh_incremental(
    root: &Path,
    person_ids: &[i64],
    face_ids: &[i64],
    model_id: &str,
    policy: RecognitionPolicy,
) -> Result<Vec<RecognitionSuggestion>> {
    let connection = writable_connection(root)?;
    refresh_incremental_in_connection(&connection, person_ids, face_ids, model_id, policy)
}

/// Rebuilds only affected people and then re-scores explicitly affected faces
/// plus faces carrying now-stale suggestions for those people.
#[cfg(test)]
fn refresh_incremental_in_connection(
    connection: &Connection,
    person_ids: &[i64],
    face_ids: &[i64],
    model_id: &str,
    policy: RecognitionPolicy,
) -> Result<Vec<RecognitionSuggestion>> {
    validate_policy(policy)?;
    ensure_recognition_schema(connection)?;
    let mut people = person_ids.to_vec();
    people.sort_unstable();
    people.dedup();
    if people.len() > MAX_PEOPLE {
        bail!("recognition refresh exceeds the bounded person limit");
    }
    for person_id in &people {
        rebuild_person_prototype_in(connection, *person_id, model_id)?;
    }

    let mut faces = face_ids.to_vec();
    if !people.is_empty() {
        let mut query = connection.prepare(
            "SELECT DISTINCT face_id FROM face_assignments
             WHERE provenance='rekesz' AND kind='suggested'
               AND person_id IN (SELECT value FROM json_each(?1))",
        )?;
        let json = serde_json::to_string(&people)?;
        faces.extend(
            query
                .query_map([json], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?,
        );
    }
    faces.sort_unstable();
    faces.dedup();
    if faces.len() > MAX_INCREMENTAL_FACES {
        bail!("recognition refresh exceeds the bounded face limit");
    }

    let prototypes = load_prototypes(connection, model_id, None)?;
    let mut suggestions = Vec::new();
    for face_id in faces {
        if let Some(suggestion) =
            score_and_store_face(connection, face_id, model_id, policy, &prototypes)?
        {
            suggestions.push(suggestion);
        }
    }
    Ok(suggestions)
}

/// Scores a newly written embedding without rebuilding prototypes. Callers that
/// changed confirmations must use `refresh_incremental` first.
#[cfg(test)]
fn suggest_face_in_connection(
    connection: &Connection,
    face_id: i64,
    model_id: &str,
    policy: RecognitionPolicy,
) -> Result<Option<RecognitionSuggestion>> {
    validate_policy(policy)?;
    ensure_recognition_schema(connection)?;
    let prototypes = load_prototypes(connection, model_id, None)?;
    score_and_store_face(connection, face_id, model_id, policy, &prototypes)
}

fn ensure_recognition_schema(connection: &Connection) -> Result<()> {
    // Schema creation and compatibility belong to catalog initialization and
    // versioned migrations; maintenance hot paths never perform DDL.
    let has_stale_prototypes: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM person_prototypes WHERE algorithm_version<>?1)",
        [PROTOTYPE_ALGORITHM_VERSION],
        |row| row.get(0),
    )?;
    let has_stale_suggestions: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM recognition_suggestions
         WHERE prototype_algorithm_version<>?1 OR policy_version<>?2
            OR ann_index_version<>?3)",
        params![
            PROTOTYPE_ALGORITHM_VERSION,
            RECOGNITION_POLICY_VERSION,
            ANN_INDEX_VERSION
        ],
        |row| row.get(0),
    )?;
    if !has_stale_prototypes && !has_stale_suggestions {
        return Ok(());
    }
    let mut stale_models = Vec::new();
    if has_stale_prototypes {
        stale_models.extend(
            connection
                .prepare(
                    "SELECT DISTINCT model_id FROM person_prototypes WHERE algorithm_version<>?1",
                )?
                .query_map([PROTOTYPE_ALGORITHM_VERSION], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    if has_stale_suggestions {
        stale_models.extend(
            connection
                .prepare(
                    "SELECT DISTINCT recognizer_model_id FROM recognition_suggestions
                     WHERE prototype_algorithm_version<>?1 OR policy_version<>?2
                        OR ann_index_version<>?3",
                )?
                .query_map(
                    params![
                        PROTOTYPE_ALGORITHM_VERSION,
                        RECOGNITION_POLICY_VERSION,
                        ANN_INDEX_VERSION
                    ],
                    |row| row.get::<_, String>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    stale_models.sort();
    stale_models.dedup();
    if has_stale_suggestions {
        connection.execute(
            "DELETE FROM face_assignments WHERE provenance='rekesz' AND kind='suggested'
             AND EXISTS (SELECT 1 FROM recognition_suggestions stale
                         WHERE stale.face_id=face_assignments.face_id
                           AND stale.person_id=face_assignments.person_id
                           AND (stale.prototype_algorithm_version<>?1 OR stale.policy_version<>?2
                                OR stale.ann_index_version<>?3))",
            params![
                PROTOTYPE_ALGORITHM_VERSION,
                RECOGNITION_POLICY_VERSION,
                ANN_INDEX_VERSION
            ],
        )?;
        connection.execute(
            "DELETE FROM recognition_suggestions WHERE prototype_algorithm_version<>?1
              OR policy_version<>?2 OR ann_index_version<>?3",
            params![
                PROTOTYPE_ALGORITHM_VERSION,
                RECOGNITION_POLICY_VERSION,
                ANN_INDEX_VERSION
            ],
        )?;
    }
    if has_stale_prototypes {
        connection.execute(
            "DELETE FROM person_prototypes WHERE algorithm_version<>?1",
            [PROTOTYPE_ALGORITHM_VERSION],
        )?;
    }
    for model_id in stale_models {
        bump_index_generation(connection, &model_id)?;
        connection.execute(
            "INSERT INTO recognition_refresh_queue(entity_kind, entity_id, model_id, status,
                                                    attempts, updated_at)
             SELECT 'person', person_id, ?1, 'pending', 0, datetime('now')
             FROM effective_confirmations GROUP BY person_id
             ON CONFLICT(entity_kind, entity_id, model_id) DO UPDATE SET status='pending',
             attempts=0, worker_id=NULL, lease_expires_at=NULL, retry_after=NULL, error=NULL,
             updated_at=excluded.updated_at",
            [&model_id],
        )?;
        enqueue_global_rescore(connection, &model_id)?;
    }
    Ok(())
}

fn rebuild_person_prototype_in(
    connection: &Connection,
    person_id: i64,
    model_id: &str,
) -> Result<PrototypeChange> {
    let previous: Option<(i64, Vec<u8>)> = connection
        .query_row(
            "SELECT dimensions, vector FROM person_prototypes
             WHERE person_id=?1 AND model_id=?2 AND algorithm_version=?3",
            params![person_id, model_id, PROTOTYPE_ALGORITHM_VERSION],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let mut query = connection.prepare(
        "SELECT embedding.dimensions, embedding.vector
         FROM effective_confirmations confirmation
         JOIN faces face ON face.id=confirmation.face_id
         JOIN assets asset ON asset.id=face.asset_id
         JOIN face_embeddings embedding ON embedding.face_id=face.id
         WHERE confirmation.person_id=?1 AND embedding.model_id=?2
           AND face.ignored=0 AND face.locally_ignored=0 AND face.retired=0
           AND asset.missing_since IS NULL
         ORDER BY abs((face.id * 1103515245) % 2147483647) LIMIT ?3",
    )?;
    let rows = query
        .query_map(
            params![
                person_id,
                model_id,
                MAX_TRAINING_EXEMPLARS_PER_PERSON as i64
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.is_empty() {
        let removed = connection.execute(
            "DELETE FROM person_prototypes WHERE person_id=?1 AND model_id=?2",
            params![person_id, model_id],
        )?;
        connection.execute(
            "DELETE FROM recognition_suggestions WHERE person_id=?1 AND recognizer_model_id=?2",
            params![person_id, model_id],
        )?;
        connection.execute(
            "DELETE FROM face_assignments WHERE person_id=?1 AND provenance='rekesz' AND kind='suggested'",
            [person_id],
        )?;
        if removed != 0 {
            bump_index_generation(connection, model_id)?;
            return Ok(PrototypeChange::Removed);
        }
        return Ok(PrototypeChange::Unchanged);
    }
    let dimensions = usize::try_from(rows[0].0).context("negative embedding dimensions")?;
    let mut exemplars = Vec::with_capacity(rows.len());
    for (declared_dimensions, bytes) in &rows {
        let embedding = decode_embedding(*declared_dimensions, bytes)?;
        if embedding.len() != dimensions {
            bail!("confirmed embeddings have incompatible dimensions");
        }
        exemplars.push(embedding);
    }
    let sub_centroids = multi_modal_centroids(&exemplars, MAX_SUB_CENTROIDS_PER_PERSON)?;
    let vector = encode_sub_centroids(&sub_centroids);
    connection.execute(
        "INSERT INTO person_prototypes(person_id, model_id, dimensions, vector, exemplar_count,
                                       algorithm_version, generation, updated_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, datetime('now'))
         ON CONFLICT(person_id, model_id) DO UPDATE SET dimensions=excluded.dimensions,
             vector=excluded.vector, exemplar_count=excluded.exemplar_count,
             algorithm_version=excluded.algorithm_version,
             generation=person_prototypes.generation+1, updated_at=excluded.updated_at",
        params![
            person_id,
            model_id,
            dimensions as i64,
            vector,
            rows.len() as i64,
            PROTOTYPE_ALGORITHM_VERSION
        ],
    )?;
    bump_index_generation(connection, model_id)?;
    let change = match previous
        .and_then(|(prev_dim, prev_bytes)| decode_sub_centroids(prev_dim, &prev_bytes).ok())
    {
        None => PrototypeChange::Created,
        Some(prev_modes) => {
            let shifted = prev_modes.len() != sub_centroids.len()
                || prev_modes
                    .iter()
                    .zip(&sub_centroids)
                    .any(|(old, new)| old.len() != new.len() || dot(old, new) < 0.995);
            PrototypeChange::Updated { shifted }
        }
    };
    Ok(change)
}

fn bump_index_generation(connection: &Connection, model_id: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO recognition_index_state(model_id, generation, index_version, updated_at)
         VALUES(?1, 1, ?2, datetime('now'))
         ON CONFLICT(model_id) DO UPDATE SET generation=generation+1,
             index_version=excluded.index_version, updated_at=excluded.updated_at",
        params![model_id, ANN_INDEX_VERSION],
    )?;
    Ok(())
}

fn load_prototypes(
    connection: &Connection,
    model_id: &str,
    checkpoint: Option<(&MaintenanceAdmission, &AtomicBool)>,
) -> Result<Vec<Prototype>> {
    // Load all matching person prototypes first in a single query to determine
    // the dynamic per-person exemplar cap so large catalogs never hit a hard
    // total-exemplar cliff.
    let mut stored_prototypes: HashMap<i64, (i64, Vec<u8>, i64)> = HashMap::new();
    {
        let mut proto_query = connection.prepare(
            "SELECT person_id, dimensions, vector, generation FROM person_prototypes
             WHERE model_id=?1 AND algorithm_version=?2",
        )?;
        let rows =
            proto_query.query_map(params![model_id, PROTOTYPE_ALGORITHM_VERSION], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
        for (seen, row) in rows.enumerate() {
            if seen.is_multiple_of(256)
                && checkpoint.is_some_and(|(admission, cancelled)| {
                    cancelled.load(Ordering::Acquire) || admission.is_yield_requested()
                })
            {
                return Err(MaintenanceYield.into());
            }
            let (person_id, dimensions, vector, generation) = row?;
            stored_prototypes.insert(person_id, (dimensions, vector, generation));
        }
    }
    if stored_prototypes.is_empty() {
        return Ok(Vec::new());
    }
    if stored_prototypes.len() > MAX_PEOPLE {
        bail!("catalog exceeds the bounded recognition person limit");
    }
    let per_person_limit =
        (MAX_EXEMPLARS / stored_prototypes.len().max(1)).clamp(4, MAX_EXEMPLARS_PER_PERSON);
    // Sample up to 2x per_person_limit stratified across face IDs (not oldest-first)
    // when budget allows, then select the most diverse exemplars via farthest-point.
    let sample_limit = if stored_prototypes.len() <= 1_000 {
        per_person_limit.saturating_mul(2).min(128)
    } else {
        per_person_limit
    };

    let mut grouped: BTreeMap<i64, Vec<Vec<f32>>> = BTreeMap::new();
    let mut query = connection.prepare(
        "WITH ranked AS (
             SELECT confirmation.person_id, embedding.dimensions, embedding.vector,
                    row_number() OVER (
                        PARTITION BY confirmation.person_id
                        ORDER BY abs((face.id * 1103515245) % 2147483647)
                    ) rank
             FROM effective_confirmations confirmation
             JOIN faces face ON face.id=confirmation.face_id
             JOIN assets asset ON asset.id=face.asset_id
             JOIN face_embeddings embedding ON embedding.face_id=face.id
             WHERE embedding.model_id=?1 AND face.ignored=0 AND face.locally_ignored=0
               AND face.retired=0 AND asset.missing_since IS NULL)
         SELECT person_id, dimensions, vector FROM ranked
         WHERE rank<=?2 ORDER BY person_id, rank",
    )?;
    let mut total = 0_usize;
    for row in query.query_map(params![model_id, sample_limit as i64], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Vec<u8>>(2)?,
        ))
    })? {
        let (person_id, dimensions, bytes) = row?;
        if !stored_prototypes.contains_key(&person_id) {
            continue;
        }
        total += 1;
        #[cfg(test)]
        if total == 10_000 {
            ACTIVE_TEST_BUILD_HOOK.with(|active| {
                if let Some(hook) = active.borrow().as_ref() {
                    signal_test_build_phase(hook, TestBuildPhase::SqlRows);
                }
            });
        }
        if total.is_multiple_of(256)
            && checkpoint.is_some_and(|(admission, cancelled)| {
                cancelled.load(Ordering::Acquire) || admission.is_yield_requested()
            })
        {
            return Err(MaintenanceYield.into());
        }
        grouped
            .entry(person_id)
            .or_default()
            .push(decode_embedding(dimensions, &bytes)?);
    }

    let mut prototypes = Vec::with_capacity(grouped.len());
    for (person_id, exemplars) in grouped {
        let Some((dimensions, vector, generation)) = stored_prototypes.remove(&person_id) else {
            continue;
        };
        let sub_centroids = decode_sub_centroids(dimensions, &vector)?;
        let centroid = sub_centroids[0].clone();
        if exemplars.iter().any(|value| value.len() != centroid.len()) {
            bail!("prototype and exemplars have incompatible dimensions");
        }
        let diverse = if exemplars.len() > per_person_limit {
            select_diverse_exemplars(exemplars, per_person_limit)
        } else {
            exemplars
        };
        let stored_exemplars = if diverse.len() == 1 && sub_centroids.len() == 1 {
            Vec::new()
        } else {
            diverse
        };
        prototypes.push(Prototype {
            person_id,
            generation,
            centroid,
            sub_centroids,
            exemplars: stored_exemplars,
        });
    }
    Ok(prototypes)
}

fn build_prototype_index(
    prototypes: Vec<Prototype>,
    generation: i64,
    checkpoint: Option<(&MaintenanceAdmission, &AtomicBool)>,
) -> Result<PrototypeIndex> {
    let dimensions = prototypes
        .first()
        .map_or(0, |prototype| prototype.centroid.len());
    if !prototypes.is_empty()
        && (dimensions == 0
            || prototypes.iter().any(|prototype| {
                prototype.centroid.len() != dimensions
                    || prototype
                        .sub_centroids
                        .iter()
                        .any(|mode| mode.len() != dimensions)
                    || prototype
                        .exemplars
                        .iter()
                        .any(|exemplar| exemplar.len() != dimensions)
            }))
    {
        bail!("recognition prototypes do not share one nonzero dimension");
    }
    if prototypes.len() <= EXACT_SEARCH_LIMIT {
        return Ok(PrototypeIndex {
            version: ANN_INDEX_VERSION,
            generation,
            prototypes,
            ann: None,
            ann_entries: Vec::new(),
        });
    }
    // Index every sub-centroid of every person in HNSW so multi-modal identities
    // (aging, glasses, profile) are directly retrievable at catalog scale.
    let mut ann_entries = Vec::with_capacity(prototypes.len());
    let mut flat_refs: Vec<(&Vec<f32>, usize)> = Vec::with_capacity(prototypes.len());
    for (proto_idx, prototype) in prototypes.iter().enumerate() {
        for mode in prototype.modes() {
            let entry_id = ann_entries.len();
            ann_entries.push(proto_idx);
            flat_refs.push((mode, entry_id));
        }
    }
    let mut hnsw = Hnsw::<f32, DistCosine>::new(8, flat_refs.len(), 12, 64, DistCosine {});
    let build_pool = crate::scheduler::shared_compute_pool();
    for (chunk_index, chunk) in flat_refs.chunks(128).enumerate() {
        maybe_signal_hnsw_chunk(chunk_index);
        if checkpoint.is_some_and(|(admission, cancelled)| {
            cancelled.load(Ordering::Acquire) || !admission.checkpoint(cancelled)
        }) {
            return Err(MaintenanceYield.into());
        }
        build_pool.install(|| hnsw.parallel_insert(chunk));
    }
    hnsw.set_searching_mode(true);
    Ok(PrototypeIndex {
        version: ANN_INDEX_VERSION,
        generation,
        prototypes,
        ann: Some(hnsw),
        ann_entries,
    })
}

#[inline]
fn maybe_signal_hnsw_chunk(chunk_index: usize) {
    #[cfg(test)]
    if chunk_index == 64 {
        ACTIVE_TEST_BUILD_HOOK.with(|active| {
            if let Some(hook) = active.borrow().as_ref() {
                signal_test_build_phase(hook, TestBuildPhase::HnswInsertions);
            }
        });
    }
    #[cfg(not(test))]
    let _ = chunk_index;
}

#[cfg(test)]
fn metric_distance(left: &[f32], right: &[f32]) -> f32 {
    left.iter()
        .zip(right)
        .map(|(left, right)| {
            let difference = left - right;
            difference * difference
        })
        .sum::<f32>()
        .sqrt()
}

fn prototype_min_distance(
    candidate: &[f32],
    prototype: &Prototype,
    limit_squared: f32,
    dimension_work: &mut usize,
) -> Option<f32> {
    let mut best_sq = limit_squared;
    let mut matched = false;
    for mode in prototype.modes() {
        let mut squared = 0.0_f32;
        let mut pruned = false;
        for (left, right) in candidate.iter().zip(mode) {
            let difference = left - right;
            squared += difference * difference;
            *dimension_work += 1;
            if squared > best_sq {
                pruned = true;
                break;
            }
        }
        if !pruned {
            best_sq = squared;
            matched = true;
        }
    }
    matched.then(|| best_sq.sqrt())
}

struct ReadSnapshotGuard<'a> {
    connection: &'a Connection,
    active: bool,
}

impl<'a> ReadSnapshotGuard<'a> {
    fn begin(connection: &'a Connection) -> Result<Self> {
        if connection.is_autocommit() {
            connection.execute_batch("BEGIN DEFERRED")?;
            Ok(Self {
                connection,
                active: true,
            })
        } else {
            Ok(Self {
                connection,
                active: false,
            })
        }
    }
}

impl Drop for ReadSnapshotGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.connection.execute_batch("ROLLBACK");
        }
    }
}

const MAX_CACHED_PROTOTYPE_INDICES: usize = 16;
const MAX_MODEL_BUILD_GATES: usize = 32;

fn cached_prototype_index(
    root: &Path,
    connection: &Connection,
    model_id: &str,
    checkpoint: Option<(&MaintenanceAdmission, &AtomicBool)>,
) -> Result<Arc<PrototypeIndex>> {
    let generation = connection
        .query_row(
            "SELECT generation FROM recognition_index_state
             WHERE model_id=?1 AND index_version=?2",
            params![model_id, ANN_INDEX_VERSION],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0);
    let key = (root.to_path_buf(), model_id.to_owned(), generation);
    let cache = PROTOTYPE_INDEX_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let (build, builder) = {
        let mut cache = cache
            .lock()
            .map_err(|_| anyhow::anyhow!("prototype index cache is unavailable"))?;
        match cache.entry(key.clone()) {
            Entry::Occupied(entry) => (entry.get().clone(), false),
            Entry::Vacant(entry) => {
                let build = Arc::new(IndexBuild {
                    result: Mutex::new(None),
                    wake: Condvar::new(),
                });
                entry.insert(build.clone());
                (build, true)
            }
        }
    };
    if builder {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            acquire_model_build_permit(root, model_id, checkpoint).and_then(|_permit| {
                #[cfg(test)]
                let hook = TEST_BUILD_HOOKS
                    .get_or_init(|| Mutex::new(HashMap::new()))
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(root)
                    .cloned();
                #[cfg(test)]
                ACTIVE_TEST_BUILD_HOOK.with(|active| *active.borrow_mut() = hook);
                // Read `generation` and `load_prototypes` inside one read
                // snapshot so the cached index's generation matches the exact
                // prototype rows it contains.
                let result = (|| {
                    let _snapshot = ReadSnapshotGuard::begin(connection)?;
                    let snapshot_generation = connection
                        .query_row(
                            "SELECT generation FROM recognition_index_state
                             WHERE model_id=?1 AND index_version=?2",
                            params![model_id, ANN_INDEX_VERSION],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .unwrap_or(0);
                    let prototypes =
                        load_prototypes_interruptibly(connection, model_id, checkpoint)?;
                    drop(_snapshot);
                    build_prototype_index(prototypes, snapshot_generation, checkpoint)
                })();
                #[cfg(test)]
                ACTIVE_TEST_BUILD_HOOK.with(|active| *active.borrow_mut() = None);
                result
            })
        }))
        .map_err(|_| Arc::<str>::from("recognition index builder panicked"));
        let outcome = match result {
            Ok(Ok(index)) => IndexBuildOutcome::Ready(Arc::new(index)),
            Ok(Err(error)) if is_yield_error(&error) => IndexBuildOutcome::Yielded,
            Ok(Err(error)) => IndexBuildOutcome::Failed(Arc::<str>::from(format!("{error:#}"))),
            Err(panic_msg) => IndexBuildOutcome::Failed(panic_msg),
        };
        let built_generation = match &outcome {
            IndexBuildOutcome::Ready(index) => Some(index.generation),
            _ => None,
        };
        *build
            .result
            .lock()
            .map_err(|_| anyhow::anyhow!("prototype index build state is unavailable"))? =
            Some(outcome.clone());
        build.wake.notify_all();
        finalize_index_build_cache(cache, root, model_id, &key, &build, built_generation);
        return match outcome {
            IndexBuildOutcome::Ready(index) => Ok(index),
            IndexBuildOutcome::Yielded => Err(MaintenanceYield.into()),
            IndexBuildOutcome::Failed(error) => Err(anyhow::anyhow!(error.to_string())),
        };
    }
    let mut state = build
        .result
        .lock()
        .map_err(|_| anyhow::anyhow!("prototype index build state is unavailable"))?;
    loop {
        if let Some(outcome) = state.as_ref() {
            return match outcome {
                IndexBuildOutcome::Ready(index) => Ok(index.clone()),
                IndexBuildOutcome::Yielded => Err(MaintenanceYield.into()),
                IndexBuildOutcome::Failed(error) => Err(anyhow::anyhow!(error.to_string())),
            };
        }
        if checkpoint.is_some_and(|(admission, cancelled)| {
            cancelled.load(Ordering::Acquire) || !admission.checkpoint(cancelled)
        }) {
            return Err(MaintenanceYield.into());
        }
        (state, _) = build
            .wake
            .wait_timeout(state, std::time::Duration::from_millis(20))
            .map_err(|_| anyhow::anyhow!("prototype index build state is unavailable"))?;
    }
}

fn load_prototypes_interruptibly(
    connection: &Connection,
    model_id: &str,
    checkpoint: Option<(&MaintenanceAdmission, &AtomicBool)>,
) -> Result<Vec<Prototype>> {
    let Some((admission, cancelled)) = checkpoint else {
        return load_prototypes(connection, model_id, None);
    };
    let done = (Mutex::new(false), Condvar::new());
    std::thread::scope(|scope| {
        let interrupt = connection.get_interrupt_handle();
        let done_ref = &done;
        scope.spawn(move || {
            let (lock, wake) = done_ref;
            let mut finished = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*finished && !cancelled.load(Ordering::Acquire) {
                let (guard, _) = wake
                    .wait_timeout(finished, std::time::Duration::from_millis(20))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                finished = guard;
            }
            if cancelled.load(Ordering::Acquire) {
                interrupt.interrupt();
            }
        });
        let result = load_prototypes(connection, model_id, Some((admission, cancelled)));
        {
            let (lock, wake) = &done;
            *lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            wake.notify_all();
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(MaintenanceYield.into());
        }
        result
    })
}

fn finalize_index_build_cache(
    cache: &Mutex<IndexCache>,
    root: &Path,
    model_id: &str,
    key: &(PathBuf, String, i64),
    build: &Arc<IndexBuild>,
    built_generation: Option<i64>,
) {
    let mut cache = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(snapshot_generation) = built_generation else {
        if cache
            .get(key)
            .is_some_and(|cached| Arc::ptr_eq(cached, build))
        {
            cache.remove(key);
        }
        return;
    };
    let effective_key = if snapshot_generation != key.2 {
        if cache
            .get(key)
            .is_some_and(|cached| Arc::ptr_eq(cached, build))
        {
            cache.remove(key);
        }
        let target_key = (root.to_path_buf(), model_id.to_owned(), snapshot_generation);
        cache
            .entry(target_key.clone())
            .or_insert_with(|| build.clone());
        target_key
    } else {
        key.clone()
    };
    cache.retain(|(path, cached_model, cached_generation), cached| {
        path != root
            || cached_model != model_id
            || *cached_generation >= snapshot_generation
            || cached
                .result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
    });
    // Bound cross-library cache retention so repeated test/library opens
    // cannot leak memory indefinitely.
    while cache.len() > MAX_CACHED_PROTOTYPE_INDICES {
        let evict_key = cache
            .iter()
            .find(|(candidate_key, candidate_build)| {
                *candidate_key != &effective_key
                    && candidate_build
                        .result
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_some()
            })
            .map(|(candidate_key, _)| candidate_key.clone());
        let Some(evict_key) = evict_key else {
            break;
        };
        cache.remove(&evict_key);
    }
}

fn acquire_model_build_permit(
    root: &Path,
    model_id: &str,
    checkpoint: Option<(&MaintenanceAdmission, &AtomicBool)>,
) -> Result<BuildPermit> {
    let gates = MODEL_BUILD_GATES.get_or_init(|| Mutex::new(HashMap::new()));
    let gate = {
        let mut gates = gates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if gates.len() >= MAX_MODEL_BUILD_GATES {
            gates.retain(|_, existing| {
                Arc::strong_count(existing) > 1
                    || *existing
                        .active
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
        }
        gates
            .entry((root.to_path_buf(), model_id.to_owned()))
            .or_insert_with(|| {
                Arc::new(BuildGate {
                    active: Mutex::new(false),
                    wake: Condvar::new(),
                })
            })
            .clone()
    };
    let mut active = gate
        .active
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        if !*active {
            *active = true;
            drop(active);
            return Ok(BuildPermit(gate));
        }
        if checkpoint.is_some_and(|(admission, cancelled)| {
            cancelled.load(Ordering::Acquire) || !admission.checkpoint(cancelled)
        }) {
            return Err(MaintenanceYield.into());
        }
        (active, _) = gate
            .wake
            .wait_timeout(active, std::time::Duration::from_millis(20))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

fn prototype_candidate_ids(
    index: &PrototypeIndex,
    candidate: &[f32],
    requested: usize,
) -> Vec<usize> {
    let Some(ann) = index.ann.as_ref() else {
        return (0..index.prototypes.len()).collect();
    };
    let mut seen = HashSet::new();
    ann.search(
        candidate,
        requested.min(index.ann_entries.len()),
        ANN_EF_SEARCH.max(requested),
    )
    .into_iter()
    .filter_map(|neighbor| index.ann_entries.get(neighbor.d_id).copied())
    .filter(|proto_idx| seen.insert(*proto_idx))
    .collect()
}

fn certified_best_two(
    index: &PrototypeIndex,
    candidate: &[f32],
    rejected: &HashSet<i64>,
    seeds: &[usize],
    admission: &MaintenanceAdmission,
    cancelled: &AtomicBool,
) -> Result<CertifiedBestTwo> {
    fn better(index: &PrototypeIndex, left: (usize, f32), right: (usize, f32)) -> bool {
        left.1 < right.1
            || (left.1 == right.1
                && index.prototypes[left.0].person_id < index.prototypes[right.0].person_id)
    }
    fn consider(
        index: &PrototypeIndex,
        scored: (usize, f32),
        best: &mut Option<(usize, f32)>,
        second: &mut Option<(usize, f32)>,
    ) {
        if best.is_none_or(|current| better(index, scored, current)) {
            if best.is_none_or(|current| current.0 != scored.0) {
                *second = *best;
            }
            *best = Some(scored);
        } else if best.is_some_and(|current| current.0 != scored.0)
            && second.is_none_or(|current| better(index, scored, current))
        {
            *second = Some(scored);
        }
    }
    // Track top-2 overall across ALL people (including rejected lookalikes so
    // rejecting Twin A cannot drop Twin A from the runner-up margin check and
    // falsely suggest Twin B), plus best non-rejected candidate.
    let mut top1_overall = None;
    let mut top2_overall = None;
    let mut best_non_rejected: Option<(usize, f32)> = None;
    let mut dummy_work = 0_usize;
    let seed_ids = seeds.iter().copied().collect::<HashSet<_>>();
    for &id in seeds {
        let prototype = &index.prototypes[id];
        if let Some(dist) =
            prototype_min_distance(candidate, prototype, f32::INFINITY, &mut dummy_work)
        {
            consider(index, (id, dist), &mut top1_overall, &mut top2_overall);
            if !rejected.contains(&prototype.person_id)
                && best_non_rejected.is_none_or(|cur| better(index, (id, dist), cur))
            {
                best_non_rejected = Some((id, dist));
            }
        }
    }
    let mut dimension_work = 0_usize;
    for (id, prototype) in index.prototypes.iter().enumerate() {
        if id.is_multiple_of(128)
            && (cancelled.load(Ordering::Acquire) || !admission.checkpoint(cancelled))
        {
            return Err(MaintenanceYield.into());
        }
        if seed_ids.contains(&id) {
            continue;
        }
        let squared_upper_bound = |d: f32| -> f32 {
            // `d = squared.sqrt()` can round down so `d * d` falls 1 ULP below
            // the original `squared`, which would falsely prune exact-distance
            // ties (e.g. a lower `person_id` visited after an HNSW seed).
            // Stepping `d` up by 1 ULP guarantees any `squared` with
            // `squared.sqrt() <= d` stays `<= limit_squared`.
            if d.is_finite() {
                (d.next_up() * d.next_up()).next_up()
            } else {
                f32::INFINITY
            }
        };
        let is_rejected = rejected.contains(&prototype.person_id);
        let overall_limit = top2_overall.map_or(f32::INFINITY, |(_, d)| squared_upper_bound(d));
        let non_rej_limit = if is_rejected {
            0.0
        } else {
            best_non_rejected.map_or(f32::INFINITY, |(_, d)| squared_upper_bound(d))
        };
        let limit_squared = overall_limit.max(non_rej_limit);
        if let Some(dist) =
            prototype_min_distance(candidate, prototype, limit_squared, &mut dimension_work)
        {
            consider(index, (id, dist), &mut top1_overall, &mut top2_overall);
            if !is_rejected && best_non_rejected.is_none_or(|cur| better(index, (id, dist), cur)) {
                best_non_rejected = Some((id, dist));
            }
        }
    }
    let Some(best) = best_non_rejected else {
        return Ok((None, None, dimension_work));
    };
    let runner_up = match top1_overall {
        Some(top1) if top1.0 != best.0 => Some(top1),
        _ => top2_overall,
    };
    Ok((Some(best), runner_up, dimension_work))
}

fn calculate_face_suggestion(
    connection: &Connection,
    face_id: i64,
    model_id: &str,
    policy: RecognitionPolicy,
    prototype_index: &PrototypeIndex,
    admission: &MaintenanceAdmission,
    cancelled: &AtomicBool,
) -> Result<Option<RecognitionSuggestion>> {
    let row = connection
        .query_row(
            "SELECT embedding.dimensions, embedding.vector FROM face_embeddings embedding
         JOIN faces face ON face.id=embedding.face_id
         JOIN assets asset ON asset.id=face.asset_id
         WHERE embedding.face_id=?1 AND embedding.model_id=?2 AND face.ignored=0
           AND face.locally_ignored=0 AND face.retired=0
           AND asset.missing_since IS NULL
           AND NOT EXISTS (SELECT 1 FROM effective_confirmations WHERE face_id=?1)",
            params![face_id, model_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((dimensions, bytes)) = row else {
        return Ok(None);
    };
    let candidate = decode_embedding(dimensions, &bytes)?;
    let mut query = connection.prepare(
        "SELECT person_id FROM face_assignments WHERE face_id=?1 AND kind='rejected'
         AND provenance IN ('rekesz', 'lightroom')",
    )?;
    let rejected = query
        .query_map([face_id], |row| row.get(0))?
        .collect::<rusqlite::Result<HashSet<i64>>>()?;
    let shortlist_size = ANN_CANDIDATES
        .saturating_add(rejected.len())
        .min(MAX_ANN_CANDIDATES);
    let ann_shortlist = prototype_candidate_ids(prototype_index, &candidate, shortlist_size);
    // HNSW seeds a tight search radius. The metric tree then certifies the exact
    // best and runner-up with triangle-inequality pruning, so omitted HNSW nodes
    // can never turn an ambiguous face into a false acceptance.
    let (best_match, second_match, _) = certified_best_two(
        prototype_index,
        &candidate,
        &rejected,
        &ann_shortlist,
        admission,
        cancelled,
    )?;
    let Some((best_id, best_distance)) = best_match else {
        return Ok(None);
    };
    let centroid_score = 1.0 - best_distance * best_distance * 0.5;
    let prototype = &prototype_index.prototypes[best_id];
    let nearest_score = if prototype.exemplars.is_empty() {
        dot(&candidate, &prototype.centroid)
    } else {
        prototype
            .exemplars
            .iter()
            .map(|value| dot(&candidate, value))
            .max_by(f32::total_cmp)
            .unwrap_or(f32::NEG_INFINITY)
    };
    let second_score =
        second_match.map(|(_, second_distance)| 1.0 - second_distance * second_distance * 0.5);
    let Some(margin) = accepted_margin(policy, centroid_score, nearest_score, second_score) else {
        return Ok(None);
    };
    let best = Candidate {
        person_id: prototype.person_id,
        generation: prototype.generation,
        centroid_score,
        nearest_score,
    };
    let lightroom: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM face_assignments WHERE face_id=?1 AND person_id=?2
         AND kind='suggested' AND provenance='lightroom')",
        params![face_id, best.person_id],
        |row| row.get(0),
    )?;
    if lightroom {
        return Ok(None);
    }
    Ok(Some(RecognitionSuggestion {
        face_id,
        person_id: best.person_id,
        score: best.centroid_score,
        nearest_exemplar_score: best.nearest_score,
        second_best_margin: margin,
        recognizer_model_id: model_id.to_owned(),
        prototype_generation: best.generation,
        policy_version: RECOGNITION_POLICY_VERSION,
        ann_index_version: prototype_index.version,
        scored_index_generation: prototype_index.generation,
        policy,
    }))
}

fn store_calculated_suggestion(
    connection: &Connection,
    face_id: i64,
    model_id: &str,
    calculation: &FaceCalculation,
    queue_id: i64,
    worker_id: &str,
) -> Result<Option<RecognitionSuggestion>> {
    let owns_lease: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM recognition_refresh_queue WHERE id=?1 AND worker_id=?2
         AND status='running' AND lease_expires_at>datetime('now'))",
        params![queue_id, worker_id],
        |row| row.get(0),
    )?;
    if !owns_lease {
        return Ok(None);
    }
    let policy = calibrated_policy(connection, model_id)?;
    let (current_count, current_sum_generation, current_sum_person_id): (i64, i64, i64) =
        connection.query_row(
            "SELECT count(*), coalesce(sum(generation), 0), coalesce(sum(person_id), 0)
             FROM person_prototypes
             WHERE model_id=?1 AND algorithm_version=?2",
            params![model_id, PROTOTYPE_ALGORITHM_VERSION],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
    let current_fingerprint = PrototypeSnapshotFingerprint {
        count: current_count,
        sum_generation: current_sum_generation,
        sum_person_id: current_sum_person_id,
    };
    let current_index_generation: i64 = connection
        .query_row(
            "SELECT generation FROM recognition_index_state WHERE model_id=?1
             AND index_version=?2",
            params![model_id, ANN_INDEX_VERSION],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let snapshot_current = policy == Some(calculation.policy)
        && calculation.ann_index_version == ANN_INDEX_VERSION
        && calculation.index_generation == current_index_generation
        && current_fingerprint == calculation.prototype_fingerprint;
    if !snapshot_current {
        enqueue_one(connection, "face", face_id, model_id)?;
        return Ok(None);
    }
    if let Some(suggestion) = calculation.suggestion.as_ref() {
        let face_still_eligible: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM faces face WHERE face.id=?1 AND face.ignored=0
             AND face.locally_ignored=0 AND face.retired=0
             AND NOT EXISTS (SELECT 1 FROM effective_confirmations WHERE face_id=face.id)
             AND NOT EXISTS (SELECT 1 FROM face_assignments WHERE face_id=face.id
               AND person_id=?2 AND kind='rejected' AND provenance IN ('rekesz', 'lightroom'))
             AND NOT EXISTS (SELECT 1 FROM face_assignments WHERE face_id=face.id
               AND person_id=?2 AND kind='suggested' AND provenance='lightroom'))",
            params![face_id, suggestion.person_id],
            |row| row.get(0),
        )?;
        if !face_still_eligible
            || suggestion.policy_version != RECOGNITION_POLICY_VERSION
            || suggestion.ann_index_version != ANN_INDEX_VERSION
        {
            enqueue_one(connection, "face", face_id, model_id)?;
            return Ok(None);
        }
    }
    connection.execute(
        "DELETE FROM face_assignments WHERE face_id=?1 AND provenance='rekesz'
                        AND kind='suggested'",
        [face_id],
    )?;
    connection.execute(
        "DELETE FROM recognition_suggestions WHERE face_id=?1
                        AND recognizer_model_id=?2",
        params![face_id, model_id],
    )?;
    let Some(suggestion) = calculation.suggestion.as_ref() else {
        return Ok(None);
    };
    connection.execute(
        "INSERT INTO face_assignments(face_id, person_id, kind, provenance, confidence, updated_at)
         VALUES(?1, ?2, 'suggested', 'rekesz', ?3, datetime('now'))",
        params![face_id, suggestion.person_id, suggestion.score],
    )?;
    connection.execute(
        "INSERT INTO recognition_suggestions(face_id, person_id, recognizer_model_id,
         prototype_generation, prototype_algorithm_version, ann_index_version,
         scored_index_generation, policy_version, score,
         nearest_exemplar_score, second_best_margin, created_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, datetime('now'))",
        params![
            face_id,
            suggestion.person_id,
            model_id,
            suggestion.prototype_generation,
            PROTOTYPE_ALGORITHM_VERSION,
            suggestion.ann_index_version,
            suggestion.scored_index_generation,
            RECOGNITION_POLICY_VERSION,
            suggestion.score,
            suggestion.nearest_exemplar_score,
            suggestion.second_best_margin
        ],
    )?;
    Ok(Some(suggestion.clone()))
}

#[cfg(test)]
fn score_and_store_face(
    connection: &Connection,
    face_id: i64,
    model_id: &str,
    policy: RecognitionPolicy,
    prototypes: &[Prototype],
) -> Result<Option<RecognitionSuggestion>> {
    connection.execute(
        "DELETE FROM recognition_suggestions WHERE face_id=?1 AND recognizer_model_id=?2",
        params![face_id, model_id],
    )?;
    connection.execute(
        "DELETE FROM face_assignments WHERE face_id=?1 AND provenance='rekesz' AND kind='suggested'",
        [face_id],
    )?;
    let row = connection
        .query_row(
            "SELECT embedding.dimensions, embedding.vector
             FROM face_embeddings embedding JOIN faces face ON face.id=embedding.face_id
             WHERE embedding.face_id=?1 AND embedding.model_id=?2 AND face.ignored=0
               AND face.locally_ignored=0 AND face.retired=0
               AND NOT EXISTS (SELECT 1 FROM effective_confirmations WHERE face_id=?1)",
            params![face_id, model_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((dimensions, bytes)) = row else {
        return Ok(None);
    };
    let candidate = decode_embedding(dimensions, &bytes)?;
    let mut scores = Vec::new();
    let mut rejected_ids = HashSet::new();
    for prototype in prototypes {
        if prototype.centroid.len() != candidate.len() {
            continue;
        }
        if locally_rejected(connection, face_id, prototype.person_id)? {
            rejected_ids.insert(prototype.person_id);
        }
        let centroid_score = prototype
            .modes()
            .iter()
            .map(|mode| dot(&candidate, mode))
            .max_by(f32::total_cmp)
            .unwrap_or(f32::NEG_INFINITY);
        let nearest_score = if prototype.exemplars.is_empty() {
            centroid_score
        } else {
            prototype
                .exemplars
                .iter()
                .map(|exemplar| dot(&candidate, exemplar))
                .max_by(f32::total_cmp)
                .unwrap_or(f32::NEG_INFINITY)
        };
        scores.push(Candidate {
            person_id: prototype.person_id,
            generation: prototype.generation,
            centroid_score,
            nearest_score,
        });
    }
    scores.sort_by(|left, right| {
        right
            .centroid_score
            .total_cmp(&left.centroid_score)
            .then_with(|| left.person_id.cmp(&right.person_id))
    });
    let Some(best) = scores
        .iter()
        .copied()
        .find(|candidate| !rejected_ids.contains(&candidate.person_id))
    else {
        return Ok(None);
    };
    let second_score = scores
        .iter()
        .find(|other| other.person_id != best.person_id)
        .map(|second| second.centroid_score);
    let Some(margin) = accepted_margin(
        policy,
        best.centroid_score,
        best.nearest_score,
        second_score,
    ) else {
        return Ok(None);
    };

    // A Lightroom guess remains visible and authoritative for the same pair.
    // We still retain no duplicate Rekesz row beneath it.
    let lightroom_exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM face_assignments WHERE face_id=?1 AND person_id=?2
                       AND kind='suggested' AND provenance='lightroom')",
        params![face_id, best.person_id],
        |row| row.get(0),
    )?;
    if lightroom_exists {
        return Ok(None);
    }
    connection.execute(
        "INSERT INTO face_assignments(face_id, person_id, kind, provenance, confidence, updated_at)
         VALUES(?1, ?2, 'suggested', 'rekesz', ?3, datetime('now'))",
        params![face_id, best.person_id, best.centroid_score],
    )?;
    connection.execute(
        "INSERT INTO recognition_suggestions(face_id, person_id, recognizer_model_id,
             prototype_generation, prototype_algorithm_version, ann_index_version,
             scored_index_generation, policy_version, score,
             nearest_exemplar_score, second_best_margin, created_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10, datetime('now'))",
        params![
            face_id,
            best.person_id,
            model_id,
            best.generation,
            PROTOTYPE_ALGORITHM_VERSION,
            ANN_INDEX_VERSION,
            RECOGNITION_POLICY_VERSION,
            best.centroid_score,
            best.nearest_score,
            margin
        ],
    )?;
    Ok(Some(RecognitionSuggestion {
        face_id,
        person_id: best.person_id,
        score: best.centroid_score,
        nearest_exemplar_score: best.nearest_score,
        second_best_margin: margin,
        recognizer_model_id: model_id.to_owned(),
        prototype_generation: best.generation,
        policy_version: RECOGNITION_POLICY_VERSION,
        ann_index_version: ANN_INDEX_VERSION,
        scored_index_generation: 0,
        policy,
    }))
}

#[cfg(test)]
fn locally_rejected(connection: &Connection, face_id: i64, person_id: i64) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM face_assignments WHERE face_id=?1 AND person_id=?2
                           AND kind='rejected' AND provenance IN ('rekesz', 'lightroom'))",
            params![face_id, person_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

fn decode_embedding(dimensions: i64, bytes: &[u8]) -> Result<Vec<f32>> {
    let dimensions = usize::try_from(dimensions).context("negative embedding dimensions")?;
    if dimensions == 0 || bytes.len() != dimensions.saturating_mul(4) {
        bail!("embedding dimensions do not match its byte vector");
    }
    let mut values = Vec::with_capacity(dimensions);
    for chunk in bytes.as_chunks::<4>().0 {
        let value = f32::from_le_bytes(*chunk);
        if !value.is_finite() {
            bail!("embedding contains a non-finite value");
        }
        values.push(value);
    }
    normalize(&mut values)?;
    Ok(values)
}

fn decode_sub_centroids(dimensions: i64, bytes: &[u8]) -> Result<Vec<Vec<f32>>> {
    let dimensions = usize::try_from(dimensions).context("negative embedding dimensions")?;
    let stride = dimensions.saturating_mul(4);
    if dimensions == 0 || stride == 0 || bytes.is_empty() || !bytes.len().is_multiple_of(stride) {
        bail!("prototype dimensions do not match its byte vector");
    }
    let count = bytes.len() / stride;
    if count > MAX_SUB_CENTROIDS_PER_PERSON {
        bail!("prototype contains too many sub-centroids");
    }
    let mut modes = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(stride) {
        modes.push(decode_embedding(dimensions as i64, chunk)?);
    }
    Ok(modes)
}

fn encode_sub_centroids(modes: &[Vec<f32>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(modes.iter().map(|m| m.len() * 4).sum());
    for mode in modes {
        for value in mode {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

#[cfg(test)]
fn encode_embedding(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn validate_policy(policy: RecognitionPolicy) -> Result<()> {
    if !policy.absolute_threshold.is_finite()
        || !policy.nearest_exemplar_threshold.is_finite()
        || !policy.second_best_margin.is_finite()
        || !(-1.0..=1.0).contains(&policy.absolute_threshold)
        || !(-1.0..=1.0).contains(&policy.nearest_exemplar_threshold)
        || !(0.0..=2.0).contains(&policy.second_best_margin)
    {
        bail!("invalid recognition policy");
    }
    Ok(())
}

#[cfg(test)]
#[path = "recognition_tests.rs"]
mod tests;
