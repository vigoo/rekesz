use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use test_r::test;

use crate::{
    catalog, config,
    discovery::{DirectoryModel, DirectoryScan, DirectoryScanner, NodeId, RawJpegPreference},
    map, metadata,
    metadata::MetadataLoader,
    rendering::{self, RenderIdentity, RenderMode, RenderVariant},
    scheduler::{
        self, BrokerSnapshot, JobKey, JobPriority, JobSnapshotStatus, PoolSnapshot, ResourceBroker,
        SchedulerSnapshot, TaskPriority, TrackedTaskKind, TrackedTaskSnapshot, TrackedTaskStatus,
    },
};

use super::*;

#[test]
fn controller_modules_stay_ui_framework_agnostic() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/controller");
    for entry in fs::read_dir(&root).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str());
        if matches!(name, Some("mod.rs" | "tests.rs")) {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        assert!(!source.contains("gpui"), "{} imports gpui", path.display());
        assert!(
            !source.contains("winio"),
            "{} imports winio",
            path.display()
        );
    }
}

#[test]
fn stale_inventory_completion_cannot_own_replacement_progress() {
    assert!(owns_inventory_progress(7, 7));
    assert!(!owns_inventory_progress(8, 7));
}

#[test]
fn repeated_inventory_refresh_coalesces_into_active_run() {
    let mut active = false;
    assert!(claim_inventory_run(&mut active));
    assert!(!claim_inventory_run(&mut active));
    assert!(!claim_inventory_run(&mut active));
    active = false;
    assert!(claim_inventory_run(&mut active));
}

#[test]
fn grid_columns_fits_whole_tiles_at_the_new_width() {
    assert_eq!(grid_columns_for(100.0, DEFAULT_THUMBNAIL_WIDTH), 1);
    assert_eq!(grid_columns_for(444.0, DEFAULT_THUMBNAIL_WIDTH), 2);
    assert_eq!(grid_columns_for(900.0, DEFAULT_THUMBNAIL_WIDTH), 4);
}

#[test]
fn quick_preview_variant_quantizes_to_cache_friendly_buckets() {
    assert_eq!(
        quick_preview_variant(1000.0, 700.0, 1.0),
        RenderVariant::Preview {
            max_width: 1024,
            max_height: 1024,
        }
    );
    assert_eq!(
        quick_preview_variant(1600.0, 900.0, 1.0),
        RenderVariant::Preview {
            max_width: 1536,
            max_height: 1536,
        }
    );
    assert_eq!(
        quick_preview_variant(1200.0, 800.0, 2.0),
        RenderVariant::Preview {
            max_width: 2048,
            max_height: 2048,
        }
    );
    assert_eq!(
        quick_preview_variant(2560.0, 1440.0, 2.0),
        RenderVariant::Preview {
            max_width: 2560,
            max_height: 2560,
        }
    );
    assert_eq!(
        quick_preview_variant(0.0, 0.0, 0.5),
        RenderVariant::Preview {
            max_width: 1024,
            max_height: 1024,
        }
    );
}

#[test]
fn face_crop_scheduler_policy_capture_changes_live_before_cache_purge() {
    let policy = Arc::new(AtomicBool::new(true));
    let captured = policy.clone();
    let durable_for =
        move |variant, background| durable_render_cache_write(&captured, variant, background);
    let crop = RenderVariant::face_crop(1, [0.1, 0.1, 0.9, 0.9], 64);
    assert!(durable_for(crop, false));

    policy.store(false, Ordering::Release);
    assert!(!durable_for(crop, false));
    assert!(!durable_for(crop, true));
    assert!(durable_for(RenderVariant::Thumbnail { width: 64 }, true));
}

#[test]
fn face_worker_admission_preserves_os_and_foreground_memory() {
    let gib = 1024_u64 * 1024 * 1024;
    assert_eq!(admitted_face_workers(gib, 768 * 1024 * 1024, 4), 0);
    assert_eq!(admitted_face_workers(4 * gib, 768 * 1024 * 1024, 8), 3);
    assert_eq!(admitted_face_workers(16 * gib, 768 * 1024 * 1024, 2), 2);
}

#[test]
fn maintenance_diagnostics_bursts_coalesce_to_one_trailing_refresh() {
    let mut throttle = RefreshThrottle::default();
    assert!(throttle.request());
    for _ in 0..100 {
        assert!(!throttle.request());
    }
    assert!(throttle.complete());
    assert!(!throttle.request());
    assert!(throttle.complete());
    assert!(!throttle.complete());
}

fn deterministic_maintenance_coordinator() -> MaintenanceCoordinator {
    MaintenanceCoordinator {
        refill_active: Duration::from_millis(2),
        refill_error: Duration::from_millis(30),
        inventory_watch: Duration::from_millis(60),
        inventory_error: Duration::from_millis(120),
        throughput_window: Duration::from_millis(61),
    }
}

#[test]
fn drained_refill_dispatches_at_the_durable_retry_deadline() {
    let coordinator = deterministic_maintenance_coordinator();
    let deadline = Duration::from_millis(47);
    assert_eq!(
        coordinator.refill_after(false, false, Some(deadline), false),
        Some(deadline)
    );
    assert_eq!(coordinator.refill_after(false, false, None, false), None);
    assert_eq!(
        coordinator.refill_after(false, true, None, false),
        Some(Duration::from_millis(2))
    );
    assert_eq!(
        coordinator.refill_after(false, false, None, true),
        Some(Duration::from_millis(30))
    );
    assert_eq!(
        coordinator.refill_after(true, true, Some(deadline), true),
        None
    );
}

