use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use image::{DynamicImage, ImageBuffer, Rgba};
use test_r::test;

use super::*;
use crate::rendering::{RenderMetadata, SourcePipeline};

// CI runners are slower and more contended than dev machines; REKESZ_TEST_TIMING_SCALE
// stretches the timing guards without weakening them locally.
fn scaled_budget(budget: Duration) -> Duration {
    let scale = std::env::var("REKESZ_TEST_TIMING_SCALE")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0)
        .max(1.0);
    budget.mul_f64(scale)
}

fn cache_write_fixture() -> (tempfile::TempDir, RenderBackend, CacheWrite) {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.png");
    std::fs::write(&source, b"identity").unwrap();
    let backend = RenderBackend::new(directory.path().join("cache"));
    let request = RenderRequest::new(source, RenderVariant::Thumbnail { width: 4 });
    let identity = backend.source_identity(&request).unwrap().unwrap();
    let rendered = Arc::new(RenderedImage {
        image: DynamicImage::ImageRgba8(ImageBuffer::from_pixel(1, 1, Rgba([1, 2, 3, 255]))),
        metadata: RenderMetadata {
            source_pipeline: SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (1, 1),
            output_dimensions: (1, 1),
            variant: request.variant,
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    });
    (
        directory,
        backend,
        CacheWrite {
            request,
            identity,
            rendered,
        },
    )
}

#[test]
fn durable_background_writes_wait_for_bounded_queue_capacity() {
    let (_directory, _backend, write) = cache_write_fixture();
    let make_write = || CacheWrite {
        request: write.request.clone(),
        identity: write.identity.clone(),
        rendered: write.rendered.clone(),
    };
    let shared = Arc::new((
        Mutex::new(CacheWriterQueue {
            items: VecDeque::from([make_write()]),
            writing: false,
            closed: false,
            enqueued_seq: 1,
            completed_seq: 0,
        }),
        Condvar::new(),
    ));
    let writer = Arc::new(CacheWriter {
        shared: Arc::clone(&shared),
        capacity: 1,
        worker: Mutex::new(None),
        metrics: Arc::new(PipelineMetrics::default()),
    });
    let cancellation = Arc::new(AtomicBool::new(false));
    let waiter = {
        let writer = writer.clone();
        let cancellation = cancellation.clone();
        let write = make_write();
        std::thread::spawn(move || writer.write(write, true, &cancellation))
    };
    std::thread::sleep(Duration::from_millis(30));
    assert!(!waiter.is_finished());
    {
        let (lock, wake) = &*shared;
        assert!(lock.lock().unwrap().items.pop_front().is_some());
        wake.notify_all();
    }
    waiter.join().unwrap();
    let (lock, _) = &*shared;
    assert_eq!(lock.lock().unwrap().items.len(), 1);
}

#[test]
fn foreground_cache_write_drops_immediately_when_queue_is_full() {
    let (_directory, _backend, write) = cache_write_fixture();
    let make_write = || CacheWrite {
        request: write.request.clone(),
        identity: write.identity.clone(),
        rendered: write.rendered.clone(),
    };
    let shared = Arc::new((
        Mutex::new(CacheWriterQueue {
            items: VecDeque::from([make_write()]),
            writing: false,
            closed: false,
            enqueued_seq: 1,
            completed_seq: 0,
        }),
        Condvar::new(),
    ));
    let metrics = Arc::new(PipelineMetrics::default());
    let writer = CacheWriter {
        shared,
        capacity: 1,
        worker: Mutex::new(None),
        metrics: Arc::clone(&metrics),
    };
    writer.write(make_write(), false, &AtomicBool::new(false));
    assert_eq!(metrics.dropped_cache_writes.load(Ordering::Relaxed), 1);
    let snap = writer.snapshot();
    assert_eq!(snap.queued, 1);
    assert_eq!(snap.capacity, 1);
    assert_eq!(snap.dropped, 1);

    // Popping the item while marking `writing = true` must still report queued = 1.
    {
        let mut queue = writer.shared.0.lock().unwrap();
        queue.items.clear();
        queue.writing = true;
    }
    assert_eq!(writer.snapshot().queued, 1);
}

#[test]
fn writer_drop_drains_queue_and_cache_reopens() {
    let (directory, backend, write) = cache_write_fixture();
    let request = write.request.clone();
    let identity = write.identity.clone();
    let metrics = Arc::new(PipelineMetrics::default());
    let writer = CacheWriter::new(Arc::new(backend), metrics, 2);
    writer.write(write, true, &AtomicBool::new(false));
    drop(writer);

    let reopened = RenderBackend::new(directory.path().join("cache"));
    assert!(
        reopened
            .lookup_cache(&request, Some(&identity))
            .unwrap()
            .is_some()
    );
}

#[test]
fn staged_pipeline_persists_generated_thumbnail() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.png");
    DynamicImage::ImageRgba8(ImageBuffer::from_pixel(8, 8, Rgba([1, 2, 3, 255])))
        .save(&source)
        .unwrap();
    let pipeline =
        RenderPipeline::with_source_cache_capacity(directory.path().join("cache"), 2, 2, 1);
    let variant = RenderVariant::Thumbnail { width: 4 };
    assert!(
        pipeline
            .render(
                source.clone(),
                variant,
                true,
                false,
                &Arc::new(AtomicBool::new(false))
            )
            .is_ok()
    );
    assert_eq!(pipeline.stats().cache_misses, 1);
    let request = RenderRequest::new(source, variant);
    let identity = pipeline.backend.source_identity(&request).unwrap().unwrap();
    let deadline = std::time::Instant::now() + scaled_budget(Duration::from_secs(2));
    while std::time::Instant::now() < deadline {
        if pipeline
            .backend
            .lookup_cache(&request, Some(&identity))
            .unwrap()
            .is_some()
        {
            return;
        }
        std::thread::yield_now();
    }
    panic!("deferred cache write did not become visible");
}

