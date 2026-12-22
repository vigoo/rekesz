use super::*;
use std::{
    collections::HashSet,
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};
use test_r::test;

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

#[test]
fn reserved_catalog_directory_is_not_discovered() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(crate::catalog::CATALOG_DIR)).unwrap();
    fs::create_dir(root.path().join("visible")).unwrap();
    let scan = scan_directory(root.path(), RawJpegPreference::Raw).unwrap();
    assert_eq!(scan.directories, [root.path().join("visible")]);
}

#[test]
fn recognizes_raw_and_heif_extensions_case_insensitively() {
    for name in [
        "photo.nef",
        "photo.NEF",
        "photo.cr3",
        "photo.HEIC",
        "photo.heif",
    ] {
        assert!(is_supported_image(Path::new(name)), "{name}");
    }
    assert!(!is_supported_image(Path::new("notes.txt")));
}

#[test]
fn promoting_a_queued_directory_overtakes_background_scans() {
    let root = tempfile::tempdir().unwrap();
    let background_path = root.path().join("background");
    let selected_path = root.path().join("selected");
    fs::create_dir(&background_path).unwrap();
    fs::create_dir(&selected_path).unwrap();

    let broker = ResourceBroker::new(2, 1, 2);
    let cancelled = AtomicBool::new(false);
    let held_a = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Interactive, &cancelled)
        .unwrap();
    let held_b = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Interactive, &cancelled)
        .unwrap();
    let scanner = DirectoryScanner::new(broker.clone());
    let (finished_tx, finished_rx) = mpsc::channel();
    for path in [background_path.clone(), selected_path.clone()] {
        let scanner = scanner.clone();
        let finished_tx = finished_tx.clone();
        thread::spawn(move || {
            scanner
                .scan(
                    &path,
                    RawJpegPreference::Raw,
                    DirectoryScanPriority::Background,
                )
                .unwrap();
            finished_tx.send(path).unwrap();
        });
    }

    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    loop {
        if broker.snapshot().disk_io.waiters == 2 {
            break;
        }
        assert!(Instant::now() < deadline, "scans did not enter the queue");
        thread::yield_now();
    }

    scanner.promote(&selected_path, DirectoryScanPriority::Interactive);
    // Freeing one permit leaves only the foreground reserve slot: only the
    // promoted scan can claim it immediately.
    drop(held_a);
    assert_eq!(
        finished_rx
            .recv_timeout(scaled_budget(Duration::from_secs(2)))
            .unwrap(),
        selected_path
    );

    // Release the remaining permit so the background scan finishes cleanly.
    drop(held_b);
    assert_eq!(
        finished_rx
            .recv_timeout(scaled_budget(Duration::from_secs(2)))
            .unwrap(),
        background_path
    );
}

#[test]
fn deduplicates_cr3_jpeg_pairs_according_to_preference() {
    let paths = vec![
        PathBuf::from("IMG_1.JPG"),
        PathBuf::from("IMG_1.CR3"),
        PathBuf::from("IMG_1.PNG"),
        PathBuf::from("IMG_2.JPG"),
    ];
    let (raw, companions) = deduplicate_cr3_jpeg_pairs(paths.clone(), RawJpegPreference::Raw);
    assert!(raw.contains(&PathBuf::from("IMG_1.CR3")));
    assert!(!raw.contains(&PathBuf::from("IMG_1.JPG")));
    assert!(raw.contains(&PathBuf::from("IMG_2.JPG")));
    assert!(raw.contains(&PathBuf::from("IMG_1.PNG")));
    // The collapsed JPEG is remembered as the raw's thumbnail companion.
    assert_eq!(
        companions.get(&PathBuf::from("IMG_1.CR3")),
        Some(&PathBuf::from("IMG_1.JPG"))
    );
    assert_eq!(companions.len(), 1);

    let (jpeg, jpeg_companions) = deduplicate_cr3_jpeg_pairs(paths, RawJpegPreference::Jpeg);
    assert!(jpeg.contains(&PathBuf::from("IMG_1.JPG")));
    assert!(!jpeg.contains(&PathBuf::from("IMG_1.CR3")));
    // JPEG-preferred listings already display the JPEG; nothing to map.
    assert!(jpeg_companions.is_empty());
}