#[test]
fn drained_inventory_detects_add_delete_and_recovers_after_error() {
    let coordinator = deterministic_maintenance_coordinator();
    let mut fake_now = Duration::ZERO;
    for _ in ["drained", "added", "deleted"] {
        fake_now += coordinator
            .inventory_after(false, false, None, true)
            .unwrap();
    }
    assert_eq!(fake_now, Duration::from_millis(180));
    fake_now += coordinator
        .inventory_after(false, true, None, false)
        .unwrap();
    fake_now += coordinator
        .inventory_after(false, false, None, false)
        .unwrap();
    assert_eq!(fake_now, Duration::from_millis(360));
    assert_eq!(coordinator.inventory_after(true, false, None, false), None);
    assert_eq!(coordinator.inventory_after(true, true, None, false), None);
}

#[test]
fn repeated_throughput_callbacks_rearm_until_the_counter_reaches_zero() {
    let coordinator = deterministic_maintenance_coordinator();
    let mut fake_now = Duration::ZERO;
    for completed in [3, 2] {
        fake_now += coordinator.throughput_after(completed).unwrap();
    }
    assert_eq!(fake_now, Duration::from_millis(122));
    assert_eq!(coordinator.throughput_after(0), None);
}

#[test]
fn representative_candidates_are_complete_ranked_and_exclude_unusable_faces() {
    use catalog::people::{
        FaceAssignment, FaceAssignmentKind, FaceOrigin, FaceRecord, PeopleCatalog, PersonRecord,
    };
    let face = |id, bounds, ignored| FaceRecord {
        id,
        path: PathBuf::from(format!("{id}.jpg")),
        bounds,
        origin: FaceOrigin::LightroomDetected,
        ignored,
        cluster: None,
    };
    let assignment = |face_id: i64, provenance: &str| FaceAssignment {
        face_id,
        person_id: 10,
        kind: FaceAssignmentKind::Confirmed,
        provenance: provenance.to_owned(),
        confidence: None,
    };
    let people = PeopleCatalog {
        people: vec![PersonRecord {
            id: 10,
            name: "Person".to_owned(),
            confirmed_faces: 6,
            suggested_faces: 0,
            representative_face_id: Some(2),
        }],
        faces: vec![
            face(1, [0.0, 0.0, 0.4, 0.4], false),
            face(2, [0.0, 0.0, 0.3, 0.3], false),
            face(3, [0.0, 0.0, 0.2, 0.2], false),
            face(4, [0.0, 0.0, 0.1, 0.1], false),
            face(5, [0.0, 0.0, 0.01, 0.01], false),
            face(6, [0.0, 0.0, 0.5, 0.5], true),
        ],
        assignments: vec![
            assignment(1, "lightroom"),
            assignment(2, "lightroom"),
            assignment(3, "rekesz"),
            assignment(4, "rekesz"),
            assignment(5, "rekesz"),
            assignment(6, "rekesz"),
        ],
    };
    let visible = (1..=6).collect();
    let candidates = people_representative_faces(&people, 10, &visible)
        .into_iter()
        .map(|face| face.id)
        .collect::<Vec<_>>();
    assert_eq!(candidates, vec![2, 3, 4, 1]);
}

#[test]
fn people_face_selection_uses_composite_identity_and_standard_click_semantics() {
    let keys = [
        PeopleFaceKey {
            face_id: 1,
            person_id: 10,
        },
        PeopleFaceKey {
            face_id: 1,
            person_id: 20,
        },
        PeopleFaceKey {
            face_id: 2,
            person_id: 10,
        },
        PeopleFaceKey {
            face_id: 3,
            person_id: 10,
        },
    ];
    let mut selection = PeopleFaceSelection::default();
    selection.click(keys[0], &keys, false, false);
    selection.click(keys[2], &keys, true, false);
    assert_eq!(selection.selected, keys[..=2].iter().copied().collect());
    selection.click(keys[1], &keys, false, true);
    assert!(!selection.selected.contains(&keys[1]));
    selection.click(keys[3], &keys, false, false);
    assert_eq!(selection.selected, HashSet::from([keys[3]]));
}

#[test]
fn people_face_selection_keyboard_moves_extends_selects_all_and_clears() {
    let keys = (0..7)
        .map(|index| PeopleFaceKey {
            face_id: index,
            person_id: 10,
        })
        .collect::<Vec<_>>();
    let mut selection = PeopleFaceSelection::default();
    selection.move_focus(&keys, 1, false);
    assert_eq!(selection.selected, HashSet::from([keys[1]]));
    selection.move_focus(&keys, 3, true);
    assert_eq!(selection.selected, keys[1..=4].iter().copied().collect());
    selection.select_all(&keys);
    assert_eq!(selection.selected.len(), keys.len());
    selection.clear();
    assert_eq!(selection, PeopleFaceSelection::default());
}

#[test]
fn people_bulk_accept_rejects_multiple_identities_for_one_face() {
    assert!(
        validate_people_decision_batch(&[
            (7, 10, PeopleDecision::Confirm),
            (7, 11, PeopleDecision::Confirm),
        ])
        .is_err()
    );
    assert!(
        validate_people_decision_batch(&[
            (7, 10, PeopleDecision::Reject),
            (7, 11, PeopleDecision::Reject),
        ])
        .is_ok()
    );
}

