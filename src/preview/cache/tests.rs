use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use image::{DynamicImage, ImageBuffer, Rgba};
use test_r::test;

#[test]
fn failed_variants_are_evicted_at_capacity() {
    let mut cache = PreviewCache::new(2);
    for index in 0..3 {
        let path = PathBuf::from(format!("missing-{index}.jpg"));
        let variant = RenderVariant::face_crop(index, [0.1, 0.1, 0.4, 0.4], 100);
        let request = cache
            .begin_for(&path, variant, RenderIdentity::default())
            .unwrap();
        assert!(cache.finish_for(
            &path,
            RenderIdentity::default(),
            variant,
            request,
            PreviewState::Error("missing".into()),
        ));
    }
    assert!(matches!(
        cache.state_for_variant(
            Path::new("missing-0.jpg"),
            RenderIdentity::default(),
            RenderVariant::face_crop(0, [0.1, 0.1, 0.4, 0.4], 100),
        ),
        PreviewState::Unloaded
    ));
}

use super::*;

fn image_state() -> PreviewState {
    image_state_for(RenderVariant::Full)
}

fn image_state_for(variant: RenderVariant) -> PreviewState {
    let buffer = ImageBuffer::from_pixel(1, 1, Rgba([0, 0, 0, 255]));
    PreviewState::Loaded(Arc::new(DecodedPreview {
        image: Arc::new(DecodedImage::new(DynamicImage::ImageRgba8(buffer))),
        metadata: RenderMetadata {
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (1, 1),
            output_dimensions: (1, 1),
            variant,
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    }))
}

fn load(cache: &mut PreviewCache, path: &Path) {
    let request = cache.begin(path, RenderVariant::Full).unwrap();
    assert!(cache.finish(path, request, image_state()));
}

#[test]
fn distinct_face_variants_for_one_photo_coexist() {
    let mut cache = PreviewCache::new(4);
    let path = Path::new("group.jpg");
    let first = RenderVariant::face_crop(1, [0.1, 0.1, 0.3, 0.3], 128);
    let second = RenderVariant::face_crop(2, [0.6, 0.6, 0.8, 0.8], 128);
    let first_request = cache.begin(path, first).unwrap();
    assert!(cache.finish_for(
        path,
        RenderIdentity::default(),
        first,
        first_request,
        image_state_for(first),
    ));
    let second_request = cache.begin(path, second).unwrap();
    assert!(cache.finish_for(
        path,
        RenderIdentity::default(),
        second,
        second_request,
        image_state_for(second),
    ));
    assert!(matches!(
        cache.state_for_variant(path, RenderIdentity::default(), first),
        PreviewState::Loaded(_)
    ));
    assert!(matches!(
        cache.state_for_variant(path, RenderIdentity::default(), second),
        PreviewState::Loaded(_)
    ));
}

#[test]
fn stats_estimate_loaded_rgba_pixel_memory() {
    let mut cache = PreviewCache::new(2);
    load(&mut cache, Path::new("loaded.jpg"));
    cache
        .begin(Path::new("loading.jpg"), RenderVariant::Full)
        .unwrap();

    assert_eq!(
        cache.stats(),
        PreviewCacheStats {
            capacity: 2,
            loaded: 1,
            loading: 1,
            errors: 0,
            estimated_memory_bytes: 4,
        }
    );
}

#[test]
fn reducing_capacity_immediately_evicts_loaded_images() {
    let mut cache = PreviewCache::new(2);
    load(&mut cache, Path::new("first.jpg"));
    load(&mut cache, Path::new("second.jpg"));

    cache.set_capacity(1);

    assert_eq!(cache.stats().capacity, 1);
    assert_eq!(cache.stats().loaded, 1);
    assert!(matches!(
        cache.state(Path::new("first.jpg")),
        PreviewState::Unloaded
    ));
}

#[test]
fn larger_preview_satisfies_smaller_request() {
    let mut cache = PreviewCache::new(1);
    let path = Path::new("raw.cr3");
    let large = RenderVariant::Preview {
        max_width: 3840,
        max_height: 2160,
    };
    let request = cache.begin(path, large).unwrap();
    cache.finish(path, request, image_state_for(large));
    assert!(
        cache
            .begin(
                path,
                RenderVariant::Preview {
                    max_width: 1920,
                    max_height: 1080,
                }
            )
            .is_none()
    );
    assert!(
        cache
            .begin(
                path,
                RenderVariant::Preview {
                    max_width: 5120,
                    max_height: 2880,
                }
            )
            .is_some()
    );
}

#[test]
fn loaded_full_frame_for_excludes_face_crops_and_prefers_largest_thumbnail() {
    let mut cache = PreviewCache::new(4);
    let path = Path::new("portrait.jpg");
    let identity = RenderIdentity::default();

    let face_crop = RenderVariant::face_crop(7, [0.2, 0.2, 0.6, 0.6], 480);
    let req_crop = cache.begin_for(path, face_crop, identity).unwrap();
    let crop_img = image::DynamicImage::new_rgba8(480, 480);
    let mut crop_meta = match image_state_for(face_crop) {
        PreviewState::Loaded(p) => p.metadata.clone(),
        _ => unreachable!(),
    };
    crop_meta.output_dimensions = (480, 480);
    cache.finish_for(
        path,
        identity,
        face_crop,
        req_crop,
        PreviewState::Loaded(Arc::new(DecodedPreview {
            image: Arc::new(DecodedImage::new(crop_img)),
            metadata: crop_meta,
        })),
    );
    assert!(
        cache.loaded_full_frame_for(path, identity).is_none(),
        "FaceCrop must never be returned as a full-frame thumbnail fallback"
    );

    let thumb_1x = RenderVariant::Thumbnail { width: 216 };
    let req_1x = cache.begin_for(path, thumb_1x, identity).unwrap();
    cache.finish_for(path, identity, thumb_1x, req_1x, image_state_for(thumb_1x));
    let got = cache.loaded_full_frame_for(path, identity).unwrap();
    assert_eq!(got.metadata.variant, thumb_1x);
}

#[test]
fn evicts_least_recently_used_loaded_image() {
    let mut cache = PreviewCache::new(2);
    let first = Path::new("first");
    let second = Path::new("second");
    let third = Path::new("third");
    load(&mut cache, first);
    load(&mut cache, second);
    cache.mark_used(first);
    load(&mut cache, third);
    assert!(matches!(cache.state(first), PreviewState::Loaded(_)));
    assert!(matches!(cache.state(second), PreviewState::Unloaded));
    assert!(matches!(cache.state(third), PreviewState::Loaded(_)));
}

#[test]
fn negative_results_do_not_consume_image_capacity() {
    let mut cache = PreviewCache::new(1);
    let missing = Path::new("missing");
    let image = Path::new("image");
    let request = cache.begin(missing, RenderVariant::Full).unwrap();
    cache.finish(missing, request, PreviewState::Error("missing".into()));
    load(&mut cache, image);
    assert!(matches!(cache.state(missing), PreviewState::Error(_)));
    assert!(matches!(cache.state(image), PreviewState::Loaded(_)));
}

#[test]
fn clear_rejects_completion_from_previous_generation() {
    let mut cache = PreviewCache::new(1);
    let path = Path::new("image");
    let old_request = cache.begin(path, RenderVariant::Full).unwrap();
    cache.clear();
    let new_request = cache.begin(path, RenderVariant::Full).unwrap();
    assert!(!cache.finish(path, old_request, image_state()));
    assert!(matches!(cache.state(path), PreviewState::Loading(id) if id == new_request));
}

#[test]
fn baseline_and_developed_entries_coexist() {
    let mut cache = PreviewCache::new(2);
    let path = Path::new("image");
    let developed = RenderIdentity {
        mode: crate::rendering::RenderMode::Developed,
        recipe_digest: [7; 32],
        renderer_model: crate::catalog::RENDERER_MODEL_VERSION,
    };
    let baseline = cache
        .begin_for(path, RenderVariant::Full, RenderIdentity::default())
        .unwrap();
    cache.finish_for(
        path,
        RenderIdentity::default(),
        RenderVariant::Full,
        baseline,
        image_state(),
    );
    let request = cache
        .begin_for(path, RenderVariant::Full, developed)
        .unwrap();
    cache.finish_for(path, developed, RenderVariant::Full, request, image_state());
    assert!(matches!(
        cache.state_for(path, RenderIdentity::default()),
        PreviewState::Loaded(_)
    ));
    assert!(matches!(
        cache.state_for(path, developed),
        PreviewState::Loaded(_)
    ));
}

#[test]
fn completion_order_does_not_override_usage_order() {
    let mut cache = PreviewCache::new(1);
    let first = Path::new("first");
    let second = Path::new("second");
    let first_request = cache.begin(first, RenderVariant::Full).unwrap();
    let second_request = cache.begin(second, RenderVariant::Full).unwrap();
    cache.finish(second, second_request, image_state());
    cache.finish(first, first_request, image_state());
    assert!(matches!(cache.state(first), PreviewState::Unloaded));
    assert!(matches!(cache.state(second), PreviewState::Loaded(_)));
}

#[test]
fn cancelling_matching_request_restores_unloaded_state() {
    let mut cache = PreviewCache::new(1);
    let path = Path::new("cancelled");
    let request = cache.begin(path, RenderVariant::Full).unwrap();
    assert!(cache.cancel(path, request));
    assert!(matches!(cache.state(path), PreviewState::Unloaded));
    assert!(!cache.cancel(path, request));
}

#[test]
fn eviction_and_clear_queue_image_ids_for_gpu_release() {
    let mut cache = PreviewCache::new(1);
    load(&mut cache, Path::new("first.jpg"));
    assert!(cache.take_evicted_ids().is_empty());

    // Loading a second image evicts the first and queues its image id.
    load(&mut cache, Path::new("second.jpg"));
    let evicted = cache.take_evicted_ids();
    assert_eq!(evicted.len(), 1);
    assert!(cache.take_evicted_ids().is_empty());

    // Clearing queues all remaining loaded image ids.
    cache.clear();
    assert_eq!(cache.take_evicted_ids().len(), 1);
}

#[test]
fn pinned_visible_entries_survive_speculative_eviction() {
    let mut cache = PreviewCache::new(4);
    let variant = RenderVariant::Thumbnail { width: 216 };
    let identity = RenderIdentity::default();
    let visible_a = PathBuf::from("visible-a.jpg");
    let visible_b = PathBuf::from("visible-b.jpg");

    for path in [&visible_a, &visible_b] {
        let req = cache.begin_for(path, variant, identity).unwrap();
        assert!(cache.finish_for(path, identity, variant, req, image_state_for(variant)));
    }
    cache.set_pinned_for_scope(
        2,
        [
            (visible_a.clone(), identity, variant),
            (visible_b.clone(), identity, variant),
        ],
    );

    // Load 10 speculative entries — well beyond capacity 4 — without touching
    // the visible entries again.
    for index in 0..10 {
        let path = PathBuf::from(format!("idle-{index}.jpg"));
        let req = cache.begin_for(&path, variant, identity).unwrap();
        assert!(cache.finish_for(&path, identity, variant, req, image_state_for(variant)));
    }

    assert_eq!(cache.stats().loaded, 4);
    assert!(matches!(
        cache.state_for_variant(&visible_a, identity, variant),
        PreviewState::Loaded(_)
    ));
    assert!(matches!(
        cache.state_for_variant(&visible_b, identity, variant),
        PreviewState::Loaded(_)
    ));

    // Once unpinned, visible entries become evictable again.
    cache.clear_pinned_scope(2);
    for index in 10..16 {
        let path = PathBuf::from(format!("idle-{index}.jpg"));
        let req = cache.begin_for(&path, variant, identity).unwrap();
        assert!(cache.finish_for(&path, identity, variant, req, image_state_for(variant)));
    }
    assert!(matches!(
        cache.state_for_variant(&visible_a, identity, variant),
        PreviewState::Unloaded
    ));
}

#[test]
fn touch_for_variant_refreshes_lru_order() {
    let mut cache = PreviewCache::new(2);
    let variant = RenderVariant::Thumbnail { width: 216 };
    let identity = RenderIdentity::default();
    for name in ["first.jpg", "second.jpg"] {
        let path = Path::new(name);
        let req = cache.begin_for(path, variant, identity).unwrap();
        assert!(cache.finish_for(path, identity, variant, req, image_state_for(variant)));
    }
    cache.touch_for_variant(Path::new("first.jpg"), identity, variant);
    let third = Path::new("third.jpg");
    let req = cache.begin_for(third, variant, identity).unwrap();
    assert!(cache.finish_for(third, identity, variant, req, image_state_for(variant)));

    assert!(matches!(
        cache.state_for_variant(Path::new("first.jpg"), identity, variant),
        PreviewState::Loaded(_)
    ));
    assert!(matches!(
        cache.state_for_variant(Path::new("second.jpg"), identity, variant),
        PreviewState::Unloaded
    ));
}
