//! Recursive thumbnail-cache ensuring: discovery planning, disk-cache capacity
//! estimation, and post-batch eviction verification.

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    catalog,
    discovery::{DirectoryScanPriority, DirectoryScanner, RawJpegPreference},
    preview::PreviewRenderer,
    rendering::{RenderIdentity, RenderVariant},
    scheduler::{ResourceKind, TaskPriority},
};

use super::{
    develop::render_identity_for_path,
    grid::{DEFAULT_THUMBNAIL_WIDTH, thumbnail_display_path_for},
    library::{format_bytes, path_display_name},
};

/// Maximum number of missing thumbnails submitted to `RenderScheduler` per
/// batch on `ENSURE_THUMBNAILS_SCOPE`. Keeps scheduler queues bounded and lets
/// runtime cache-eviction checks stop early when the disk cache is too small.
pub const ENSURE_THUMBNAILS_BATCH_SIZE: usize = 32;

const PROBE_CHUNK_SIZE: usize = 64;
const MIB: u64 = 1024 * 1024;
const KIB: u64 = 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct EnsureThumbnailTarget {
    pub display_path: PathBuf,
    pub variant: RenderVariant,
    pub render_identity: RenderIdentity,
    pub recipe: Option<Arc<catalog::DevelopRecipe>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheCapacityAssessment {
    pub total_images: usize,
    pub cached_images: usize,
    pub missing_images: usize,
    pub cached_bytes: u64,
    pub estimated_total_bytes: u64,
    pub cache_limit_bytes: u64,
    pub recommended_min_bytes: u64,
}

impl CacheCapacityAssessment {
    pub fn fits(&self) -> bool {
        self.estimated_total_bytes <= self.cache_limit_bytes
    }

    pub fn recommended_mib(&self) -> u64 {
        self.recommended_min_bytes.div_ceil(MIB).max(1)
    }

    /// Re-evaluates this assessment against an updated `cache_limit_bytes`
    /// (for example, if the user adjusted Settings while scanning was in
    /// flight).
    pub fn with_cache_limit(&self, cache_limit_bytes: u64) -> Self {
        let mut next = self.clone();
        next.cache_limit_bytes = cache_limit_bytes;
        next
    }

    pub fn explanation(&self, folder_name: &str, evicted_during_run: bool) -> String {
        let count_label = thumbnail_count_label(self.total_images);
        let limit = format_cache_size(self.cache_limit_bytes);
        let needed = format_cache_size(self.estimated_total_bytes);
        let recommended = crate::config::format_render_cache_limit_ceil(self.recommended_min_bytes);
        if evicted_during_run && self.estimated_total_bytes <= self.cache_limit_bytes {
            format!(
                "The render disk cache limit ({limit}) is too small to keep all {count_label} for “{folder_name}” cached alongside other previews (earlier thumbnails were evicted). Increase “Render disk cache limit” to at least {recommended} and click Save to continue."
            )
        } else if evicted_during_run {
            format!(
                "The render disk cache limit ({limit}) is too small to keep all {count_label} for “{folder_name}” cached at once ({needed} needed; earlier thumbnails were evicted). Increase “Render disk cache limit” to at least {recommended} and click Save to continue."
            )
        } else {
            format!(
                "The render disk cache limit ({limit}) is not large enough to hold all {count_label} for “{folder_name}” (estimated {needed} needed). Increase “Render disk cache limit” to at least {recommended} and click Save to continue."
            )
        }
    }
}

#[derive(Clone, Debug)]
pub struct EnsureThumbnailsPlan {
    pub root_dir: PathBuf,
    pub variant: RenderVariant,
    pub all_targets: Vec<EnsureThumbnailTarget>,
    pub already_cached_targets: Vec<EnsureThumbnailTarget>,
    pub missing_targets: Vec<EnsureThumbnailTarget>,
    pub assessment: CacheCapacityAssessment,
    pub initial_evictions: u64,
    pub initial_clears: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BatchVerificationOutcome {
    Cancelled,
    CacheCleared,
    Ok {
        measured_count: usize,
        measured_bytes: u64,
        /// Batch targets verified present on disk.
        persisted_targets: Vec<EnsureThumbnailTarget>,
        /// Batch targets that finished rendering (`Loaded`) but were not
        /// persisted on disk while zero LRU evictions occurred (e.g. a
        /// foreground-promoted job whose cache write was dropped when the
        /// writer queue was full, or a transient write failure).
        unpersisted_targets: Vec<EnsureThumbnailTarget>,
        /// Batch targets whose source files disappeared during the run.
        vanished_count: usize,
    },
    CacheTooSmall {
        assessment: CacheCapacityAssessment,
        evicted: bool,
    },
}

pub fn thumbnail_count_label(count: usize) -> String {
    if count == 1 {
        "1 thumbnail".to_owned()
    } else {
        format!("{count} thumbnails")
    }
}

pub fn format_cache_size(bytes: u64) -> String {
    if bytes >= MIB {
        format_bytes(bytes)
    } else {
        format!("{} KiB", bytes.div_ceil(KIB).max(1))
    }
}

/// Conservative default on-disk PNG + JSON sidecar size estimate for one
/// thumbnail when no thumbnails in the target subtree have been measured yet.
pub fn default_estimated_thumbnail_bytes(variant: RenderVariant) -> u64 {
    let width = match variant {
        RenderVariant::Thumbnail { width } => u64::from(width.max(128)),
        _ => u64::from(DEFAULT_THUMBNAIL_WIDTH),
    };
    let pixels = width.saturating_mul(width).saturating_mul(2) / 3;
    pixels.saturating_mul(24) / 10 + 512
}

/// Evaluates whether `cache_limit_bytes` can hold all `total_images`
/// thumbnails simultaneously, using observed on-disk bytes for already-cached
/// entries (when available) and a width-scaled estimate for missing entries.
pub fn assess_thumbnail_cache_capacity(
    variant: RenderVariant,
    total_images: usize,
    cached_images: usize,
    cached_bytes: u64,
    cache_limit_bytes: u64,
) -> CacheCapacityAssessment {
    let clamped_cached = cached_images.min(total_images);
    let missing_images = total_images.saturating_sub(clamped_cached);
    let per_missing_bytes = if clamped_cached > 0 && cached_bytes > 0 {
        cached_bytes.div_ceil(clamped_cached as u64).max(1)
    } else {
        default_estimated_thumbnail_bytes(variant)
    };
    let estimated_total_bytes =
        cached_bytes.saturating_add((missing_images as u64).saturating_mul(per_missing_bytes));
    let recommended_min_bytes = estimated_total_bytes
        .saturating_mul(12)
        .div_ceil(10)
        .max(estimated_total_bytes);
    CacheCapacityAssessment {
        total_images,
        cached_images: clamped_cached,
        missing_images,
        cached_bytes,
        estimated_total_bytes,
        cache_limit_bytes,
        recommended_min_bytes,
    }
}

/// Recursively scans `root_dir`, resolves canonical grid thumbnail targets,
/// probes existing disk-cache entries (touching their LRU recency so older
/// unrelated entries evict first), and evaluates whether the render disk cache
/// can hold all thumbnails in the subtree.
#[allow(clippy::too_many_arguments)]
pub fn plan_ensure_thumbnails(
    scanner: &DirectoryScanner,
    renderer: &PreviewRenderer,
    library_root: &Path,
    root_dir: PathBuf,
    pair_preference: RawJpegPreference,
    hidden_subtrees: &HashSet<PathBuf>,
    developed: bool,
    recipes: Option<&HashMap<PathBuf, catalog::RecipeEntry>>,
    variant: RenderVariant,
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(&str),
) -> io::Result<EnsureThumbnailsPlan> {
    let folder_name = path_display_name(&root_dir);
    let initial_evictions = renderer.disk_cache_eviction_count();
    let initial_clears = renderer.disk_cache_clear_count();

    let loaded_recipes = if developed && recipes.is_none() {
        let Some(_io_permit) =
            renderer
                .broker()
                .acquire(ResourceKind::DiskIo, TaskPriority::Speculative, cancelled)
        else {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "thumbnail scan cancelled",
            ));
        };
        catalog::load_recipes(library_root).ok()
    } else {
        None
    };
    let effective_recipes = recipes.or(loaded_recipes.as_ref());

    // Ignore hidden subtree rules that cover `root_dir` itself (e.g. when the
    // user explicitly invokes Ensure Thumbnails on a hidden folder or one of
    // its children), while still skipping nested hidden folders below it.
    let effective_hidden: Vec<&PathBuf> = hidden_subtrees
        .iter()
        .filter(|hidden| !root_dir.starts_with(hidden.as_path()))
        .collect();

    let mut pending = vec![root_dir.clone()];
    let mut visited = HashSet::new();
    let mut images = Vec::new();
    let mut companions: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut dirs_scanned = 0usize;

    while let Some(directory) = pending.pop() {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "thumbnail scan cancelled",
            ));
        }
        if !visited.insert(directory.clone()) {
            continue;
        }
        if effective_hidden
            .iter()
            .any(|hidden| directory.starts_with(hidden.as_path()))
        {
            continue;
        }
        let scan = match scanner.scan_cancellable(
            &directory,
            pair_preference,
            DirectoryScanPriority::Background,
            cancelled,
        ) {
            Ok(scan) => scan,
            Err(error)
                if directory != root_dir
                    && matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                    ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        images.extend(scan.images);
        companions.extend(scan.companions);
        for child in scan.directories.into_iter().rev() {
            if !effective_hidden
                .iter()
                .any(|hidden| child.starts_with(hidden.as_path()))
            {
                pending.push(child);
            }
        }
        dirs_scanned += 1;
        if dirs_scanned == 1 || dirs_scanned.is_multiple_of(8) {
            on_progress(&format!(
                "Scanning “{folder_name}”… ({} photos found)",
                images.len()
            ));
        }
    }

    let mut seen_keys = HashSet::with_capacity(images.len());
    let mut all_targets = Vec::with_capacity(images.len());
    for path in &images {
        let display_path =
            thumbnail_display_path_for(path, developed, effective_recipes, &companions);
        let render_identity = render_identity_for_path(&display_path, developed, effective_recipes);
        if !seen_keys.insert((display_path.clone(), variant, render_identity)) {
            continue;
        }
        let recipe = if developed {
            effective_recipes
                .and_then(|map| map.get(&display_path))
                .map(|entry| Arc::new(entry.recipe.clone()))
        } else {
            None
        };
        all_targets.push(EnsureThumbnailTarget {
            display_path,
            variant,
            render_identity,
            recipe,
        });
    }

    let mut already_cached_targets = Vec::new();
    let mut missing_targets = Vec::new();
    let mut cached_bytes = 0_u64;

    if !all_targets.is_empty() {
        on_progress(&format!(
            "Checking cache for “{folder_name}” ({} photos)…",
            all_targets.len()
        ));
    }
    for chunk in all_targets.chunks(PROBE_CHUNK_SIZE) {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "thumbnail cache check cancelled",
            ));
        }
        let Some(_io_permit) =
            renderer
                .broker()
                .acquire(ResourceKind::DiskIo, TaskPriority::Speculative, cancelled)
        else {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "thumbnail cache check cancelled",
            ));
        };
        for target in chunk {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "thumbnail cache check cancelled",
                ));
            }
            if let Some(bytes) = renderer.disk_cache_entry_bytes(
                &target.display_path,
                target.variant,
                target.render_identity,
                true,
            ) {
                cached_bytes = cached_bytes.saturating_add(bytes);
                already_cached_targets.push(target.clone());
            } else {
                missing_targets.push(target.clone());
            }
        }
    }

    let assessment = assess_thumbnail_cache_capacity(
        variant,
        all_targets.len(),
        already_cached_targets.len(),
        cached_bytes,
        renderer.disk_cache_max_bytes(),
    );

    Ok(EnsureThumbnailsPlan {
        root_dir,
        variant,
        all_targets,
        already_cached_targets,
        missing_targets,
        assessment,
        initial_evictions,
        initial_clears,
    })
}

