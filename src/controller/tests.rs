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
