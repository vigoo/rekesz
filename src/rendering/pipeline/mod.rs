//! Resource-aware orchestration for one render invocation.
//!
//! This is the sole rendering entry point used by UI adapters. It owns permit
//! ordering, RAW decoded-source reuse, cache publication policy, cancellation,
//! and stage metrics; pixel algorithms remain in lower rendering modules.

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    catalog::DevelopRecipe,
    rendering::{
        RenderBackend, RenderIdentity, RenderRequest, RenderVariant, RenderedImage, SourceIdentity,
        cache::{DecodedSourceCache, DecodedSourceKey},
        cancelled_image_error, check_cancelled_image,
        decoded::DecodedSource,
        plan::{RenderPlan, RenderPlanOptions, RenderStage},
    },
    scheduler::{PromotionCell, ResourceBroker, ResourceKind, ResourcePermit, TaskPriority},
};

pub struct RenderInvocation<'a> {
    pub path: PathBuf,
    pub variant: RenderVariant,
    pub render_identity: RenderIdentity,
    pub recipe: Option<&'a DevelopRecipe>,
    pub priority: TaskPriority,
    pub durable_cache_write: bool,
}

#[cfg(test)]
mod tests;

/// Blocking render stages and their independent resource limits. The scheduler
/// owns prioritization; this type acquires cache I/O and decode permits from
/// the shared [`ResourceBroker`] and owns disposable low-priority persistence.
#[derive(Clone)]
pub struct RenderPipeline {
    backend: Arc<RenderBackend>,
    decoded_sources: Arc<DecodedSourceCache>,
    broker: ResourceBroker,
    cache_writer: Arc<CacheWriter>,
    metrics: Arc<PipelineMetrics>,
    preloaded_raw_bytes: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PipelineStats {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_writes: u64,
    pub dropped_cache_writes: u64,
    pub rejected_cache_writes: u64,
    pub failed_cache_writes: u64,
    pub cache_bypasses: u64,
    pub cache_read_failures: u64,
    pub decoded_source_hits: u64,
    pub source_identity: StageTiming,
    pub cache_lookup: StageTiming,
    pub source_decode: StageTiming,
    pub derivative_transform: StageTiming,
    pub cache_encode_and_write: StageTiming,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StageTiming {
    pub calls: u64,
    pub total_nanos: u64,
}

pub use crate::rendering::cache::DiskCacheUsage;

impl StageTiming {
    pub fn average_nanos(self) -> u64 {
        self.total_nanos.checked_div(self.calls).unwrap_or(0)
    }
}

#[derive(Default)]
struct AtomicStageTiming {
    calls: AtomicU64,
    total_nanos: AtomicU64,
}

impl AtomicStageTiming {
    fn record(&self, started: Instant) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.total_nanos.fetch_add(
            started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
    }

    fn snapshot(&self) -> StageTiming {
        StageTiming {
            calls: self.calls.load(Ordering::Relaxed),
            total_nanos: self.total_nanos.load(Ordering::Relaxed),
        }
    }
}

#[derive(Default)]
struct PipelineMetrics {
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    cache_writes: AtomicU64,
    dropped_cache_writes: AtomicU64,
    rejected_cache_writes: AtomicU64,
    failed_cache_writes: AtomicU64,
    cache_bypasses: AtomicU64,
    cache_read_failures: AtomicU64,
    source_identity: AtomicStageTiming,
    cache_lookup: AtomicStageTiming,
    source_decode: AtomicStageTiming,
    derivative_transform: AtomicStageTiming,
    cache_encode_and_write: AtomicStageTiming,
}

impl PipelineMetrics {
    fn snapshot(&self) -> PipelineStats {
        PipelineStats {
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            cache_misses: self.cache_misses.load(Ordering::Relaxed),
            cache_writes: self.cache_writes.load(Ordering::Relaxed),
            dropped_cache_writes: self.dropped_cache_writes.load(Ordering::Relaxed),
            rejected_cache_writes: self.rejected_cache_writes.load(Ordering::Relaxed),
            failed_cache_writes: self.failed_cache_writes.load(Ordering::Relaxed),
            cache_bypasses: self.cache_bypasses.load(Ordering::Relaxed),
            cache_read_failures: self.cache_read_failures.load(Ordering::Relaxed),
            decoded_source_hits: 0,
            source_identity: self.source_identity.snapshot(),
            cache_lookup: self.cache_lookup.snapshot(),
            source_decode: self.source_decode.snapshot(),
            derivative_transform: self.derivative_transform.snapshot(),
            cache_encode_and_write: self.cache_encode_and_write.snapshot(),
        }
    }
}

const CACHE_WRITER_QUEUE_CAPACITY: usize = 32;
/// Hard aggregate RAM ceiling for RAW file buffers pre-read under `DiskIo`
/// before entering `shared_compute_pool()`. Keeps memory bounded even when
/// `job_parallelism >> raw_parallelism`.
const MAX_TOTAL_PRELOADED_RAW_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SINGLE_PRELOADED_RAW_BYTES: u64 = 128 * 1024 * 1024;

struct RawPreloadReservation {
    counter: Arc<AtomicU64>,
    bytes: u64,
}

impl RawPreloadReservation {
    fn try_acquire(counter: &Arc<AtomicU64>, bytes: u64) -> Option<Self> {
        if bytes == 0 || bytes > MAX_SINGLE_PRELOADED_RAW_BYTES {
            return None;
        }
        let mut current = counter.load(Ordering::Acquire);
        loop {
            let next = current.checked_add(bytes)?;
            if next > MAX_TOTAL_PRELOADED_RAW_BYTES {
                return None;
            }
            match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(counter),
                        bytes,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }
}

impl Drop for RawPreloadReservation {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Live snapshot of the background persistent disk-cache writer queue.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CacheWriterSnapshot {
    pub queued: usize,
    pub capacity: usize,
    pub written: u64,
    pub dropped: u64,
    pub failed: u64,
}

struct CacheWrite {
    request: RenderRequest,
    identity: SourceIdentity,
    rendered: Arc<RenderedImage>,
}

struct CacheWriterQueue {
    items: VecDeque<CacheWrite>,
    writing: bool,
    closed: bool,
    enqueued_seq: u64,
    completed_seq: u64,
}

struct CacheWriter {
    shared: Arc<(Mutex<CacheWriterQueue>, Condvar)>,
    capacity: usize,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
    metrics: Arc<PipelineMetrics>,
}

impl CacheWriter {
    fn new(backend: Arc<RenderBackend>, metrics: Arc<PipelineMetrics>, capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let shared = Arc::new((
            Mutex::new(CacheWriterQueue {
                items: VecDeque::with_capacity(capacity),
                writing: false,
                closed: false,
                enqueued_seq: 0,
                completed_seq: 0,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let worker_metrics = Arc::clone(&metrics);
        let worker = thread::Builder::new()
            .name("rekesz-cache-writer".into())
            .spawn(move || {
                loop {
                    let write = {
                        let (lock, wake) = &*worker_shared;
                        let mut queue =
                            lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        loop {
                            if let Some(item) = queue.items.pop_front() {
                                queue.writing = true;
                                break Some(item);
                            }
                            if queue.closed {
                                break None;
                            }
                            queue = wake
                                .wait(queue)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                    };
                    let Some(write) = write else {
                        break;
                    };
                    worker_shared.1.notify_all();
                    let started = Instant::now();
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        backend.store_cache(&write.request, &write.identity, &write.rendered)
                    }));
                    match outcome {
                        Ok(Ok(true)) => {
                            worker_metrics.cache_writes.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(Ok(false)) => {
                            worker_metrics
                                .rejected_cache_writes
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(Err(_)) | Err(_) => {
                            worker_metrics
                                .failed_cache_writes
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    worker_metrics.cache_encode_and_write.record(started);
                    let mut queue = worker_shared
                        .0
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    queue.writing = false;
                    queue.completed_seq = queue.completed_seq.wrapping_add(1);
                    worker_shared.1.notify_all();
                }
            })
            .expect("failed to start cache writer");
        Self {
            shared,
            capacity,
            worker: Mutex::new(Some(worker)),
            metrics,
        }
    }

    fn snapshot(&self) -> CacheWriterSnapshot {
        let queue = self
            .shared
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let queued = (queue.items.len() + usize::from(queue.writing)).min(self.capacity);
        drop(queue);
        CacheWriterSnapshot {
            queued,
            capacity: self.capacity,
            written: self.metrics.cache_writes.load(Ordering::Relaxed),
            dropped: self.metrics.dropped_cache_writes.load(Ordering::Relaxed),
            failed: self.metrics.failed_cache_writes.load(Ordering::Relaxed),
        }
    }

    fn write(&self, write: CacheWrite, durable: bool, cancelled: &AtomicBool) {
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if queue.closed {
                return;
            }
            if queue.items.len() < self.capacity {
                queue.items.push_back(write);
                queue.enqueued_seq = queue.enqueued_seq.wrapping_add(1);
                drop(queue);
                wake.notify_all();
                return;
            }
            if !durable {
                drop(queue);
                self.metrics
                    .dropped_cache_writes
                    .fetch_add(1, Ordering::Relaxed);
                return;
            }
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let (next, _) = wake
                .wait_timeout(queue, Duration::from_millis(20))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = next;
        }
    }

    /// Waits until every write enqueued *at or before* this call has finished
    /// persisting to disk (fence semantics, so later foreground writes cannot
    /// starve callers), or until `cancelled` becomes true.
    fn wait_fence(&self, cancelled: &AtomicBool) {
        let (lock, wake) = &*self.shared;
        let mut queue = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let target_seq = queue.enqueued_seq;
        while !queue.closed && (queue.completed_seq.wrapping_sub(target_seq) as i64) < 0 {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let (next, _) = wake
                .wait_timeout(queue, Duration::from_millis(20))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = next;
        }
    }
}

impl Drop for CacheWriter {
    fn drop(&mut self) {
        {
            let (lock, wake) = &*self.shared;
            let mut queue = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.closed = true;
            drop(queue);
            wake.notify_all();
        }
        if let Some(worker) = self
            .worker
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = worker.join();
        }
        if crate::scheduler::diagnostics_enabled() {
            let stats = self.metrics.snapshot();
            eprintln!(
                "rekesz cache: hits={}, misses={}, bypasses={}, read-failures={}, writes={}, dropped={}, rejected={}, write-failures={}; average-us: identity={}, cache-lookup={}, source-decode={}, derivative-transform={}, cache-write={}",
                stats.cache_hits,
                stats.cache_misses,
                stats.cache_bypasses,
                stats.cache_read_failures,
                stats.cache_writes,
                stats.dropped_cache_writes,
                stats.rejected_cache_writes,
                stats.failed_cache_writes,
                stats.source_identity.average_nanos() / 1_000,
                stats.cache_lookup.average_nanos() / 1_000,
                stats.source_decode.average_nanos() / 1_000,
                stats.derivative_transform.average_nanos() / 1_000,
                stats.cache_encode_and_write.average_nanos() / 1_000,
            );
        }
    }
}

impl RenderPipeline {
    pub fn with_broker(
        cache_root: PathBuf,
        broker: ResourceBroker,
        source_cache_capacity: usize,
    ) -> Self {
        let backend = Arc::new(RenderBackend::new(cache_root));
        let metrics = Arc::new(PipelineMetrics::default());
        let cache_writer = Arc::new(CacheWriter::new(
            backend.clone(),
            metrics.clone(),
            CACHE_WRITER_QUEUE_CAPACITY,
        ));
        Self {
            backend,
            decoded_sources: Arc::new(DecodedSourceCache::new(source_cache_capacity)),
            broker,
            cache_writer,
            metrics,
            preloaded_raw_bytes: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn with_broker_and_disk_cache_limit(
        cache_root: PathBuf,
        broker: ResourceBroker,
        source_cache_capacity: usize,
        disk_cache_max_bytes: u64,
    ) -> Self {
        let backend = Arc::new(RenderBackend::with_disk_cache_limit(
            cache_root,
            disk_cache_max_bytes,
        ));
        let metrics = Arc::new(PipelineMetrics::default());
        let cache_writer = Arc::new(CacheWriter::new(
            backend.clone(),
            metrics.clone(),
            CACHE_WRITER_QUEUE_CAPACITY,
        ));
        Self {
            backend,
            decoded_sources: Arc::new(DecodedSourceCache::new(source_cache_capacity)),
            broker,
            cache_writer,
            metrics,
            preloaded_raw_bytes: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn with_source_cache_capacity(
        cache_root: PathBuf,
        parallelism: usize,
        raw_parallelism: usize,
        source_cache_capacity: usize,
    ) -> Self {
        assert!(raw_parallelism > 0, "RAW parallelism must be positive");
        let broker = ResourceBroker::for_parallelism(parallelism, raw_parallelism);
        Self::with_broker(cache_root, broker, source_cache_capacity)
    }

    pub fn broker(&self) -> &ResourceBroker {
        &self.broker
    }

    pub fn cache_writer_snapshot(&self) -> CacheWriterSnapshot {
        self.cache_writer.snapshot()
    }

    /// Lightweight metadata-only probe for disk-only speculative prefetch:
    /// returns `true` when the persistent cache already holds this derivative,
    /// avoiding disk reads, decodes, LRU updates, and `cache_hits` churn.
    pub fn has_disk_cache(
        &self,
        path: &std::path::Path,
        variant: RenderVariant,
        render_identity: RenderIdentity,
    ) -> bool {
        if matches!(variant, RenderVariant::Full) {
            return false;
        }
        let request = RenderRequest::with_identity(path.to_path_buf(), variant, render_identity);
        let Ok(identity) = self.backend.source_identity(&request) else {
            return false;
        };
        self.backend.has_disk_cache(&request, identity.as_ref())
    }

    /// Returns the on-disk byte size of a cached derivative if present. When
    /// `touch` is true, also refreshes the entry's LRU recency in memory.
    pub fn disk_cache_entry_bytes(
        &self,
        path: &std::path::Path,
        variant: RenderVariant,
        render_identity: RenderIdentity,
        touch: bool,
    ) -> Option<u64> {
        if matches!(variant, RenderVariant::Full) {
            return None;
        }
        let request = RenderRequest::with_identity(path.to_path_buf(), variant, render_identity);
        let identity = self.backend.source_identity(&request).ok()?;
        self.backend
            .disk_cache_entry_bytes(&request, identity.as_ref(), touch)
    }

    pub fn disk_cache_max_bytes(&self) -> u64 {
        self.backend.disk_cache_max_bytes()
    }

    pub fn disk_cache_eviction_count(&self) -> u64 {
        self.backend.disk_cache_eviction_count()
    }

    pub fn disk_cache_clear_count(&self) -> u64 {
        self.backend.disk_cache_clear_count()
    }

    pub fn set_disk_cache_max_bytes(&self, max_bytes: u64) -> bool {
        self.backend.set_disk_cache_max_bytes(max_bytes)
    }

    pub fn prune_disk_cache(&self) -> Result<(), String> {
        self.backend.prune_disk_cache()
    }

    /// Waits until all disk-cache writes enqueued up to this point have
    /// finished persisting to disk (or `cancelled` becomes true).
    pub fn flush_disk_cache_writes(&self, cancelled: &AtomicBool) {
        self.cache_writer.wait_fence(cancelled);
    }

    pub fn stats(&self) -> PipelineStats {
        PipelineStats {
            decoded_source_hits: self.decoded_sources.hits(),
            ..self.metrics.snapshot()
        }
    }

    pub fn disk_cache_usage(&self) -> Result<DiskCacheUsage, String> {
        self.backend.disk_cache_usage()
    }

    pub fn clear_disk_cache(&self) -> Result<(), String> {
        self.backend.clear_disk_cache()
    }

    pub fn set_source_cache_capacity(&self, capacity: usize) {
        self.decoded_sources.set_capacity(capacity);
    }

    #[cfg(test)]
    pub fn render(
        &self,
        path: PathBuf,
        variant: RenderVariant,
        interactive: bool,
        durable_cache_write: bool,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        self.render_with_recipe(
            RenderInvocation {
                path,
                variant,
                render_identity: RenderIdentity::default(),
                recipe: None,
                priority: TaskPriority::from_interactive(interactive),
                durable_cache_write,
            },
            cancelled,
        )
    }

    pub fn render_with_recipe(
        &self,
        invocation: RenderInvocation<'_>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        self.execute(
            invocation,
            ExecutionMode::Display { promotion: None },
            cancelled,
        )
    }

    pub fn render_with_recipe_promotable(
        &self,
        invocation: RenderInvocation<'_>,
        promotion: Option<&PromotionCell>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        self.execute(invocation, ExecutionMode::Display { promotion }, cancelled)
    }

    pub fn render_analysis(
        &self,
        invocation: RenderInvocation<'_>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        self.execute(
            invocation,
            ExecutionMode::Analysis {
                memory_budget: crate::rendering::analysis_memory_budget(),
            },
            cancelled,
        )
    }

    fn acquire_permit(
        &self,
        kind: ResourceKind,
        priority: TaskPriority,
        promotion: Option<&PromotionCell>,
        cancelled: &AtomicBool,
    ) -> Option<ResourcePermit> {
        match promotion {
            Some(cell) => self
                .broker
                .acquire_promotable(kind, cell.clone(), cancelled)
                .map(|(permit, _)| permit),
            None => self.broker.acquire(kind, priority, cancelled),
        }
    }

    fn acquire_compute_permits(
        &self,
        needs_raw_permit: bool,
        priority: TaskPriority,
        promotion: Option<&PromotionCell>,
        cancelled: &AtomicBool,
    ) -> image::ImageResult<(ResourcePermit, Option<ResourcePermit>)> {
        let cpu = self
            .acquire_permit(ResourceKind::Cpu, priority, promotion, cancelled)
            .ok_or_else(cancelled_image_error)?;
        let raw = if needs_raw_permit {
            Some(
                self.acquire_permit(ResourceKind::RawDecode, priority, promotion, cancelled)
                    .ok_or_else(cancelled_image_error)?,
            )
        } else {
            None
        };
        check_cancelled_image(cancelled)?;
        Ok((cpu, raw))
    }

    fn probe_disk_cache(
        &self,
        request: &RenderRequest,
        mode: ExecutionMode<'_>,
        priority: TaskPriority,
        durable_cache_write: bool,
        cancelled: &AtomicBool,
    ) -> Result<DiskCacheProbe, Arc<str>> {
        if !durable_cache_write && matches!(mode, ExecutionMode::Analysis { .. }) {
            // Face analysis uses transient previews and never writes or reads
            // durable disk derivatives; skip disk cache probes completely.
            if request.variant() == RenderVariant::Full {
                self.metrics.cache_bypasses.fetch_add(1, Ordering::Relaxed);
            } else {
                self.metrics.cache_misses.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(DiskCacheProbe::Miss { identity: None });
        }
        let Some(_permit) =
            self.acquire_permit(ResourceKind::DiskIo, priority, mode.promotion(), cancelled)
        else {
            return Err("render cancelled".into());
        };
        if cancelled.load(Ordering::Acquire) {
            return Err("render cancelled".into());
        }
        let started = Instant::now();
        let identity = self.backend.source_identity(request).unwrap_or(None);
        self.metrics.source_identity.record(started);
        let started = Instant::now();
        let cached = if matches!(request.variant(), RenderVariant::FaceCrop { .. })
            && !durable_cache_write
        {
            Ok(None)
        } else {
            self.backend.lookup_cache(request, identity.as_ref())
        };
        self.metrics.cache_lookup.record(started);
        match cached {
            Ok(Some(rendered)) => {
                self.metrics.cache_hits.fetch_add(1, Ordering::Relaxed);
                Ok(DiskCacheProbe::Hit(Arc::new(rendered)))
            }
            Ok(None) if request.variant() == RenderVariant::Full => {
                self.metrics.cache_bypasses.fetch_add(1, Ordering::Relaxed);
                Ok(DiskCacheProbe::Miss { identity })
            }
            Ok(None) => {
                self.metrics.cache_misses.fetch_add(1, Ordering::Relaxed);
                Ok(DiskCacheProbe::Miss { identity })
            }
            Err(_) => {
                self.metrics
                    .cache_read_failures
                    .fetch_add(1, Ordering::Relaxed);
                Ok(DiskCacheProbe::Miss { identity })
            }
        }
    }

    fn decode_stage(
        &self,
        plan: &RenderPlan,
        identity: Option<&SourceIdentity>,
        mode: ExecutionMode<'_>,
        priority: TaskPriority,
        cancelled: &Arc<AtomicBool>,
    ) -> image::ImageResult<Arc<DecodedSource>> {
        let decode_started = Instant::now();
        let is_raw = plan.is_raw_decode();
        let decode_with_permits = || {
            // Read RAW files under `DiskIo` *before* acquiring `Cpu`/`RawDecode`
            // and *outside* `shared_compute_pool().install(...)` so large RAW
            // reads neither thrash spinning disks across all CPU workers nor
            // park Rayon compute threads in blocking disk I/O (`MAP_POPULATE`).
            // Skip pre-buffering under `analysis_memory_budget` (which enforces
            // strict per-image budgets and usually reads only an embedded JPEG
            // preview) or when the aggregate 512 MiB preload RAM cap is full.
            let (_preload_guard, preloaded_raw) = if is_raw
                && plan.analysis_memory_budget().is_none()
                && let Some(file_len) = identity.map(|id| id.length)
                && let Some(reservation) =
                    RawPreloadReservation::try_acquire(&self.preloaded_raw_bytes, file_len)
            {
                let _io = self
                    .acquire_permit(ResourceKind::DiskIo, priority, mode.promotion(), cancelled)
                    .ok_or_else(cancelled_image_error)?;
                let source = self.backend.preload_raw_source(
                    plan.request().path(),
                    file_len.min(MAX_SINGLE_PRELOADED_RAW_BYTES),
                    cancelled,
                )?;
                (Some(reservation), Some(source))
            } else {
                (None, None)
            };
            check_cancelled_image(cancelled)?;
            let (_cpu, _raw) =
                self.acquire_compute_permits(is_raw, priority, mode.promotion(), cancelled)?;
            if is_raw {
                crate::scheduler::shared_compute_pool().install(|| {
                    self.backend
                        .decode_source_with_raw(plan, preloaded_raw, cancelled)
                })
            } else {
                self.backend.decode_source(plan, cancelled)
            }
        };
        // Acquire CPU/RAW decode permits ONLY inside the miss closure so
        // concurrent waiters on `DecodedSourceCache::Loading` and cache hits
        // never pin decode permits while waiting. Skip inserting one-shot
        // speculative background thumbnails into `DecodedSourceCache` (while
        // still coalescing with in-flight `Loading` decodes, reusing any ready
        // entry, and caching if promoted to foreground mid-decode) so bulk
        // thumbnail warming does not pin dozens of full-resolution RAW buffers
        // in RAM or evict actively viewed photos.
        let effective_priority = mode
            .promotion()
            .map_or(priority, |cell| cell.get().max(priority));
        let insert_decoded_source = mode.caches_decoded_source()
            && plan.caches_decoded_source()
            && !(effective_priority <= TaskPriority::Speculative
                && matches!(plan.request().variant(), RenderVariant::Thumbnail { .. }));
        let decoded = match (
            mode.caches_decoded_source() && plan.caches_decoded_source(),
            identity,
        ) {
            (true, Some(identity)) if insert_decoded_source => {
                let key =
                    DecodedSourceKey::new(plan.request().path().to_path_buf(), identity.clone());
                self.decoded_sources
                    .get_or_decode(key, cancelled, decode_with_permits)
            }
            (true, Some(identity)) => {
                let key =
                    DecodedSourceKey::new(plan.request().path().to_path_buf(), identity.clone());
                match self.decoded_sources.get_or_wait_ready(&key, cancelled)? {
                    Some(ready) => Ok(ready),
                    None => {
                        let result = decode_with_permits()?;
                        let promoted = mode
                            .promotion()
                            .is_some_and(|cell| cell.get() > TaskPriority::Speculative);
                        if promoted {
                            self.decoded_sources.insert_ready(key, result.clone());
                        }
                        Ok(result)
                    }
                }
            }
            _ => decode_with_permits(),
        };
        self.metrics.source_decode.record(decode_started);
        decoded
    }

    fn transform_stage(
        &self,
        plan: &RenderPlan,
        decoded: Arc<DecodedSource>,
        mode: ExecutionMode<'_>,
        priority: TaskPriority,
        cancelled: &Arc<AtomicBool>,
    ) -> image::ImageResult<RenderedImage> {
        let needs_raw_pool = decoded.is_raw();
        let (_cpu, _raw) =
            self.acquire_compute_permits(needs_raw_pool, priority, mode.promotion(), cancelled)?;
        let transform_started = Instant::now();
        let result = if needs_raw_pool {
            crate::scheduler::shared_compute_pool()
                .install(|| self.backend.render_source(plan, decoded, cancelled))
        } else {
            self.backend.render_source(plan, decoded, cancelled)
        };
        self.metrics.derivative_transform.record(transform_started);
        result
    }

    fn execute(
        &self,
        invocation: RenderInvocation<'_>,
        mode: ExecutionMode<'_>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        let RenderInvocation {
            path,
            variant,
            render_identity,
            recipe,
            priority,
            durable_cache_write,
        } = invocation;
        let plan = RenderPlan::compile_with_options(
            path.clone(),
            variant,
            render_identity,
            recipe,
            mode.plan_options(variant),
        )
        .map_err(Arc::from)?;
        if cancelled.load(Ordering::Acquire) {
            return Err("render cancelled".into());
        }
        let identity = match self.probe_disk_cache(
            plan.request(),
            mode,
            priority,
            durable_cache_write,
            cancelled,
        )? {
            DiskCacheProbe::Hit(rendered) => return Ok(rendered),
            DiskCacheProbe::Miss { identity } => identity,
        };
        if cancelled.load(Ordering::Acquire) {
            return Err("render cancelled".into());
        }
        let rendered = self
            .decode_stage(&plan, identity.as_ref(), mode, priority, cancelled)
            .and_then(|decoded| self.transform_stage(&plan, decoded, mode, priority, cancelled));
        match rendered {
            Ok(rendered) => {
                // Once pixels are already computed, return them so the
                // scheduler can deliver them to any live successor instead of
                // discarding completed work; if cancelled or promoted to
                // foreground mid-render, never block on a full cache-writer queue.
                let was_cancelled = cancelled.load(Ordering::Acquire);
                let promoted_foreground = mode
                    .promotion()
                    .is_some_and(|cell| cell.get().is_foreground());
                let rendered = Arc::new(rendered);
                let cache_write_allowed = plan.includes(RenderStage::CacheWriteEligible)
                    && (!matches!(variant, RenderVariant::FaceCrop { .. }) || durable_cache_write);
                if cache_write_allowed && let Some(identity) = identity {
                    self.cache_writer.write(
                        CacheWrite {
                            request: plan.request().clone(),
                            identity,
                            rendered: rendered.clone(),
                        },
                        durable_cache_write && !was_cancelled && !promoted_foreground,
                        cancelled,
                    );
                }
                Ok(rendered)
            }
            Err(error) => Err(format!("Cannot decode {}: {error}", path.display()).into()),
        }
    }
}

#[derive(Clone, Copy)]
enum ExecutionMode<'a> {
    Display {
        promotion: Option<&'a PromotionCell>,
    },
    Analysis {
        memory_budget: usize,
    },
}

impl<'a> ExecutionMode<'a> {
    fn promotion(self) -> Option<&'a PromotionCell> {
        match self {
            Self::Display { promotion } => promotion,
            Self::Analysis { .. } => None,
        }
    }

    fn caches_decoded_source(self) -> bool {
        matches!(self, Self::Display { .. })
    }

    fn plan_options(self, variant: RenderVariant) -> RenderPlanOptions {
        match self {
            Self::Display { .. } => RenderPlanOptions::for_display(variant),
            Self::Analysis { memory_budget } => RenderPlanOptions::for_analysis(memory_budget),
        }
    }
}

enum DiskCacheProbe {
    Hit(Arc<RenderedImage>),
    Miss { identity: Option<SourceIdentity> },
}