#[test]
fn a_node_can_only_start_one_load() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    assert!(model.begin_load(root).is_some());
    assert!(model.begin_load(root).is_none());
}

#[test]
fn invalidation_discards_contents_and_stale_loads() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    let (request, _) = model.begin_load(root).unwrap();
    model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: vec![PathBuf::from("/pictures/a")],
            images: vec![PathBuf::from("/pictures/one.jpg")],
            companions: HashMap::new(),
        }),
    );
    assert!(model.loaded(root).is_some());

    model.invalidate(root);
    assert!(model.loaded(root).is_none());

    // The discarded load's completion must not resurrect stale contents:
    // the request id no longer matches, so the node stays unloaded.
    assert!(!model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: Vec::new(),
            images: vec![PathBuf::from("/pictures/stale.jpg")],
            companions: HashMap::new(),
        }),
    ));
    assert!(model.loaded(root).is_none());

    // A fresh load after invalidation works and re-reads the directory.
    let (request, _) = model.begin_load(root).unwrap();
    model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: vec![PathBuf::from("/pictures/new")],
            images: Vec::new(),
            companions: HashMap::new(),
        }),
    );
    assert_eq!(model.loaded(root).unwrap().children.len(), 1);
}

#[test]
fn loaded_and_failed_nodes_are_cached() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    let (request, _) = model.begin_load(root).unwrap();
    assert!(model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: vec![PathBuf::from("/pictures/a")],
            images: vec![PathBuf::from("/pictures/one.jpg")],
            companions: HashMap::new(),
        }),
    ));
    assert!(model.begin_load(root).is_none());
    let loaded = model.loaded(root).unwrap();
    assert_eq!(loaded.children.len(), 1);
    assert_eq!(loaded.images.len(), 1);
}

#[test]
fn newly_loaded_metadata_proposes_order_without_applying_it() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    let (request, _) = model.begin_load(root).unwrap();
    model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: Vec::new(),
            images: vec![
                PathBuf::from("/pictures/later.jpg"),
                PathBuf::from("/pictures/earlier.jpg"),
            ],
            companions: HashMap::new(),
        }),
    );
    let (request, _) = model.begin_metadata_load(root).unwrap();
    assert!(model.finish_metadata_load(
        root,
        request,
        vec![
            ImageOrderingMetadata {
                path: PathBuf::from("/pictures/later.jpg"),
                capture_time: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(20)),
                fallback_time: None,
                coordinate: GeoCoordinate::new(47.5, 19.05),
            },
            ImageOrderingMetadata {
                path: PathBuf::from("/pictures/earlier.jpg"),
                capture_time: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10)),
                fallback_time: None,
                coordinate: None,
            },
        ],
    ));
    assert_eq!(
        model.coordinate(root, Path::new("/pictures/later.jpg")),
        GeoCoordinate::new(47.5, 19.05)
    );
    assert_eq!(
        model.loaded(root).unwrap().images,
        vec![
            PathBuf::from("/pictures/later.jpg"),
            PathBuf::from("/pictures/earlier.jpg")
        ]
    );
    assert!(model.has_pending_capture_order(root));
    assert!(model.apply_pending_capture_order(root));
    assert_eq!(
        model.loaded(root).unwrap().images,
        vec![
            PathBuf::from("/pictures/earlier.jpg"),
            PathBuf::from("/pictures/later.jpg")
        ]
    );
}

#[test]
fn cached_metadata_is_applied_to_the_initial_order() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    let (request, _) = model.begin_load(root).unwrap();
    model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: Vec::new(),
            images: vec![
                PathBuf::from("/pictures/later.jpg"),
                PathBuf::from("/pictures/earlier.jpg"),
            ],
            companions: HashMap::new(),
        }),
    );
    assert!(model.apply_cached_metadata(
        root,
        vec![
            ImageOrderingMetadata {
                path: PathBuf::from("/pictures/later.jpg"),
                capture_time: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(20)),
                fallback_time: None,
                coordinate: None,
            },
            ImageOrderingMetadata {
                path: PathBuf::from("/pictures/earlier.jpg"),
                capture_time: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10)),
                fallback_time: None,
                coordinate: None,
            },
        ],
        Vec::new(),
    ));
    assert_eq!(
        model.loaded(root).unwrap().images,
        vec![
            PathBuf::from("/pictures/earlier.jpg"),
            PathBuf::from("/pictures/later.jpg")
        ]
    );
    assert!(!model.has_pending_capture_order(root));
}