#[test]
fn people_review_save_and_undo_are_serialized() {
    assert!(can_start_people_review_save(false));
    assert!(!can_start_people_review_save(true));
    assert!(can_start_people_undo(false, 0));
    assert!(!can_start_people_undo(true, 0));
    assert!(!can_start_people_undo(false, 1));
}

#[test]
fn people_decision_coordinator_chunks_large_payloads_and_preserves_order() {
    let decisions = (0..1_203).collect::<Vec<_>>();
    let chunks = coordinate_people_decision_chunks(&decisions);
    assert_eq!(
        chunks.iter().map(Vec::len).collect::<Vec<_>>(),
        [500, 500, 203]
    );
    assert_eq!(chunks.into_iter().flatten().collect::<Vec<_>>(), decisions);
}

#[test]
fn optimistic_people_transition_keeps_identity_and_face_wide_rules() {
    let accept = (7, 10, PeopleDecision::Confirm);
    assert!(people_decision_affects_row(&accept, 7, 10));
    assert!(!people_decision_affects_row(&accept, 7, 11));
    let ignore = (7, 10, PeopleDecision::NotFace);
    assert!(people_decision_affects_row(&ignore, 7, 10));
    assert!(people_decision_affects_row(&ignore, 7, 11));
    assert!(!people_decision_affects_row(&ignore, 8, 10));
}

#[test]
fn people_operation_preparation_deduplicates_face_identities() {
    let selection = PeopleFaceSelection {
        selected: HashSet::from([
            PeopleFaceKey {
                face_id: 7,
                person_id: 10,
            },
            PeopleFaceKey {
                face_id: 7,
                person_id: 11,
            },
            PeopleFaceKey {
                face_id: 8,
                person_id: 10,
            },
        ]),
        anchor: None,
        focus: None,
    };
    assert_eq!(prepare_selected_face_ids(&selection).unwrap(), vec![7, 8]);
    assert!(prepare_selected_face_ids(&PeopleFaceSelection::default()).is_err());
}

#[test]
fn people_operation_dialog_validation_rejects_unsafe_inputs() {
    assert!(
        validate_people_operation_dialog(&PeopleOperationDialog::Name {
            operation: PeopleNameOperation::Rename { person_id: 1 },
            input: "  ".to_owned(),
        })
        .is_err()
    );
    assert!(
        validate_people_operation_dialog(&PeopleOperationDialog::Name {
            operation: PeopleNameOperation::Create { face_ids: vec![4] },
            input: "Ada".to_owned(),
        })
        .is_ok()
    );
    assert!(
        validate_people_operation_dialog(&PeopleOperationDialog::Target {
            operation: PeopleTargetOperation::Merge {
                source_person_id: 3,
            },
            target_person_id: Some(3),
        })
        .is_err()
    );
    assert!(
        validate_people_operation_dialog(&PeopleOperationDialog::Target {
            operation: PeopleTargetOperation::Move {
                source_person_id: 3,
                face_ids: vec![9],
            },
            target_person_id: Some(4),
        })
        .is_ok()
    );
}

#[test]
fn people_name_sanitizer_strips_controls_and_enforces_limit() {
    assert_eq!(sanitize_people_name("Åda\nLovelace\t!"), "ÅdaLovelace!");
    let long = format!("{}yz", "x".repeat(199));
    let sanitized = sanitize_people_name(&long);
    assert_eq!(sanitized.chars().count(), 200);
    assert!(sanitized.ends_with('y'));
}

#[test]
fn people_merge_preview_text_reports_exact_consequences() {
    let preview = catalog::people::MergePeoplePreview {
        source_person_id: 1,
        target_person_id: 2,
        source_confirmed_faces: 7,
        target_confirmed_faces: 5,
        confirmation_deduplications: 2,
        assignment_deduplications: 3,
        source_representative_face_id: Some(11),
        target_representative_face_id: Some(12),
        resulting_representative_face_id: Some(12),
        source_representative_will_be_discarded: true,
        external_links_moved: 1,
    };
    let text = people_merge_preview_text(&preview);
    assert!(text.contains("Result: 10 confirmed faces"));
    assert!(text.contains("2 duplicate confirmations"));
    assert!(text.contains("3 duplicate assignments"));
    assert!(text.contains("1 external catalog link"));
    assert!(text.contains("source example is discarded"));
}

#[test]
fn context_overlay_uses_clean_aperture_and_orientation_transform() {
    let transform = rendering::FaceTransform::IDENTITY
        .then(rendering::FaceTransform::crop(0.25, 0.0, 0.25, 0.0))
        .then(rendering::FaceTransform::orientation(6));
    let metadata = rendering::RenderMetadata {
        source_pipeline: rendering::SourcePipeline::Heif,
        photographic: None,
        source_dimensions: (4, 8),
        output_dimensions: (4, 8),
        variant: RenderVariant::face_context(320),
        orientation_applied: Some(6),
        face_transform: Some(transform),
        develop: None,
    };
    let actual = face_overlay_bounds(&metadata, [0.25, 0.0, 0.5, 1.0]);
    for (actual, expected) in actual.into_iter().zip([0.0, 0.0, 1.0, 0.5]) {
        assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
    }
}

