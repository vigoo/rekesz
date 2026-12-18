use super::*;
use image::{ImageBuffer, Rgb};
use test_r::test;

#[test]
fn stores_and_loads_an_image_with_its_render_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jpg");
    fs::write(&source, b"source identity").unwrap();
    let cache = DiskRenderCache::new(directory.path().join("cache"));
    let request = RenderRequest::new(
        source,
        crate::rendering::RenderVariant::Thumbnail { width: 300 },
    );
    let rendered = RenderedImage {
        image: DynamicImage::ImageRgb8(ImageBuffer::from_pixel(2, 1, Rgb([1, 2, 3]))),
        metadata: RenderMetadata {
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (2, 1),
            output_dimensions: (2, 1),
            variant: request.variant,
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    };
    let settings = PhotographicSettings::default();
    let identity = source_identity(&request).unwrap().unwrap();
    cache
        .store(&request, &identity, &settings, &rendered)
        .unwrap();
    let loaded = cache.load(&request, &identity, &settings).unwrap().unwrap();
    assert_eq!(loaded.image.width(), 2);
    assert_eq!(loaded.metadata, rendered.metadata);
}

#[test]
fn usage_reports_complete_entries_and_the_cache_budget() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let cache = DiskRenderCache::new(root.clone());
    assert_eq!(
        cache.usage().unwrap(),
        DiskCacheUsage {
            max_bytes: DEFAULT_CACHE_BYTES,
            ..DiskCacheUsage::default()
        }
    );

    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("entry.qoi"), [0_u8; 10]).unwrap();
    fs::write(root.join("entry.json"), [0_u8; 20]).unwrap();
    fs::write(root.join("entry.access"), [0_u8; 5]).unwrap();
    fs::write(root.join("orphan.json"), [0_u8; 100]).unwrap();

    assert_eq!(
        cache.usage().unwrap(),
        DiskCacheUsage {
            used_bytes: 35,
            max_bytes: DEFAULT_CACHE_BYTES,
            entries: 1,
        }
    );
}

#[test]
fn phase_d_recipe_and_action_metadata_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jpg");
    fs::write(&source, b"source identity").unwrap();
    let cache = DiskRenderCache::new(directory.path().join("cache"));
    let recipe = crate::catalog::DevelopRecipe {
        upright_homography: Some([1.0, 0.0, 0.05, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        lens_distortion: Some(10.0),
        heal_spots: vec![crate::catalog::HealSpot {
            kind: crate::catalog::HealKind::Heal,
            destination: [1.0, 1.0],
            source: [0.0, 0.0],
            radius: 0.1,
            opacity: 0.8,
            feather: 0.25,
        }],
        grain: Some(crate::catalog::GrainRecipe {
            amount: 20.0,
            size: 30.0,
            roughness: 50.0,
            seed: 42,
        }),
        ..crate::catalog::DevelopRecipe::default()
    };
    let identity = crate::rendering::RenderIdentity {
        mode: crate::rendering::RenderMode::Developed,
        recipe_digest: recipe.digest().unwrap(),
        renderer_model: crate::catalog::RENDERER_MODEL_VERSION,
    };
    let request = RenderRequest::with_identity(
        source,
        crate::rendering::RenderVariant::Thumbnail { width: 300 },
        identity,
    );
    let phase_d_actions = crate::rendering::develop::actions::HEAL
        | crate::rendering::develop::actions::LENS
        | crate::rendering::develop::actions::UPRIGHT
        | crate::rendering::develop::actions::GRAIN;
    let rendered = RenderedImage {
        image: DynamicImage::ImageRgb8(ImageBuffer::from_pixel(2, 1, Rgb([1, 2, 3]))),
        metadata: RenderMetadata {
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (2, 1),
            output_dimensions: (2, 1),
            variant: request.variant,
            orientation_applied: None,
            face_transform: None,
            develop: Some(crate::rendering::DevelopRenderMetadata {
                identity,
                recipe,
                applied_actions: phase_d_actions,
                fidelity_warnings: crate::rendering::develop::warnings::APPROXIMATED,
            }),
        },
    };
    let settings = PhotographicSettings::default();
    let source_identity = source_identity(&request).unwrap().unwrap();
    cache
        .store(&request, &source_identity, &settings, &rendered)
        .unwrap();
    let loaded = cache
        .load(&request, &source_identity, &settings)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.metadata, rendered.metadata);
    assert_eq!(
        loaded.metadata.develop.unwrap().applied_actions,
        phase_d_actions
    );
}