#[test]
fn metadata_that_keeps_the_current_order_does_not_offer_apply() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    let later = PathBuf::from("/pictures/later.jpg");
    let earlier = PathBuf::from("/pictures/earlier.jpg");
    let (request, _) = model.begin_load(root).unwrap();
    model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: Vec::new(),
            images: vec![earlier.clone(), later.clone()],
            companions: HashMap::new(),
        }),
    );
    let (request, _) = model.begin_metadata_load(root).unwrap();
    assert!(model.finish_metadata_load(
        root,
        request,
        vec![
            ImageOrderingMetadata {
                path: earlier,
                capture_time: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10)),
                fallback_time: None,
                coordinate: None,
            },
            ImageOrderingMetadata {
                path: later,
                capture_time: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(20)),
                fallback_time: None,
                coordinate: None,
            },
        ],
    ));
    assert!(!model.has_pending_capture_order(root));
}

#[test]
fn initial_directory_order_uses_modification_time() {
    let root = tempfile::tempdir().unwrap();
    let later = root.path().join("later.jpg");
    let earlier = root.path().join("earlier.jpg");
    fs::write(&later, b"not decoded during enumeration").unwrap();
    fs::write(&earlier, b"not decoded during enumeration").unwrap();
    // Windows needs a write handle to set file times; File::open is read-only.
    fs::OpenOptions::new()
        .write(true)
        .open(&later)
        .unwrap()
        .set_times(
            fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(20)),
        )
        .unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&earlier)
        .unwrap()
        .set_times(
            fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(10)),
        )
        .unwrap();

    let scan = scan_directory(root.path(), RawJpegPreference::Raw).unwrap();
    assert_eq!(scan.images, vec![earlier, later]);
}

#[test]
fn stale_results_are_ignored() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    let (request, _) = model.begin_load(root).unwrap();
    assert!(!model.finish_load(
        root,
        request + 1,
        Ok(DirectoryScan {
            directories: Vec::new(),
            images: Vec::new(),
            companions: HashMap::new(),
        }),
    ));
    assert!(matches!(
        model.node(root).contents,
        DirectoryContents::Loading(active) if active == request
    ));
}

#[test]
fn library_inventory_applies_hidden_supported_and_pair_rules() {
    let root = tempfile::tempdir().unwrap();
    let visible = root.path().join("visible");
    let hidden = root.path().join("hidden");
    fs::create_dir_all(&visible).unwrap();
    fs::create_dir_all(&hidden).unwrap();
    fs::write(visible.join("pair.cr3"), b"raw").unwrap();
    fs::write(visible.join("pair.jpg"), b"jpeg").unwrap();
    fs::write(visible.join("notes.txt"), b"no").unwrap();
    fs::write(hidden.join("secret.jpg"), b"hidden").unwrap();

    let inventory = scan_library_inventory(
        root.path(),
        &HashSet::from([hidden]),
        RawJpegPreference::Jpeg,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(inventory, vec![visible.join("pair.jpg")]);
}

#[test]
fn library_inventory_progress_reports_traversal_frontier_and_current_directory() {
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("portrait.jpg"), b"image").unwrap();
    let mut updates = Vec::new();
    let images = scan_library_inventory_with_progress(
        root.path(),
        &HashSet::new(),
        RawJpegPreference::Raw,
        &AtomicBool::new(false),
        |scanned, pending, images, current| {
            updates.push((scanned, pending, images, current.to_path_buf()));
        },
    )
    .unwrap();
    assert_eq!(images, vec![nested.clone().join("portrait.jpg")]);
    assert_eq!(updates.last(), Some(&(2, 0, 1, nested)));
}

#[test]
fn cancelled_library_inventory_is_an_error_not_a_destructive_partial_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let cancelled = AtomicBool::new(true);
    let error = scan_library_inventory(
        root.path(),
        &HashSet::new(),
        RawJpegPreference::Raw,
        &cancelled,
    )
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
}