#[test]
fn export_dialog_remembers_the_last_chosen_directory() {
    let source = Path::new("/pictures/trip/image.nef");
    assert_eq!(
        export_dialog_directory(None, source),
        Path::new("/pictures/trip")
    );
    assert_eq!(
        export_dialog_directory(Some(Path::new("/exports/comparison")), source),
        Path::new("/exports/comparison")
    );
}

#[test]
fn full_screen_wheel_navigation_stops_at_directory_edges() {
    assert_eq!(adjacent_image_index(1, 3, -1), Some(0));
    assert_eq!(adjacent_image_index(1, 3, 1), Some(2));
    assert_eq!(adjacent_image_index(0, 3, -1), None);
    assert_eq!(adjacent_image_index(2, 3, 1), None);
    assert_eq!(adjacent_image_index(0, 0, 1), None);
}

#[test]
fn map_marker_card_requires_photos_and_wraps_cluster_navigation() {
    let coordinate = metadata::GeoCoordinate::new(47.5, 19.05).unwrap();
    assert!(MapCard::new(coordinate, Vec::new(), 0, None, None).is_none());
    let items = (0..6)
        .map(|index| MapCardItem {
            path: PathBuf::from(format!("{index}.jpg")),
        })
        .collect::<Vec<_>>();
    let mut card = MapCard::new(coordinate, items, 7, None, Some(8)).unwrap();
    assert_eq!(card.page_count(), 2);
    assert_eq!(card.page_items().len(), 6);
    assert_eq!(card.page, 0);
    card.navigate(-1);
    assert_eq!(card.page, 1);
    card.navigate(1);
    assert_eq!(card.page, 0);
}

#[test]
fn map_surface_geometry_and_zoom_alignment() {
    let rendered = map::Camera {
        center: metadata::GeoCoordinate::new(47.4979, 19.0402).unwrap(),
        zoom: 7.0,
    };
    assert_eq!(
        map_surface_geometry(rendered, rendered, (1200, 800), (1200, 800)),
        MapSurfaceGeometry {
            left: 0.0,
            top: 0.0,
            width: 1200.0,
            height: 800.0,
        }
    );
    let viewport = (1200, 800);
    let anchor = (930.0, 210.0);
    let (center_x, center_y) = map::mercator_project(rendered.center);
    let world = 256.0 * 2_f64.powf(rendered.zoom);
    let anchored_coordinate = map::mercator_unproject(
        center_x + (anchor.0 - f64::from(viewport.0) / 2.0) / world,
        center_y + (anchor.1 - f64::from(viewport.1) / 2.0) / world,
    )
    .unwrap();
    let zoomed = zoom_map_camera(rendered, 1.0, anchor, viewport);
    let position = map_screen_position(anchored_coordinate, zoomed, viewport).unwrap();
    assert!((position.0 * viewport.0 as f32 - anchor.0 as f32).abs() < 0.01);
    assert!((position.1 * viewport.1 as f32 - anchor.1 as f32).abs() < 0.01);
}

#[test]
fn map_detail_status_and_cache_capacity_fraction() {
    assert_eq!(
        map_detail_status(8.0, config::OnlineMapPermission::Enabled, true, None),
        "Bundled map · loading online detail"
    );
    assert_eq!(
        map_detail_status(
            8.0,
            config::OnlineMapPermission::Enabled,
            false,
            Some((3, None))
        ),
        "Detailed map · 3 vector tiles"
    );
    assert_eq!(cache_capacity_fraction(0, 100), 0.0);
    assert_eq!(cache_capacity_fraction(25, 100), 0.25);
    assert_eq!(cache_capacity_fraction(150, 100), 1.0);
    assert_eq!(cache_capacity_fraction(1, 0), 0.0);
}

#[test]
fn scheduler_and_work_progress_labels() {
    let path = PathBuf::from("/pictures/trip/image.nef");
    let snapshot = SchedulerSnapshot {
        jobs: vec![scheduler::JobSnapshot {
            key: JobKey {
                path,
                variant: RenderVariant::Preview {
                    max_width: 1_920,
                    max_height: 1_080,
                },
                render_identity: RenderIdentity {
                    mode: RenderMode::Developed,
                    ..RenderIdentity::default()
                },
                recipe: None,
            },
            priority: JobPriority::INTERACTIVE,
            status: JobSnapshotStatus::Running,
            scope_count: 1,
            sequence: 0,
            cancelled: false,
        }],
        queued: 0,
        running: 1,
    };
    assert_eq!(
        scheduler_progress_label(&snapshot).as_deref(),
        Some("Rendering developed preview: image.nef…")
    );
    let mut work = WorkProgress::default();
    let a = work.start("Scanning trip…");
    let b = work.start("Reading metadata…");
    assert_eq!(work.current_activity(), Some("Reading metadata…"));
    work.finish(b);
    assert_eq!(work.current_activity(), Some("Scanning trip…"));
    work.finish(a);
    assert_eq!(work.current_activity(), None);

    let tracked = vec![TrackedTaskSnapshot {
        id: 1,
        kind: TrackedTaskKind::DirectoryScan,
        label: "Scanning trip".into(),
        priority: TaskPriority::Interactive,
        status: TrackedTaskStatus::Running,
        cancellable: false,
        cancelled: false,
    }];
    assert_eq!(
        tracked_task_progress_label(&tracked).as_deref(),
        Some("Scanning trip")
    );
    let diag = format_slow_interactive_render(
        Path::new("/a/photo.cr3"),
        RenderVariant::Full,
        Duration::from_millis(250),
        BrokerSnapshot {
            cpu: PoolSnapshot {
                active: 1,
                capacity: 4,
                waiters: 0,
                foreground_active: 1,
                foreground_waiters: 0,
            },
            raw_decode: PoolSnapshot {
                active: 1,
                capacity: 1,
                waiters: 2,
                foreground_active: 1,
                foreground_waiters: 0,
            },
            disk_io: PoolSnapshot {
                active: 0,
                capacity: 2,
                waiters: 0,
                foreground_active: 0,
                foreground_waiters: 0,
            },
        },
        rendering::pipeline::CacheWriterSnapshot {
            queued: 3,
            capacity: 64,
            written: 0,
            dropped: 0,
            failed: 0,
        },
        &tracked,
    );
    assert!(diag.contains("photo.cr3"));
    assert!(diag.contains("raw 1/1(2q)"));
}