/// Flushes queued disk-cache writes up to the current fence and checks that
/// newly rendered thumbnails (plus `sentinel_targets`) are present on disk and
/// fit within the cache limit. Distinguishes genuine LRU cache evictions from
/// cache clears, vanished source files, and non-eviction write drops.
#[allow(clippy::too_many_arguments)]
pub fn verify_ensured_thumbnails_batch(
    renderer: &PreviewRenderer,
    variant: RenderVariant,
    total_live_images: usize,
    prior_measured_count: usize,
    prior_measured_bytes: u64,
    initial_evictions: u64,
    initial_clears: u64,
    batch_targets: &[EnsureThumbnailTarget],
    sentinel_targets: &[EnsureThumbnailTarget],
    full_verification: bool,
    cancelled: &AtomicBool,
) -> BatchVerificationOutcome {
    renderer.flush_disk_cache_writes(cancelled);
    if cancelled.load(Ordering::Acquire) {
        return BatchVerificationOutcome::Cancelled;
    }
    if renderer.disk_cache_clear_count() != initial_clears {
        return BatchVerificationOutcome::CacheCleared;
    }

    let mut batch_present_count = 0usize;
    let mut batch_present_bytes = 0u64;
    let mut persisted_targets = Vec::with_capacity(batch_targets.len());
    let mut missing_batch_targets = Vec::new();
    let mut vanished_count = 0usize;

    for chunk in batch_targets.chunks(PROBE_CHUNK_SIZE) {
        let Some(_io_permit) =
            renderer
                .broker()
                .acquire(ResourceKind::DiskIo, TaskPriority::Speculative, cancelled)
        else {
            return BatchVerificationOutcome::Cancelled;
        };
        for target in chunk {
            if cancelled.load(Ordering::Acquire) {
                return BatchVerificationOutcome::Cancelled;
            }
            if let Some(bytes) = renderer.disk_cache_entry_bytes(
                &target.display_path,
                target.variant,
                target.render_identity,
                false,
            ) {
                batch_present_count += 1;
                batch_present_bytes = batch_present_bytes.saturating_add(bytes);
                persisted_targets.push(target.clone());
            } else if !target.display_path.is_file() {
                vanished_count += 1;
            } else {
                missing_batch_targets.push(target.clone());
            }
        }
    }

    let mut sentinel_present_count = 0usize;
    let mut sentinel_present_bytes = 0u64;
    let mut missing_sentinel_targets = Vec::new();
    for chunk in sentinel_targets.chunks(PROBE_CHUNK_SIZE) {
        let Some(_io_permit) =
            renderer
                .broker()
                .acquire(ResourceKind::DiskIo, TaskPriority::Speculative, cancelled)
        else {
            return BatchVerificationOutcome::Cancelled;
        };
        for target in chunk {
            if cancelled.load(Ordering::Acquire) {
                return BatchVerificationOutcome::Cancelled;
            }
            if let Some(bytes) = renderer.disk_cache_entry_bytes(
                &target.display_path,
                target.variant,
                target.render_identity,
                false,
            ) {
                sentinel_present_count += 1;
                sentinel_present_bytes = sentinel_present_bytes.saturating_add(bytes);
            } else if target.display_path.is_file() {
                missing_sentinel_targets.push(target.clone());
            }
        }
    }

    if renderer.disk_cache_clear_count() != initial_clears {
        return BatchVerificationOutcome::CacheCleared;
    }

    let (measured_count, measured_bytes) = if full_verification {
        (
            batch_present_count + sentinel_present_count,
            batch_present_bytes.saturating_add(sentinel_present_bytes),
        )
    } else {
        (
            prior_measured_count + batch_present_count,
            prior_measured_bytes.saturating_add(batch_present_bytes),
        )
    };

    let cache_limit_bytes = renderer.disk_cache_max_bytes();
    let effective_live = total_live_images.saturating_sub(vanished_count);
    let mut assessment = assess_thumbnail_cache_capacity(
        variant,
        effective_live,
        measured_count,
        measured_bytes,
        cache_limit_bytes,
    );

    let evictions_occurred = renderer.disk_cache_eviction_count() > initial_evictions;
    // A previously verified thumbnail from this subtree disappearing after LRU
    // evictions proves the cache cannot hold the subtree simultaneously. When
    // the cache is near steady state, unrelated older entries outside this
    // subtree are expected to be evicted as new thumbnails are written, so a
    // missing batch write while all sentinels remain intact and capacity still
    // fits is retried as an unpersisted write instead of a false capacity error.
    let evicted = evictions_occurred
        && (!missing_sentinel_targets.is_empty()
            || (!assessment.fits() && !missing_batch_targets.is_empty()));

    if evicted || !assessment.fits() {
        if evicted {
            // Suggest at least the next round slider stop strictly larger than
            // the failing limit so the explanation never rounds back down to
            // the same GiB figure.
            let next_stop = crate::config::next_render_cache_preset_above(cache_limit_bytes);
            if assessment.recommended_min_bytes < next_stop {
                assessment.recommended_min_bytes = next_stop;
            }
        }
        return BatchVerificationOutcome::CacheTooSmall {
            assessment,
            evicted,
        };
    }

    let mut unpersisted_targets = missing_batch_targets;
    if full_verification {
        unpersisted_targets.extend(missing_sentinel_targets);
    }

    BatchVerificationOutcome::Ok {
        measured_count,
        measured_bytes,
        persisted_targets,
        unpersisted_targets,
        vanished_count,
    }
}