#[test]
fn capture_time_prefers_exif_time_and_falls_back_to_file_time() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("photo.jpg"), b"jpeg").unwrap();
    let mut model = DirectoryModel::new(root.path().to_path_buf());
    let id = model.ensure_node(root.path().to_path_buf());
    let (request, _) = model.begin_load(id).unwrap();
    let scan = scan_directory(root.path(), RawJpegPreference::Raw).unwrap();
    assert!(model.finish_load(id, request, Ok(scan)));

    let path = root.path().join("photo.jpg");
    let capture = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let fallback = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let entry = |capture_time: Option<SystemTime>| ImageOrderingMetadata {
        path: path.clone(),
        capture_time,
        fallback_time: Some(fallback),
        coordinate: None,
    };
    model.apply_cached_metadata(id, vec![entry(Some(capture))], vec![]);
    assert_eq!(model.capture_time(id, &path), Some(capture));

    model.apply_cached_metadata(id, vec![entry(None)], vec![]);
    assert_eq!(model.capture_time(id, &path), Some(fallback));
    assert_eq!(
        model.capture_time(id, &root.path().join("absent.jpg")),
        None
    );
}

/// Load `node` from a canned listing, the way a finished scan would.
fn load(model: &mut DirectoryModel, node: NodeId, directories: Vec<PathBuf>, images: Vec<PathBuf>) {
    let (request, _) = model.begin_load(node).unwrap();
    assert!(model.finish_load(
        node,
        request,
        Ok(DirectoryScan {
            directories,
            images,
            companions: HashMap::new(),
        })
    ));
}

/// `/pictures` holds `trips` (photo `a.jpg`, subfolder `italy` with
/// `c.jpg`), `archive` (empty) and `trips-2024` (photo `d.jpg`), all loaded.
fn loaded_library() -> (DirectoryModel, NodeId, NodeId, NodeId) {
    let pictures = PathBuf::from("/pictures");
    let mut model = DirectoryModel::new(pictures.clone());
    let root = model.root();
    load(
        &mut model,
        root,
        vec![
            pictures.join("archive"),
            pictures.join("trips"),
            pictures.join("trips-2024"),
        ],
        Vec::new(),
    );
    let trips = model.node_id(&pictures.join("trips")).unwrap();
    load(
        &mut model,
        trips,
        vec![pictures.join("trips/italy")],
        vec![pictures.join("trips/a.jpg")],
    );
    let italy = model.node_id(&pictures.join("trips/italy")).unwrap();
    load(
        &mut model,
        italy,
        Vec::new(),
        vec![pictures.join("trips/italy/c.jpg")],
    );
    let prefix_sibling = model.node_id(&pictures.join("trips-2024")).unwrap();
    load(
        &mut model,
        prefix_sibling,
        Vec::new(),
        vec![pictures.join("trips-2024/d.jpg")],
    );
    let capture = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert!(model.apply_cached_metadata(
        trips,
        vec![crate::metadata::ImageOrderingMetadata {
            path: pictures.join("trips/a.jpg"),
            capture_time: Some(capture),
            fallback_time: None,
            coordinate: None,
        }],
        Vec::new()
    ));
    // Metadata kept per path: one entry inside the album, one beside it.
    let per_path = [
        pictures.join("trips/a.jpg"),
        pictures.join("trips-2024/d.jpg"),
    ];
    for path in per_path {
        model.record_render_metadata(
            path,
            crate::rendering::RenderMetadata {
                source_pipeline: crate::rendering::SourcePipeline::Standard,
                photographic: None,
                source_dimensions: (4, 8),
                output_dimensions: (4, 8),
                variant: crate::rendering::RenderVariant::Preview {
                    max_width: 1920,
                    max_height: 1080,
                },
                orientation_applied: None,
                face_transform: None,
                develop: None,
            },
        );
    }
    (model, trips, italy, prefix_sibling)
}