#[test]
fn face_crop_disk_policy_controls_persistent_cache_writes() {
    for (durable, expected) in [(false, false), (true, true)] {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.png");
        DynamicImage::ImageRgba8(ImageBuffer::from_pixel(32, 32, Rgba([1, 2, 3, 255])))
            .save(&source)
            .unwrap();
        let pipeline =
            RenderPipeline::with_source_cache_capacity(directory.path().join("cache"), 2, 2, 1);
        let variant = RenderVariant::face_crop(7, [0.1, 0.1, 0.9, 0.9], 16);
        pipeline
            .render(
                source.clone(),
                variant,
                true,
                durable,
                &Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
        let request = RenderRequest::new(source, variant);
        let identity = pipeline.backend.source_identity(&request).unwrap().unwrap();
        let deadline = std::time::Instant::now() + scaled_budget(Duration::from_secs(2));
        let mut cached = false;
        while std::time::Instant::now() < deadline {
            cached = pipeline
                .backend
                .lookup_cache(&request, Some(&identity))
                .unwrap()
                .is_some();
            if cached || !expected {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(cached, expected, "pipeline stats: {:?}", pipeline.stats());
        if expected {
            assert!(pipeline.disk_cache_usage().unwrap().entries > 0);
            pipeline.clear_disk_cache().unwrap();
            assert_eq!(pipeline.disk_cache_usage().unwrap().entries, 0);
            assert!(
                pipeline
                    .backend
                    .lookup_cache(&request, Some(&identity))
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn face_crop_disk_to_memory_only_transition_bypasses_and_purges_shared_cache() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.png");
    DynamicImage::ImageRgba8(ImageBuffer::from_pixel(32, 32, Rgba([7, 8, 9, 255])))
        .save(&source)
        .unwrap();
    let cache = directory.path().join("cache");
    let variant = RenderVariant::face_crop(11, [0.1, 0.1, 0.9, 0.9], 16);
    let disk = RenderPipeline::with_source_cache_capacity(cache.clone(), 2, 2, 1);
    disk.render(
        source.clone(),
        variant,
        true,
        true,
        &Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let request = RenderRequest::new(source.clone(), variant);
    let identity = disk.backend.source_identity(&request).unwrap().unwrap();
    let deadline = std::time::Instant::now() + scaled_budget(Duration::from_secs(2));
    while disk
        .backend
        .lookup_cache(&request, Some(&identity))
        .unwrap()
        .is_none()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "cache write timed out"
        );
        std::thread::yield_now();
    }

    // A new pipeline models a restart or settings transition sharing the old
    // cache. MemoryOnly must not consume the pre-existing disk derivative.
    let memory_only = RenderPipeline::with_source_cache_capacity(cache, 2, 2, 1);
    let hits_before = memory_only.stats().cache_hits;
    memory_only
        .render(
            source,
            variant,
            true,
            false,
            &Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    assert_eq!(memory_only.stats().cache_hits, hits_before);
    memory_only.clear_disk_cache().unwrap();
    assert_eq!(memory_only.disk_cache_usage().unwrap().entries, 0);
}
