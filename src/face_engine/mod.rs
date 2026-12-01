//! Bundled local face detection (YuNet), alignment, embedding (SFace),
//! durable catalog face-analysis workflow, and background maintenance services.

mod alignment;
mod analysis;
mod inference;
mod services;

const ANALYSIS_MODEL_ID: &str = "yunet-2023mar+sface-2021dec";
const ANALYSIS_MAX_DIMENSION: u32 = 2048;
const ANALYSIS_MAX_SOURCE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_AUTOMATIC_ANALYSIS_ATTEMPTS: i64 = 5;
const YUNET_CONFIDENCE_THRESHOLD: f32 = 0.65;
const MIN_ANALYSIS_FACE_PIXELS: f32 = 24.0;
const SFACE_EMBEDDING_DIM: usize = 128;

#[cfg(test)]
pub use alignment::cosine_similarity;

#[cfg(test)]
pub use analysis::index_batch;
#[cfg(test)]
pub(crate) use analysis::{
    ProductionAnalysisStages, record_test_analysis_failure, store_test_analysis,
};
pub use analysis::{
    next_analysis_wake, pending_analysis_jobs, pending_analysis_jobs_prioritized,
    snooze_analysis_job, sync_analysis_inventory,
};

#[cfg(test)]
pub(crate) use inference::ORT_TEST_LOCK;
pub use inference::{DetectedFace, FaceEngine, validate_packaged_face_assets};

#[cfg(test)]
pub(crate) use services::install_face_engine_setup_failure;
pub use services::{
    FaceAnalysisInstrumentation, FaceAnalysisInstrumentationSnapshot, FaceAnalysisJobSnapshot,
    FaceAnalysisService, FaceAnalysisStage, FaceAnalyzeJob, PeopleSummaryRebuildJob,
    PeopleSummaryRebuildJobSnapshot, PeopleSummaryRebuildService, RecognitionRefreshJob,
    RecognitionRefreshJobSnapshot, RecognitionRefreshService,
};

#[cfg(test)]
use {
    crate::{
        catalog,
        config::FaceGpuPolicy,
        rendering::{
            DECODER_MODEL_ID, RenderIdentity, RenderVariant,
            pipeline::{RenderInvocation, RenderPipeline},
        },
        scheduler::{
            MaintenanceAdmission, MaintenanceJobStatus, MaintenanceScheduler, ResourceBroker,
        },
    },
    alignment::{PixelFace, align_face, similarity_transform},
    analysis::{
        AnalysisFailureClass, AnalysisStageGuard, AnalyzedSourceIdentity, FaceProvenance,
        RECONCILIATION_MAX_CENTER_DISTANCE, RECONCILIATION_MIN_IOU, ReconciliationFace,
        ReconciliationMatch, StoredLandmarks, analysis_error_category, conservative_reconciliation,
        decode_stored_landmarks, defer_identity_mismatch, face_meets_min_analysis_size,
        intersection_over_min, intersection_over_union, normalized_center_distance,
        set_analysis_stage, store_analysis,
    },
    image::{DynamicImage, Rgb, RgbImage},
    rusqlite::{Connection, OptionalExtension, params},
    std::{
        collections::HashMap,
        path::{Path, PathBuf},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    },
};

#[cfg(test)]
mod tests;