#[test]
fn relocating_a_subtree_keeps_node_ids_and_rewrites_listings() {
    let (mut model, trips, italy, prefix_sibling) = loaded_library();
    let pictures = PathBuf::from("/pictures");
    let root = model.root();
    let archive = model.node_id(&pictures.join("archive")).unwrap();

    // The nodes that moved come back, the album before what lies below it.
    assert_eq!(
        model.relocate_subtree(&pictures.join("trips"), &pictures.join("archive/trips")),
        vec![trips, italy]
    );

    // The same nodes, found under their new paths.
    assert_eq!(model.node_id(&pictures.join("archive/trips")), Some(trips));
    assert_eq!(
        model.node_id(&pictures.join("archive/trips/italy")),
        Some(italy)
    );
    assert_eq!(model.node_id(&pictures.join("trips")), None);
    assert_eq!(
        model.node(trips).path.as_ref(),
        pictures.join("archive/trips").as_path()
    );
    assert_eq!(model.node(trips).name.as_ref(), "trips");
    // Listings moved with their folder, so nothing has to be rescanned.
    let loaded = model.loaded(trips).unwrap();
    assert_eq!(loaded.images, vec![pictures.join("archive/trips/a.jpg")]);
    assert!(loaded.metadata_pending.is_empty());
    assert_eq!(loaded.children, vec![italy]);
    let italy = model.loaded(italy).unwrap();
    assert_eq!(
        italy.images,
        vec![pictures.join("archive/trips/italy/c.jpg")]
    );
    // What still awaits its metadata is looked up under the new path too.
    assert_eq!(italy.metadata_pending, italy.images);
    // Metadata kept per path follows.
    assert_eq!(
        model.capture_time(trips, &pictures.join("archive/trips/a.jpg")),
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );
    assert!(
        model
            .image_metadata(&pictures.join("archive/trips/a.jpg"))
            .is_some()
    );
    assert!(
        model
            .image_metadata(&pictures.join("trips/a.jpg"))
            .is_none()
    );

    // The parent's listing still points at the same node ids.
    let children = model.loaded(root).unwrap().children.clone();
    assert_eq!(children, vec![archive, trips, prefix_sibling]);
    // And what was never inside the folder is untouched — including the
    // folder whose name starts with the same letters.
    assert_eq!(
        model.node(prefix_sibling).path.as_ref(),
        pictures.join("trips-2024").as_path()
    );
    assert_eq!(
        model.loaded(prefix_sibling).unwrap().images,
        vec![pictures.join("trips-2024/d.jpg")]
    );
    assert!(
        model
            .image_metadata(&pictures.join("trips-2024/d.jpg"))
            .is_some()
    );
}

#[test]
fn relocating_a_subtree_inside_a_moved_one_moves_on() {
    let (mut model, trips, italy, _) = loaded_library();
    let pictures = PathBuf::from("/pictures");
    model.relocate_subtree(&pictures.join("trips"), &pictures.join("archive/trips"));
    assert_eq!(model.node_id(&pictures.join("archive/trips")), Some(trips));

    // The album is moved on from where it is now.
    assert_eq!(
        model.relocate_subtree(
            &pictures.join("archive/trips"),
            &pictures.join("elsewhere/trips")
        ),
        vec![trips, italy]
    );

    assert_eq!(
        model.node_id(&pictures.join("elsewhere/trips")),
        Some(trips)
    );
    assert_eq!(
        model.node_id(&pictures.join("elsewhere/trips/italy")),
        Some(italy)
    );
    assert_eq!(model.node_id(&pictures.join("archive/trips")), None);
    assert_eq!(
        model.loaded(italy).unwrap().images,
        vec![pictures.join("elsewhere/trips/italy/c.jpg")]
    );
    // Nothing below the old location, at either level, still resolves.
    assert_eq!(
        model.relocate_subtree(&pictures.join("archive/trips"), pictures.as_path()),
        Vec::new()
    );
}

#[test]
fn relocating_what_the_model_does_not_know_is_a_no_op() {
    let (mut model, trips, italy, prefix_sibling) = loaded_library();
    let pictures = PathBuf::from("/pictures");

    assert_eq!(
        model.relocate_subtree(&pictures.join("elsewhere"), pictures.as_path()),
        Vec::new()
    );

    let _ = (trips, italy, prefix_sibling);
    assert_eq!(
        model.node(trips).path.as_ref(),
        pictures.join("trips").as_path()
    );
}