#[test]
fn recipe_and_mode_are_part_of_the_cache_key() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.jpg");
    fs::write(&source, b"source").unwrap();
    let baseline = RenderRequest::new(
        source.clone(),
        crate::rendering::RenderVariant::Thumbnail { width: 300 },
    );
    let developed = RenderRequest::with_identity(
        source,
        baseline.variant,
        crate::rendering::RenderIdentity {
            mode: crate::rendering::RenderMode::Developed,
            recipe_digest: [7; 32],
            renderer_model: 1,
        },
    );
    let identity = source_identity(&baseline).unwrap().unwrap();
    let settings = PhotographicSettings::default();
    assert_ne!(
        cache_key(&baseline, &identity, &settings).unwrap(),
        cache_key(&developed, &identity, &settings).unwrap()
    );
}

#[test]
fn persisted_cache_protocol_constants_are_stable() {
    assert_eq!(CACHE_VERSION, "render-v2");
    assert_eq!(
        cache_extension(RenderVariant::Preview {
            max_width: 1,
            max_height: 1
        }),
        "qoi"
    );
    assert_eq!(
        cache_format(RenderVariant::Preview {
            max_width: 1,
            max_height: 1
        }),
        ImageFormat::Qoi
    );
    assert_eq!(
        cache_extension(RenderVariant::Thumbnail { width: 1 }),
        "png"
    );
    assert_eq!(
        cache_format(RenderVariant::Thumbnail { width: 1 }),
        ImageFormat::Png
    );

    let request = RenderRequest::with_identity(
        PathBuf::from("/compat/source.nef"),
        RenderVariant::Preview {
            max_width: 1_200,
            max_height: 800,
        },
        crate::rendering::RenderIdentity {
            mode: crate::rendering::RenderMode::Developed,
            recipe_digest: [7; 32],
            renderer_model: 2,
        },
    );
    let identity = SourceIdentity {
        length: 123_456,
        modified_seconds: 1_700_000_000,
        modified_nanos: 123_000_000,
    };
    assert_eq!(
        cache_key(&request, &identity, &PhotographicSettings::default()).unwrap(),
        "dae5d3a347b8e3fb668e0eb195e1070d5817bf0a207bcce07a37d366d5501f5f"
    );
}

#[test]
fn cleanup_removes_the_least_recently_accessed_entry() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let cache = DiskRenderCache::new(root.clone());
    let settings = PhotographicSettings::default();
    let rendered = RenderedImage {
        image: DynamicImage::ImageRgb8(ImageBuffer::from_pixel(8, 8, Rgb([1, 2, 3]))),
        metadata: RenderMetadata {
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (8, 8),
            output_dimensions: (8, 8),
            variant: crate::rendering::RenderVariant::Thumbnail { width: 300 },
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    };
    let first = directory.path().join("first.jpg");
    let second = directory.path().join("second.jpg");
    fs::write(&first, b"first").unwrap();
    fs::write(&second, b"second").unwrap();
    let first_request = RenderRequest::new(first, rendered.metadata.variant);
    let second_request = RenderRequest::new(second, rendered.metadata.variant);
    let first_identity = source_identity(&first_request).unwrap().unwrap();
    let second_identity = source_identity(&second_request).unwrap().unwrap();
    cache
        .store(&first_request, &first_identity, &settings, &rendered)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    cache
        .store(&second_request, &second_identity, &settings, &rendered)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    cache
        .load(&first_request, &first_identity, &settings)
        .unwrap()
        .unwrap();
    let first_key = cache_key(&first_request, &first_identity, &settings).unwrap();
    let second_key = cache_key(&second_request, &second_identity, &settings).unwrap();
    assert!(!root.join(format!("{first_key}.access")).exists());
    assert!(!root.join(format!("{second_key}.access")).exists());
    // Dropping the cache persists the compact LRU index for the next session.
    drop(cache);
    assert!(root.join(LRU_INDEX_FILENAME).is_file());

    let entry_size = |key: &str| {
        ["png", "json"]
            .into_iter()
            .map(|extension| {
                fs::metadata(root.join(format!("{key}.{extension}")))
                    .unwrap()
                    .len()
            })
            .sum::<u64>()
    };
    let first_size = entry_size(&first_key);
    let second_size = entry_size(&second_key);
    let constrained = DiskRenderCache::with_max_bytes(root.clone(), first_size + second_size - 1);
    constrained.cleanup_lru().unwrap();

    assert!(root.join(format!("{first_key}.png")).exists());
    assert!(!root.join(format!("{second_key}.png")).exists());
    assert!(!root.join(format!("{second_key}.json")).exists());
}

