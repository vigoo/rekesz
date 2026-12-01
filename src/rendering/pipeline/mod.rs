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
        plan::{RenderPlan, RenderStage},
    },
    scheduler::{PromotionCell, ResourceBroker, ResourceKind, TaskPriority},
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
    /// avoiding disk reads, decodes, `.access` writes, and `cache_hits` churn.
    pub fn has_disk_cache(
        &self,
        path: &std::path::Path,
        variant: RenderVariant,
        render_identity: RenderIdentity,
    ) -> bool {
        if matches!(variant, RenderVariant::Full) {
            return false;
        }
        let request = RenderRequest {
            path: path.to_path_buf(),
            variant,
            identity: render_identity,
        };
        let Ok(identity) = self.backend.source_identity(&request) else {
            return false;
        };
        self.backend.has_disk_cache(&request, identity.as_ref())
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
        self.render_with_decode_cache(invocation, None, cancelled, true, None)
    }

    pub fn render_with_recipe_promotable(
        &self,
        invocation: RenderInvocation<'_>,
        promotion: Option<&PromotionCell>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        self.render_with_decode_cache(invocation, promotion, cancelled, true, None)
    }

    pub fn render_analysis(
        &self,
        invocation: RenderInvocation<'_>,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        self.render_with_decode_cache(
            invocation,
            None,
            cancelled,
            false,
            Some(crate::rendering::analysis_memory_budget()),
        )
    }

    fn render_with_decode_cache(
        &self,
        invocation: RenderInvocation<'_>,
        promotion: Option<&PromotionCell>,
        cancelled: &Arc<AtomicBool>,
        cache_decoded_source: bool,
        analysis_memory_budget: Option<usize>,
    ) -> Result<Arc<RenderedImage>, Arc<str>> {
        let RenderInvocation {
            path,
            variant,
            render_identity,
            recipe,
            priority,
            durable_cache_write,
        } = invocation;
        let acquire_permit = |kind: ResourceKind| match promotion {
            Some(cell) => self
                .broker
                .acquire_promotable(kind, cell.clone(), cancelled)
                .map(|(permit, _)| permit),
            None => self.broker.acquire(kind, priority, cancelled),
        };
        let mut plan = RenderPlan::compile(path.clone(), variant, render_identity, recipe)
            .map_err(Arc::from)?;
        if let Some(budget) = analysis_memory_budget {
            plan.set_analysis_memory_budget(budget);
        }
        plan.set_lens_correction(
            analysis_memory_budget.is_none() && !matches!(variant, RenderVariant::FaceCrop { .. }),
        );
        let request = plan.request().clone();
        if cancelled.load(Ordering::Acquire) {
            return Err("render cancelled".into());
        }
        let (identity, cached) = if !durable_cache_write && analysis_memory_budget.is_some() {
            // Face analysis uses transient previews and never writes or reads
            // durable disk derivatives; skip disk cache probes completely.
            (None, Ok(None))
        } else {
            let Some(_permit) = acquire_permit(ResourceKind::DiskIo) else {
                return Err("render cancelled".into());
            };
            if cancelled.load(Ordering::Acquire) {
                return Err("render cancelled".into());
            }
            let started = Instant::now();
            let identity = self.backend.source_identity(&request).unwrap_or(None);
            self.metrics.source_identity.record(started);
            let started = Instant::now();
            let cached =
                if matches!(variant, RenderVariant::FaceCrop { .. }) && !durable_cache_write {
                    Ok(None)
                } else {
                    self.backend.lookup_cache(&request, identity.as_ref())
                };
            self.metrics.cache_lookup.record(started);
            (identity, cached)
        };
        match cached {
            Ok(Some(rendered)) => {
                self.metrics.cache_hits.fetch_add(1, Ordering::Relaxed);
                return Ok(Arc::new(rendered));
            }
            Ok(None) if variant == RenderVariant::Full => {
                self.metrics.cache_bypasses.fetch_add(1, Ordering::Relaxed);
            }
            Ok(None) => {
                self.metrics.cache_misses.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                self.metrics
                    .cache_read_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        if cancelled.load(Ordering::Acquire) {
            return Err("render cancelled".into());
        }
        let decode_started = Instant::now();
        let is_raw = plan.is_raw_decode();
        let decode_with_permits = || {
            let Some(_permit) = acquire_permit(ResourceKind::Cpu) else {
                return Err(image::ImageError::Decoding(
                    image::error::DecodingError::new(
                        image::error::ImageFormatHint::Unknown,
                        "render cancelled",
                    ),
                ));
            };
            let _raw_permit = if is_raw {
                let Some(permit) = acquire_permit(ResourceKind::RawDecode) else {
                    return Err(image::ImageError::Decoding(
                        image::error::DecodingError::new(
                            image::error::ImageFormatHint::Unknown,
                            "render cancelled",
                        ),
                    ));
                };
                Some(permit)
            } else {
                None
            };
            if cancelled.load(Ordering::Acquire) {
                return Err(image::ImageError::Decoding(
                    image::error::DecodingError::new(
                        image::error::ImageFormatHint::Unknown,
                        "render cancelled",
                    ),
                ));
            }
            if is_raw {
                crate::scheduler::shared_compute_pool()
                    .install(|| self.backend.decode_source(&plan, cancelled))
            } else {
                self.backend.decode_source(&plan, cancelled)
            }
        };
        // Acquire CPU/RAW decode permits ONLY inside the miss closure so
        // concurrent waiters on `DecodedSourceCache::Loading` and cache hits
        // never pin decode permits while waiting.
        let decoded = if cache_decoded_source && plan.caches_decoded_source() {
            let key = identity.clone().map(|identity| DecodedSourceKey {
                path: path.clone(),
                identity,
            });
            match key {
                Some(key) => {
                    self.decoded_sources
                        .get_or_decode(key, cancelled, decode_with_permits)
                }
                None => decode_with_permits(),
            }
        } else {
            decode_with_permits()
        };
        self.metrics.source_decode.record(decode_started);
        let rendered = decoded.and_then(|decoded| {
            let Some(_permit) = acquire_permit(ResourceKind::Cpu) else {
                return Err(image::ImageError::Decoding(
                    image::error::DecodingError::new(
                        image::error::ImageFormatHint::Unknown,
                        "render cancelled",
                    ),
                ));
            };
            let needs_raw_pool = decoded.raw_linear.is_some();
            let _raw_permit = if needs_raw_pool {
                let Some(permit) = acquire_permit(ResourceKind::RawDecode) else {
                    return Err(image::ImageError::Decoding(
                        image::error::DecodingError::new(
                            image::error::ImageFormatHint::Unknown,
                            "render cancelled",
                        ),
                    ));
                };
                Some(permit)
            } else {
                None
            };
            let transform_started = Instant::now();
            let result = if needs_raw_pool {
                crate::scheduler::shared_compute_pool()
                    .install(|| self.backend.render_source(&plan, decoded, cancelled))
            } else {
                self.backend.render_source(&plan, decoded, cancelled)
            };
            self.metrics.derivative_transform.record(transform_started);
            result
        });
        match rendered {
            Ok(rendered) => {
                // Once pixels are already computed, return them so the
                // scheduler can deliver them to any live successor instead of
                // discarding completed work; if cancelled or promoted to
                // foreground mid-render, never block on a full cache-writer queue.
                let was_cancelled = cancelled.load(Ordering::Acquire);
                let promoted_foreground = promotion.is_some_and(|cell| cell.get().is_foreground());
                let rendered = Arc::new(rendered);
                let cache_write_allowed = plan.includes(RenderStage::CacheWriteEligible)
                    && (!matches!(variant, RenderVariant::FaceCrop { .. }) || durable_cache_write);
                if cache_write_allowed && let Some(identity) = identity {
                    self.cache_writer.write(
                        CacheWrite {
                            request,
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