#[test]
fn apply_moved_in_loaded_parents_moves_and_resorts_loaded_children() {
    let (mut model, trips, italy, prefix_sibling) = loaded_library();
    let pictures = PathBuf::from("/pictures");
    let root = model.root();
    let archive = model.node_id(&pictures.join("archive")).unwrap();
    // Load archive so both source and destination parents are loaded.
    let (req, _) = model.begin_load(archive).unwrap();
    assert!(model.finish_load(
        archive,
        req,
        Ok(DirectoryScan {
            directories: vec![pictures.join("archive/zeta")],
            images: Vec::new(),
            companions: HashMap::new(),
        }),
    ));
    let zeta = model.node_id(&pictures.join("archive/zeta")).unwrap();

    // Move trips into archive: removed from root, inserted sorted before zeta.
    model.relocate_subtree(&pictures.join("trips"), &pictures.join("archive/trips"));
    model.apply_moved_in_loaded_parents(&pictures.join("trips"), &pictures.join("archive/trips"));

    assert_eq!(
        model.loaded(root).unwrap().children,
        vec![archive, prefix_sibling]
    );
    assert_eq!(model.loaded(archive).unwrap().children, vec![trips, zeta]);
    // Child listing of trips stays intact.
    assert_eq!(model.loaded(trips).unwrap().children, vec![italy]);

    // Rename archive/trips -> archive/zz-trips: stays in archive, re-sorted after zeta.
    model.relocate_subtree(
        &pictures.join("archive/trips"),
        &pictures.join("archive/zz-trips"),
    );
    model.apply_moved_in_loaded_parents(
        &pictures.join("archive/trips"),
        &pictures.join("archive/zz-trips"),
    );
    assert_eq!(model.loaded(archive).unwrap().children, vec![zeta, trips]);
}

#[test]
fn relocating_cancels_in_flight_metadata_load_and_deduplicates_zombie_destination() {
    let (mut model, trips, italy, _prefix_sibling) = loaded_library();
    let pictures = PathBuf::from("/pictures");
    let archive = model.node_id(&pictures.join("archive")).unwrap();

    // Start a metadata load on `italy` (still Pending inside `trips`) and
    // verify relocate_subtree resets it to Pending so stale results are
    // rejected.
    let (meta_req, _) = model.begin_metadata_load(italy).unwrap();
    // Pre-populate archive with a zombie node at archive/trips (simulating an
    // external delete before moving trips into archive).
    let (dir_req, _) = model.begin_load(archive).unwrap();
    assert!(model.finish_load(
        archive,
        dir_req,
        Ok(DirectoryScan {
            directories: vec![pictures.join("archive/trips")],
            images: Vec::new(),
            companions: HashMap::new(),
        }),
    ));

    model.relocate_subtree(&pictures.join("trips"), &pictures.join("archive/trips"));
    model.apply_moved_in_loaded_parents(&pictures.join("trips"), &pictures.join("archive/trips"));

    assert_eq!(
        model.loaded(italy).unwrap().metadata_status,
        DirectoryMetadataStatus::Pending
    );
    assert!(!model.finish_metadata_load(italy, meta_req, Vec::new()));
    assert_eq!(model.loaded(archive).unwrap().children, vec![trips]);
}

#[test]
fn apply_created_in_loaded_parent_inserts_sorted_empty_folder() {
    let (mut model, trips, _italy, prefix_sibling) = loaded_library();
    let pictures = PathBuf::from("/pictures");
    let root = model.root();
    let archive = model.node_id(&pictures.join("archive")).unwrap();

    // Unloaded parent returns None without mutating it.
    assert_eq!(
        model.apply_created_in_loaded_parent(&pictures.join("archive/new_group")),
        None
    );

    // Loaded parent inserts the new node in sorted order and marks it loaded & empty.
    let created = model
        .apply_created_in_loaded_parent(&pictures.join("middle"))
        .expect("root is loaded");
    assert_eq!(
        model.loaded(root).unwrap().children,
        vec![archive, created, trips, prefix_sibling]
    );
    let loaded_created = model.loaded(created).expect("new folder marked loaded");
    assert!(loaded_created.children.is_empty());
    assert!(loaded_created.images.is_empty());
    assert_eq!(
        loaded_created.metadata_status,
        DirectoryMetadataStatus::Complete
    );
}

#[test]
fn concurrent_scans_of_same_directory_do_not_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("photo.jpg"), b"jpg").unwrap();
    let scanner = Arc::new(DirectoryScanner::new(ResourceBroker::new(1, 1, 1)));
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut handles = Vec::new();
    for _ in 0..3 {
        let scanner = scanner.clone();
        let barrier = barrier.clone();
        let path = dir.path().to_path_buf();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            scanner
                .scan(
                    &path,
                    RawJpegPreference::Raw,
                    DirectoryScanPriority::Interactive,
                )
                .unwrap()
        }));
    }
    for handle in handles {
        let scan = handle.join().unwrap();
        assert_eq!(scan.images.len(), 1);
    }
}