#[test]
fn visible_rows_collapsing_and_hidden_subtrees() {
    let mut model = DirectoryModel::new(PathBuf::from("/pictures"));
    let root = model.root();
    let (request, _) = model.begin_load(root).unwrap();
    model.finish_load(
        root,
        request,
        Ok(DirectoryScan {
            directories: vec![PathBuf::from("/pictures/a"), PathBuf::from("/pictures/z")],
            images: Vec::new(),
            companions: HashMap::new(),
        }),
    );
    let hidden = HashSet::from([PathBuf::from("/pictures/a")]);
    let rows = visible_rows(&model, &HashSet::from([root]), &hidden, true);
    assert_eq!(rows.len(), 4);
    assert_eq!(
        model.node(rows[1].node).path.as_ref(),
        Path::new("/pictures/z")
    );
    assert_eq!(rows[2].node, HIDDEN_NODE);
    assert_eq!(
        model.node(rows[3].node).path.as_ref(),
        Path::new("/pictures/a")
    );
}

#[test]
fn recursive_grid_collects_globally_sorted_images_and_excludes_hidden_subtrees() {
    let root = tempfile::tempdir().unwrap();
    let visible = root.path().join("visible");
    let hidden = root.path().join("hidden");
    fs::create_dir_all(&visible).unwrap();
    fs::create_dir_all(&hidden).unwrap();
    fs::write(visible.join("z.jpg"), b"not a real jpeg").unwrap();
    fs::write(visible.join("a.jpg"), b"not a real jpeg").unwrap();
    fs::write(hidden.join("hidden.jpg"), b"not a real jpeg").unwrap();
    for name in ["a.jpg", "z.jpg"] {
        fs::OpenOptions::new()
            .write(true)
            .open(visible.join(name))
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(60)),
            )
            .unwrap();
    }
    let cache = tempfile::tempdir().unwrap();
    let broker = ResourceBroker::new(2, 1, 2);
    let scanner = DirectoryScanner::new(broker.clone());
    let metadata_loader = MetadataLoader::new(cache.path().to_path_buf(), 2, broker);
    let images = collect_recursive_images(
        &scanner,
        &metadata_loader,
        root.path().to_path_buf(),
        RawJpegPreference::Raw,
        &HashSet::from([hidden]),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(images.paths, [visible.join("a.jpg"), visible.join("z.jpg")]);
}

#[test]
fn recursive_metadata_enrichment_surfaces_and_applies_pending_capture_order() {
    let t1 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let t2 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(2_000);
    let t3 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(3_000);

    let p_a = PathBuf::from("/album/sub1/a.jpg");
    let p_b = PathBuf::from("/album/sub2/b.jpg");
    let mut rec = RecursiveImages {
        paths: vec![p_a.clone(), p_b.clone()],
        coordinates: HashMap::new(),
        capture_times: HashMap::from([(p_a.clone(), t2), (p_b.clone(), t3)]),
        companions: HashMap::new(),
        metadata_complete: false,
        pending_capture_order: None,
    };

    // Enriched EXIF reveals b.jpg was actually shot earlier than a.jpg.
    let enriched = vec![metadata::ImageOrderingMetadata {
        path: p_b.clone(),
        capture_time: Some(t1),
        fallback_time: Some(t3),
        coordinate: None,
    }];
    assert!(apply_recursive_metadata_enrichment(&mut rec, &enriched));
    assert!(rec.metadata_complete);
    assert_eq!(rec.paths, vec![p_a.clone(), p_b.clone()]);
    assert_eq!(
        rec.pending_capture_order.as_deref(),
        Some(&[p_b.clone(), p_a.clone()][..])
    );

    assert!(apply_recursive_capture_order(&mut rec));
    assert_eq!(rec.paths, vec![p_b.clone(), p_a.clone()]);
    assert!(rec.pending_capture_order.is_none());
    assert!(!apply_recursive_capture_order(&mut rec));

    // Re-enriching when already in capture-time order produces no pending offer.
    assert!(!apply_recursive_metadata_enrichment(&mut rec, &enriched));
    assert!(rec.pending_capture_order.is_none());
}