#[test]
fn in_memory_lru_evicts_least_recently_loaded_without_access_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let settings = PhotographicSettings::default();
    let rendered = RenderedImage {
        image: DynamicImage::ImageRgb8(ImageBuffer::from_pixel(8, 8, Rgb([4, 5, 6]))),
        metadata: RenderMetadata {
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (8, 8),
            output_dimensions: (8, 8),
            variant: RenderVariant::Thumbnail { width: 300 },
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    };
    let a = directory.path().join("a.jpg");
    let b = directory.path().join("b.jpg");
    let c = directory.path().join("c.jpg");
    fs::write(&a, b"a").unwrap();
    fs::write(&b, b"b").unwrap();
    fs::write(&c, b"c").unwrap();
    let req_a = RenderRequest::new(a, rendered.metadata.variant);
    let req_b = RenderRequest::new(b, rendered.metadata.variant);
    let req_c = RenderRequest::new(c, rendered.metadata.variant);
    let id_a = source_identity(&req_a).unwrap().unwrap();
    let id_b = source_identity(&req_b).unwrap().unwrap();
    let id_c = source_identity(&req_c).unwrap().unwrap();

    // Measure single entry size using a fresh cache first.
    let probe = DiskRenderCache::new(root.clone());
    probe.store(&req_a, &id_a, &settings, &rendered).unwrap();
    let key_a = cache_key(&req_a, &id_a, &settings).unwrap();
    let one_entry_size = fs::metadata(root.join(format!("{key_a}.png")))
        .unwrap()
        .len()
        + fs::metadata(root.join(format!("{key_a}.json")))
            .unwrap()
            .len();
    probe.clear().unwrap();
    drop(probe);

    // Budget allows 2 entries, not 3.
    let cache = DiskRenderCache::with_max_bytes(root.clone(), one_entry_size * 2 + 16);
    cache.store(&req_a, &id_a, &settings, &rendered).unwrap();
    cache.store(&req_b, &id_b, &settings, &rendered).unwrap();
    // Touch `a` via load so `b` becomes least-recently-used.
    assert!(cache.load(&req_a, &id_a, &settings).unwrap().is_some());
    // Storing `c` exceeds `max_bytes` and must automatically evict `b` even
    // before `CLEANUP_INTERVAL` stores have elapsed.
    cache.store(&req_c, &id_c, &settings, &rendered).unwrap();

    let key_b = cache_key(&req_b, &id_b, &settings).unwrap();
    let key_c = cache_key(&req_c, &id_c, &settings).unwrap();
    assert!(root.join(format!("{key_a}.png")).exists());
    assert!(!root.join(format!("{key_b}.png")).exists());
    assert!(root.join(format!("{key_c}.png")).exists());
    assert!(!root.join(format!("{key_a}.access")).exists());
    assert!(!root.join(format!("{key_c}.access")).exists());
}

#[test]
fn bootstrap_migrates_legacy_access_files_and_removes_orphans() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    fs::create_dir_all(&root).unwrap();

    // Create two legacy entries with `.access` sidecars (older_key has a NEWER
    // `.access` timestamp than newer_key) plus an orphan `.json` and `.access`.
    fs::write(root.join("k_first.png"), [1_u8; 64]).unwrap();
    fs::write(root.join("k_first.json"), [2_u8; 32]).unwrap();
    fs::write(root.join("k_first.access"), b"9000000000000000000").unwrap();

    fs::write(root.join("k_second.png"), [3_u8; 64]).unwrap();
    fs::write(root.join("k_second.json"), [4_u8; 32]).unwrap();
    fs::write(root.join("k_second.access"), b"1000000000000000000").unwrap();

    fs::write(root.join("orphan.json"), [5_u8; 16]).unwrap();
    fs::write(root.join("orphan.access"), b"500").unwrap();

    // Budget fits only one entry (96 bytes), so `k_second` (lower `.access` ts)
    // must be evicted while `k_first` survives.
    let cache = DiskRenderCache::with_max_bytes(root.clone(), 120);
    cache.cleanup_lru().unwrap();

    assert!(root.join("k_first.png").exists());
    assert!(root.join("k_first.json").exists());
    assert!(!root.join("k_first.access").exists());
    assert!(!root.join("k_second.png").exists());
    assert!(!root.join("k_second.json").exists());
    assert!(!root.join("k_second.access").exists());
    assert!(!root.join("orphan.json").exists());
    assert!(!root.join("orphan.access").exists());
    assert!(root.join(LRU_INDEX_FILENAME).is_file());
}