#[test]
fn promoted_scan_acquires_disk_io_as_foreground() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("photo.jpg"), b"jpg").unwrap();

    // DiskIo capacity = 2 (reserve = 1). Holding 1 permit leaves only the
    // foreground reserve slot: background acquires stall for BACKGROUND_GRACE
    // (2s), while promoted Interactive acquires succeed immediately.
    let broker = ResourceBroker::new(2, 1, 2);
    let cancelled = AtomicBool::new(false);
    let _held = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let scanner = DirectoryScanner::new(broker.clone());
    let path = dir.path().to_path_buf();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = {
        let scanner = scanner.clone();
        let path = path.clone();
        thread::spawn(move || {
            let (_, effective) = scanner
                .scan_with_priority(
                    &path,
                    RawJpegPreference::Raw,
                    DirectoryScanPriority::Background,
                )
                .unwrap();
            done_tx.send(effective).unwrap();
        })
    };

    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    loop {
        if broker.snapshot().disk_io.waiters == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "scan did not enter queue");
        thread::yield_now();
    }

    let started = Instant::now();
    scanner.promote(&path, DirectoryScanPriority::Interactive);
    let effective = done_rx
        .recv_timeout(scaled_budget(Duration::from_millis(500)))
        .expect("promoted scan must acquire DiskIo foreground reserve immediately");
    assert_eq!(effective, DirectoryScanPriority::Interactive);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "promoted scan must not wait for 2s BACKGROUND_GRACE"
    );
    worker.join().unwrap();
}

#[test]
fn prepared_scan_captures_promote_before_worker_runs() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("photo.jpg"), b"jpg").unwrap();

    // Hold 1 of 2 DiskIo slots so only the foreground reserve remains free.
    let broker = ResourceBroker::new(2, 1, 2);
    let _held = broker
        .acquire(
            ResourceKind::DiskIo,
            TaskPriority::Interactive,
            &AtomicBool::new(false),
        )
        .unwrap();
    let scanner = DirectoryScanner::new(broker);

    // Prepare synchronously (as the UI thread does before background_spawn),
    // then promote BEFORE the worker calls `prepared.run(...)`.
    let prepared =
        scanner.prepare_scan(dir.path().to_path_buf(), DirectoryScanPriority::Background);
    scanner.promote(dir.path(), DirectoryScanPriority::Interactive);

    let started = Instant::now();
    let (scan, effective) = prepared.run(RawJpegPreference::Raw).unwrap();
    assert_eq!(scan.images.len(), 1);
    assert_eq!(effective, DirectoryScanPriority::Interactive);
    assert!(
        started.elapsed() < scaled_budget(Duration::from_millis(500)),
        "promotion before worker execution must not be lost"
    );
}

#[test]
fn scan_cancellable_aborts_blocked_disk_io_wait() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("photo.jpg"), b"jpg").unwrap();

    let broker = ResourceBroker::new(2, 1, 1);
    let _held = broker
        .acquire(
            ResourceKind::DiskIo,
            TaskPriority::Interactive,
            &AtomicBool::new(false),
        )
        .unwrap();
    let scanner = DirectoryScanner::new(broker.clone());
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let path = dir.path().to_path_buf();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = scanner.scan_cancellable(
            &path,
            RawJpegPreference::Raw,
            DirectoryScanPriority::Interactive,
            &worker_cancelled,
        );
        done_tx.send(result.map_err(|e| e.kind())).unwrap();
    });

    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while broker.snapshot().disk_io.waiters == 0 {
        assert!(Instant::now() < deadline, "scan did not queue on DiskIo");
        thread::yield_now();
    }

    cancelled.store(true, Ordering::Release);
    broker.notify_pool(ResourceKind::DiskIo);
    let outcome = done_rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .expect("cancelled scan must abort while queued on DiskIo");
    assert_eq!(outcome.err(), Some(io::ErrorKind::Interrupted));
    worker.join().unwrap();
}