#[test]
fn selection_viewer_images_includes_non_hidden_subdirectory_members_and_respects_order() {
    let dir = PathBuf::from("/lib/2026");
    let direct_kept = dir.join("cover.jpg");
    let direct_deleted = dir.join("gone_direct.jpg");
    let sub_a = dir.join("Jan/a.jpg");
    let sub_b = dir.join("Aug/b.jpg");
    let sub_hidden = dir.join("Hidden/c.jpg");
    let sub_missing = dir.join("Feb/gone.jpg");

    let members = vec![
        direct_kept.clone(),
        direct_deleted,
        sub_a.clone(),
        sub_b.clone(),
        sub_hidden,
        sub_missing.clone(),
    ];
    let hidden = HashSet::from([dir.join("Hidden")]);
    let missing = HashSet::from([sub_missing]);

    // Without resolved order: live direct members first, then live non-hidden subdir members.
    // Deleted direct files are NOT resurrected because `direct_images` is the live dir listing.
    let initial = selection_viewer_images(
        &dir,
        std::slice::from_ref(&direct_kept),
        &members,
        &hidden,
        &missing,
        None,
    );
    assert_eq!(
        initial,
        vec![direct_kept.clone(), sub_a.clone(), sub_b.clone()]
    );
    assert!(selection_has_subdirectory_members(&dir, &members, &hidden));

    // With resolved capture-time order: follows resolved order.
    let ordered = selection_viewer_images(
        &dir,
        std::slice::from_ref(&direct_kept),
        &members,
        &hidden,
        &missing,
        Some(&[sub_b.clone(), direct_kept.clone(), sub_a.clone()]),
    );
    assert_eq!(ordered, vec![sub_b, direct_kept, sub_a]);
}

#[test]
fn grid_selection_demands_velocity_and_speculative_indices() {
    let mut selection = ImageSelection::default();
    selection.select(2, false, false);
    assert_eq!(selection.indices, BTreeSet::from([2]));
    selection.select(4, false, true);
    assert_eq!(selection.indices, BTreeSet::from([2, 4]));
    selection.select(6, true, false);
    assert_eq!(selection.indices, BTreeSet::from([4, 5, 6]));

    assert_eq!(speculative_indices(20, 8..12, 1, 0, 3), vec![12, 13, 14]);
    assert_eq!(speculative_indices(20, 8..12, -1, 0, 3), vec![7, 6, 5]);
    assert_eq!(overscan_rows_for_velocity(30.0, 1), (0, 0));
    assert_eq!(overscan_rows_for_velocity(6.0, 1), (1, 5));
    assert_eq!(overscan_rows_for_velocity(1.0, -1), (3, 1));
    assert_eq!(directional_adjacent_indices(2, 8, 1, 4), vec![3, 4, 5, 6]);
    assert_eq!(initial_adjacent_indices(5, 10, 4), vec![6, 4, 7, 3]);
    assert_eq!(
        ImageViewState::clamped_pan((500.0, -500.0), (1000, 800), (600.0, 400.0)),
        (200.0, -200.0)
    );
}

#[test]
fn selection_settings_and_scanner_helpers() {
    use catalog::selections::AlbumSelection;
    let existing = vec![AlbumSelection {
        name: "Selection 1".to_owned(),
        created_at: String::new(),
        members: Vec::new(),
    }];
    assert_eq!(auto_selection_name(&existing), "Selection 2");
    assert!(validated_selection_name(&existing, "  ", None).is_err());
    assert!(validated_selection_name(&existing, "Selection 1", None).is_err());
    assert_eq!(
        validated_selection_name(&existing, "Best Shots", None),
        Ok("Best Shots".to_owned())
    );
    assert!(settings_row_visible(
        "library",
        "",
        "library",
        "Picture library"
    ));
    assert!(settings_row_visible(
        "library",
        "face",
        "faces",
        "Face workers"
    ));
    let region = ScanRegionFractions {
        x0: 0.2,
        y0: 0.2,
        x1: 0.8,
        y1: 0.8,
    };
    let hit = region_handle_hit((0.2, 0.2), region, (0.03, 0.03)).unwrap();
    assert!(hit.left && hit.top && !hit.right && !hit.bottom);
    let (zoom, origin) = zoom_view(1.0, (0.0, 0.0), (0.5, 0.5), 2.0);
    assert!((zoom - 2.0).abs() < 1e-6);
    assert!((origin.0 - 0.25).abs() < 1e-6);
    assert_eq!(
        format_tooltip_resolution((6000, 4000)),
        "6000 × 4000 (24.0 MP)"
    );
    assert_eq!(
        format_tooltip_format(Path::new("photo.cr3")).as_deref(),
        Some("CR3")
    );
}

#[test]
fn develop_inspector_and_section_mapping() {
    assert_eq!(develop_section("Exposure"), "Light");
    assert_eq!(develop_section("White balance"), "Color");
    assert_eq!(develop_section("Clarity"), "Presence");
    assert_eq!(develop_section("Sharpening"), "Detail");
    assert_eq!(develop_section("Monochrome Red"), "Black & white");
    let recipe = catalog::DevelopRecipe {
        exposure_ev: Some(1.25),
        ..catalog::DevelopRecipe::default()
    };
    let edits = format_develop_edits(&recipe);
    assert_eq!(edits, vec![("Exposure".to_owned(), "1.25".to_owned())]);
}