#[test]
fn corrupt_lru_index_and_clear_are_handled_safely() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(LRU_INDEX_FILENAME), b"NOT_VALID_LRU_DATA").unwrap();
    fs::write(root.join("entry.png"), [0_u8; 32]).unwrap();
    fs::write(root.join("entry.json"), [0_u8; 16]).unwrap();
    fs::write(root.join(".tmp_inflight"), [0_u8; 8]).unwrap();

    let cache = DiskRenderCache::new(root.clone());
    cache.cleanup_lru().unwrap();
    assert_eq!(cache.usage().unwrap().entries, 1);

    cache.clear().unwrap();
    assert_eq!(cache.usage().unwrap().entries, 0);
    assert!(!root.join(LRU_INDEX_FILENAME).exists());
    // Dot-prefixed temp files created by in-flight stores are left untouched.
    assert!(root.join(".tmp_inflight").exists());
}

#[test]
fn concurrent_loads_stores_and_cleanups_stay_consistent() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let cache = DiskRenderCache::new(root);
    let settings = PhotographicSettings::default();
    let rendered = RenderedImage {
        image: DynamicImage::ImageRgb8(ImageBuffer::from_pixel(4, 4, Rgb([9, 8, 7]))),
        metadata: RenderMetadata {
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (4, 4),
            output_dimensions: (4, 4),
            variant: RenderVariant::Thumbnail { width: 128 },
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    };
    let sources: Vec<_> = (0..16)
        .map(|i| {
            let p = directory.path().join(format!("s_{i}.jpg"));
            fs::write(&p, format!("src-{i}")).unwrap();
            let req = RenderRequest::new(p, rendered.metadata.variant);
            let id = source_identity(&req).unwrap().unwrap();
            (req, id)
        })
        .collect();

    std::thread::scope(|scope| {
        for worker in 0..4 {
            let cache = cache.clone();
            let sources = &sources;
            let settings = &settings;
            let rendered = &rendered;
            scope.spawn(move || {
                for round in 0..8 {
                    let (req, id) = &sources[(worker * 4 + round) % sources.len()];
                    cache.store(req, id, settings, rendered).unwrap();
                    let loaded = cache.load(req, id, settings).unwrap();
                    assert!(loaded.is_some());
                    if round % 3 == 0 {
                        cache.cleanup_lru().unwrap();
                    }
                }
            });
        }
    });

    assert!(cache.usage().unwrap().entries > 0);
}

#[test]
fn disk_cache_normalizes_16bit_preview_for_qoi() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let cache = DiskRenderCache::new(root);
    let source = directory.path().join("hdr.tif");
    fs::write(&source, b"hdr").unwrap();
    let request = RenderRequest::new(
        source,
        RenderVariant::Preview {
            max_width: 64,
            max_height: 64,
        },
    );
    let identity = source_identity(&request).unwrap().unwrap();
    let settings = PhotographicSettings::default();
    let image = image::DynamicImage::ImageRgb16(image::ImageBuffer::from_pixel(
        4,
        4,
        image::Rgb([65535, 32768, 0]),
    ));
    let rendered = RenderedImage {
        image,
        metadata: RenderMetadata {
            source_dimensions: (4, 4),
            output_dimensions: (4, 4),
            variant: request.variant,
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    };
    cache
        .store(&request, &identity, &settings, &rendered)
        .unwrap();
    let loaded = cache
        .load(&request, &identity, &settings)
        .unwrap()
        .expect("16-bit preview should cache and reload as 8-bit QOI");
    assert_eq!(loaded.metadata.output_dimensions, (4, 4));
}

#[test]
fn set_max_bytes_evicts_when_shrunk_and_touch_refreshes_lru() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let cache = DiskRenderCache::new(root);
    let settings = PhotographicSettings::default();
    let variant = RenderVariant::Thumbnail { width: 216 };
    let rendered = RenderedImage {
        image: DynamicImage::ImageRgb8(ImageBuffer::from_pixel(4, 4, Rgb([10, 20, 30]))),
        metadata: RenderMetadata {
            source_dimensions: (4, 4),
            output_dimensions: (4, 4),
            variant,
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    };

    let make = |name: &str| {
        let p = directory.path().join(name);
        fs::write(&p, name.as_bytes()).unwrap();
        let req = RenderRequest::new(p, variant);
        let id = source_identity(&req).unwrap().unwrap();
        (req, id)
    };
    let (req_a, id_a) = make("a.jpg");
    let (req_b, id_b) = make("b.jpg");
    let (req_c, id_c) = make("c.jpg");

    cache.store(&req_a, &id_a, &settings, &rendered).unwrap();
    cache.store(&req_b, &id_b, &settings, &rendered).unwrap();
    cache.store(&req_c, &id_c, &settings, &rendered).unwrap();

    let size_a = cache
        .entry_bytes(&req_a, &id_a, &settings)
        .expect("a should be cached");
    let size_b = cache
        .entry_bytes(&req_b, &id_b, &settings)
        .expect("b should be cached");
    let size_c = cache
        .entry_bytes(&req_c, &id_c, &settings)
        .expect("c should be cached");
    assert!(size_a > 0 && size_b > 0 && size_c > 0);

    // Touch `a` so `b` becomes the oldest entry in LRU order.
    assert_eq!(
        cache.touch_and_entry_bytes(&req_a, &id_a, &settings),
        Some(size_a)
    );

    // Shrink budget to hold only 2 entries: `b` must be evicted while `a` and `c` remain.
    assert!(cache.set_max_bytes(size_a + size_c));
    assert_eq!(cache.max_bytes(), size_a + size_c);
    assert_eq!(cache.eviction_count(), 0);
    cache.prune_to_budget().unwrap();
    assert_eq!(cache.eviction_count(), 1);
    assert!(cache.contains(&req_a, &id_a, &settings));
    assert!(!cache.contains(&req_b, &id_b, &settings));
    assert!(cache.contains(&req_c, &id_c, &settings));

    // Re-open on the same directory (cold/uninitialized index) and verify
    // `touch_and_entry_bytes` works pre-bootstrap and returns `None` after `clear()`.
    let cold = DiskRenderCache::with_max_bytes(cache.inner.root.clone(), size_a + size_c);
    assert_eq!(
        cold.touch_and_entry_bytes(&req_a, &id_a, &settings),
        Some(size_a)
    );
    assert_eq!(cold.clear_count(), 0);
    cold.clear().unwrap();
    assert_eq!(cold.clear_count(), 1);
    assert_eq!(cold.touch_and_entry_bytes(&req_a, &id_a, &settings), None);
}

#[test]
fn disk_cache_normalizes_float_and_16bit_thumbnails_for_png() {
    let directory = tempfile::tempdir().unwrap();
    let cache = DiskRenderCache::new(directory.path().join("cache"));
    let settings = PhotographicSettings::default();
    let variants: &[(&str, DynamicImage)] = &[
        (
            "rgb32f.exr",
            DynamicImage::ImageRgb32F(ImageBuffer::from_pixel(4, 4, image::Rgb([0.5, 0.25, 1.0]))),
        ),
        (
            "rgba32f.exr",
            DynamicImage::ImageRgba32F(ImageBuffer::from_pixel(
                4,
                4,
                image::Rgba([0.5, 0.25, 1.0, 0.75]),
            )),
        ),
        (
            "luma16.tiff",
            DynamicImage::ImageLuma16(ImageBuffer::from_pixel(4, 4, image::Luma([32_768]))),
        ),
        (
            "rgba16.png",
            DynamicImage::ImageRgba16(ImageBuffer::from_pixel(
                4,
                4,
                image::Rgba([1000, 2000, 3000, 65_535]),
            )),
        ),
    ];
    for (name, img) in variants {
        let req = RenderRequest::new(
            PathBuf::from(format!("/photos/{name}")),
            RenderVariant::Thumbnail { width: 128 },
        );
        let id = SourceIdentity {
            length: 512,
            modified_seconds: 0,
            modified_nanos: 42,
        };
        let rendered = RenderedImage {
            image: img.clone(),
            metadata: RenderMetadata {
                source_pipeline: crate::rendering::SourcePipeline::Standard,
                photographic: None,
                source_dimensions: (4, 4),
                output_dimensions: (4, 4),
                variant: RenderVariant::Thumbnail { width: 128 },
                orientation_applied: None,
                face_transform: None,
                develop: None,
            },
        };
        cache
            .store(&req, &id, &settings, &rendered)
            .unwrap_or_else(|e| panic!("failed to store PNG thumbnail for {name}: {e}"));
        let loaded = cache
            .load(&req, &id, &settings)
            .unwrap()
            .expect("stored PNG thumbnail must reload cleanly");
        assert_eq!((loaded.image.width(), loaded.image.height()), (4, 4));
    }
}