#[test]
fn ensure_thumbnails_capacity_assessment_and_explanations() {
    let variant = RenderVariant::Thumbnail { width: 216 };
    let est = default_estimated_thumbnail_bytes(variant);
    let hidpi_est = default_estimated_thumbnail_bytes(RenderVariant::Thumbnail { width: 432 });
    assert!(hidpi_est > est * 3, "2x width should ~4x estimated bytes");

    let fits = assess_thumbnail_cache_capacity(variant, 10, 0, 0, est * 10);
    assert!(fits.fits());
    assert_eq!(fits.missing_images, 10);

    let too_small =
        assess_thumbnail_cache_capacity(variant, 100, 20, 20 * 100_000, 5 * 1024 * 1024);
    assert!(!too_small.fits());
    assert_eq!(too_small.estimated_total_bytes, 100 * 100_000);
    assert!(too_small.recommended_mib() >= 12);

    let upfront_msg = too_small.explanation("Trips", false);
    assert!(upfront_msg.contains("Trips"));
    assert!(upfront_msg.contains("Render disk cache limit"));
    assert!(!upfront_msg.contains("evicted"));

    let evicted_msg = too_small.explanation("Trips", true);
    assert!(evicted_msg.contains("Trips"));
    assert!(evicted_msg.contains("evicted"));

    // Eviction alongside other previews (subtree fits in isolation, limit >= estimated)
    // must not produce a contradictory "needed < limit" message.
    let shared_eviction = CacheCapacityAssessment {
        total_images: 10,
        cached_images: 10,
        missing_images: 0,
        cached_bytes: 8 * 1024 * 1024,
        estimated_total_bytes: 8 * 1024 * 1024,
        cache_limit_bytes: 16 * 1024 * 1024,
        recommended_min_bytes: 17 * 1024 * 1024,
    };
    let shared_msg = shared_eviction.explanation("Trips", true);
    assert!(shared_msg.contains("alongside other previews"));
    assert!(shared_msg.contains("17 MiB"));
}

#[test]
fn plan_and_verify_ensure_thumbnails_recurses_respects_hidden_and_detects_eviction() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let trips = root.path().join("Trips");
    let day1 = trips.join("Day1");
    let day2 = trips.join("Day2");
    let hidden_dir = trips.join("Private");
    let hidden_sub = hidden_dir.join("Nested");
    fs::create_dir_all(&day1).unwrap();
    fs::create_dir_all(&day2).unwrap();
    fs::create_dir_all(&hidden_sub).unwrap();

    // Write distinct noisy 128x128 PNGs so compressed thumbnails have realistic byte sizes.
    let write_noisy = |path: &Path, seed: u32| {
        let mut img = image::RgbImage::new(128, 128);
        let mut state = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        for pixel in img.pixels_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (state >> 24) as u8;
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let g = (state >> 24) as u8;
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let b = (state >> 24) as u8;
            *pixel = image::Rgb([r, g, b]);
        }
        img.save(path).unwrap();
    };
    let p1 = trips.join("cover.png");
    let p2 = day1.join("a.png");
    let p3 = day2.join("b.png");
    let p_hidden = hidden_dir.join("secret.png");
    let p_hidden_nested = hidden_sub.join("deep.png");
    write_noisy(&p1, 1);
    write_noisy(&p2, 2);
    write_noisy(&p3, 3);
    write_noisy(&p_hidden, 4);
    write_noisy(&p_hidden_nested, 5);

    let broker = ResourceBroker::new(2, 1, 2);
    let scanner = DirectoryScanner::new(broker.clone());
    let renderer = crate::preview::PreviewRenderer::with_broker_and_disk_cache_limit(
        cache.path().to_path_buf(),
        broker,
        4,
        16 * 1024 * 1024,
    );
    let variant = RenderVariant::Thumbnail { width: 216 };
    let cancel = Arc::new(AtomicBool::new(false));

    // Pre-cache p1 so planning observes 1 cached and 2 missing.
    let state = renderer.render(p1.clone(), variant, false, true, &cancel);
    assert!(matches!(state, crate::preview::PreviewState::Loaded(_)));
    renderer.flush_disk_cache_writes(&cancel);

    let hidden = HashSet::from([hidden_dir.clone()]);
    let plan = plan_ensure_thumbnails(
        &scanner,
        &renderer,
        root.path(),
        trips.clone(),
        RawJpegPreference::Raw,
        &hidden,
        false,
        None,
        variant,
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(plan.all_targets.len(), 3, "hidden subtree must be skipped");
    assert_eq!(plan.already_cached_targets.len(), 1);
    assert_eq!(plan.missing_targets.len(), 2);
    assert!(plan.assessment.cached_bytes > 0);
    assert!(plan.assessment.fits());

    // Explicitly planning on a hidden folder itself MUST still recurse into its
    // own subdirectories.
    let hidden_plan = plan_ensure_thumbnails(
        &scanner,
        &renderer,
        root.path(),
        hidden_dir,
        RawJpegPreference::Raw,
        &hidden,
        false,
        None,
        variant,
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(
        hidden_plan.all_targets.len(),
        2,
        "explicitly targeting a hidden folder must include its nested subfolders"
    );

    // Non-eviction unpersisted target (zero LRU evictions, large cache) must
    // return `Ok { unpersisted_targets }` instead of falsely reporting `CacheTooSmall`.
    let non_eviction_outcome = verify_ensured_thumbnails_batch(
        &renderer,
        variant,
        3,
        plan.already_cached_targets.len(),
        plan.assessment.cached_bytes,
        plan.initial_evictions,
        plan.initial_clears,
        &plan.missing_targets,
        &plan.already_cached_targets,
        false,
        &cancel,
    );
    match non_eviction_outcome {
        BatchVerificationOutcome::Ok {
            unpersisted_targets,
            ..
        } => {
            assert_eq!(unpersisted_targets.len(), 2);
        }
        other => panic!("expected Ok with unpersisted_targets, got {other:?}"),
    }

    // Clearing the cache mid-run must be reported as `CacheCleared`, not `CacheTooSmall`.
    renderer.clear_disk_cache().unwrap();
    let cleared_outcome = verify_ensured_thumbnails_batch(
        &renderer,
        variant,
        3,
        plan.already_cached_targets.len(),
        plan.assessment.cached_bytes,
        plan.initial_evictions,
        plan.initial_clears,
        &plan.missing_targets,
        &plan.already_cached_targets,
        true,
        &cancel,
    );
    assert_eq!(cleared_outcome, BatchVerificationOutcome::CacheCleared);

    // Re-cache p1, shrink cache, and verify both upfront and runtime eviction detection.
    let state = renderer.render(p1.clone(), variant, false, true, &cancel);
    assert!(matches!(state, crate::preview::PreviewState::Loaded(_)));
    renderer.flush_disk_cache_writes(&cancel);

    let one_thumb_bytes = plan.assessment.cached_bytes;
    assert!(renderer.set_disk_cache_max_bytes(one_thumb_bytes + 64));
    renderer.prune_disk_cache().unwrap();
    let tight_plan = plan_ensure_thumbnails(
        &scanner,
        &renderer,
        root.path(),
        trips,
        RawJpegPreference::Raw,
        &hidden,
        false,
        None,
        variant,
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(!tight_plan.assessment.fits());

    // Simulate runtime eviction: render the 2 missing thumbnails into the tiny
    // cache and verify `verify_ensured_thumbnails_batch` reports CacheTooSmall with evicted=true.
    for target in &tight_plan.missing_targets {
        let s = renderer.render(target.display_path.clone(), variant, false, true, &cancel);
        assert!(matches!(s, crate::preview::PreviewState::Loaded(_)));
    }
    let verification = verify_ensured_thumbnails_batch(
        &renderer,
        variant,
        3,
        tight_plan.already_cached_targets.len(),
        tight_plan.assessment.cached_bytes,
        tight_plan.initial_evictions,
        tight_plan.initial_clears,
        &tight_plan.missing_targets,
        &tight_plan.already_cached_targets,
        true,
        &cancel,
    );
    match verification {
        BatchVerificationOutcome::CacheTooSmall {
            assessment,
            evicted,
        } => {
            assert!(evicted, "expected genuine LRU eviction to set evicted=true");
            assert!(assessment.recommended_min_bytes > renderer.disk_cache_max_bytes());
        }
        other => panic!("expected CacheTooSmall, got {other:?}"),
    }

    // Steady-state unrelated LRU eviction + a single unpersisted batch write
    // while all sentinels remain intact and total capacity still fits must
    // return `Ok { unpersisted_targets }` for retry instead of false `CacheTooSmall`.
    renderer.clear_disk_cache().unwrap();
    let generous_budget = one_thumb_bytes.saturating_mul(6).max(64 * 1024);
    renderer.set_disk_cache_max_bytes(generous_budget);
    // Render sentinel p1 into the cache and confirm it is present.
    assert!(matches!(
        renderer.render(p1.clone(), variant, false, true, &cancel),
        crate::preview::PreviewState::Loaded(_)
    ));
    renderer.flush_disk_cache_writes(&cancel);
    let steady_evictions = renderer.disk_cache_eviction_count();
    let steady_clears = renderer.disk_cache_clear_count();
    // Temporarily render an unrelated photo in a tiny budget to bump
    // `eviction_count`, then restore the generous budget while keeping p1
    // cached (by rendering p1 again after unrelated eviction).
    let unrelated = root.path().join("unrelated.png");
    write_noisy(&unrelated, 6);
    renderer.set_disk_cache_max_bytes(one_thumb_bytes + 64);
    assert!(matches!(
        renderer.render(unrelated.clone(), variant, false, true, &cancel),
        crate::preview::PreviewState::Loaded(_)
    ));
    renderer.flush_disk_cache_writes(&cancel);
    assert!(
        renderer.disk_cache_eviction_count() > steady_evictions,
        "test setup requires at least one unrelated LRU eviction"
    );
    renderer.set_disk_cache_max_bytes(generous_budget);
    assert!(matches!(
        renderer.render(p1.clone(), variant, false, true, &cancel),
        crate::preview::PreviewState::Loaded(_)
    ));
    renderer.flush_disk_cache_writes(&cancel);

    let steady_outcome = verify_ensured_thumbnails_batch(
        &renderer,
        variant,
        2,
        1,
        one_thumb_bytes,
        steady_evictions,
        steady_clears,
        &plan.missing_targets[..1],
        &plan.already_cached_targets,
        false,
        &cancel,
    );
    match steady_outcome {
        BatchVerificationOutcome::Ok {
            unpersisted_targets,
            ..
        } => {
            assert_eq!(
                unpersisted_targets.len(),
                1,
                "missing batch write with intact sentinels and fitting budget must retry instead of false CacheTooSmall"
            );
        }
        other => panic!("expected Ok with retryable unpersisted target, got {other:?}"),
    }
}
