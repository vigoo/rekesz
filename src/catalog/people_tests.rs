use super::*;
use test_r::test;

#[test]
fn every_lightroom_orientation_round_trips_a_valid_rectangle() {
    for orientation in ["AB", "BA", "BC", "CB", "CD", "DC", "DA", "AD"] {
        let bounds = displayed_bounds_to_source([0.1, 0.2, 0.4, 0.7], orientation).unwrap();
        assert!(valid_bounds(bounds), "{orientation}: {bounds:?}");
        assert!((bounds[2] - bounds[0] > 0.0) && (bounds[3] - bounds[1] > 0.0));
    }
}

#[test]
fn lightroom_clockwise_display_bounds_are_mapped_back_to_source() {
    let bounds = displayed_bounds_to_source([0.4, 0.1, 0.8, 0.4], "BC").unwrap();
    for (actual, expected) in bounds.into_iter().zip([0.1, 0.2, 0.4, 0.6]) {
        assert!((actual - expected).abs() < 1e-6);
    }
}

#[test]
fn moved_and_missing_assets_relink_exclude_and_purge_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let original = root.path().join("album-a/photo.jpg");
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::write(&original, b"unique-photo-bytes-12345").unwrap();
    super::super::initialize_test_catalog(root.path()).unwrap();
    super::super::sync_asset_inventory(
        root.path(),
        std::slice::from_ref(&original),
        "yunet-2023mar+sface-2021dec",
        "sface-2021dec",
    )
    .unwrap();
    let face_id = add_manual_face(
        root.path(),
        &original,
        [0.2, 0.2, 0.5, 0.5],
        None,
        Some("Alice"),
    )
    .unwrap();
    assert_eq!(
        list_people_page(root.path(), None, 0, 20)
            .unwrap()
            .items
            .len(),
        1
    );

    // Move photo externally to album-b; inventory sync must relink the existing
    // asset_id in place without duplicating faces or losing Alice's tag.
    let moved = root.path().join("album-b/renamed.jpg");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::rename(&original, &moved).unwrap();
    super::super::sync_asset_inventory(
        root.path(),
        std::slice::from_ref(&moved),
        "yunet-2023mar+sface-2021dec",
        "sface-2021dec",
    )
    .unwrap();
    assert_eq!(count_missing_assets(root.path()).unwrap(), 0);
    let overlays = list_asset_faces(root.path(), &moved).unwrap();
    assert_eq!(overlays.len(), 1);
    assert_eq!(overlays[0].face_id, face_id);
    assert_eq!(overlays[0].person_name.as_deref(), Some("Alice"));

    // Delete file from disk -> marked missing, excluded from People counts, preserved until purged.
    std::fs::remove_file(&moved).unwrap();
    super::super::sync_asset_inventory(
        root.path(),
        &[],
        "yunet-2023mar+sface-2021dec",
        "sface-2021dec",
    )
    .unwrap();
    assert_eq!(count_missing_assets(root.path()).unwrap(), 1);
    assert_eq!(
        list_people_page(root.path(), None, 0, 20)
            .unwrap()
            .items
            .len(),
        0
    );

    // Explicit purge removes missing asset & cascades its faces.
    assert_eq!(purge_missing_assets(root.path()).unwrap(), 1);
    assert_eq!(count_missing_assets(root.path()).unwrap(), 0);
}

#[test]
fn unnamed_clusters_ignored_recovery_delete_person_and_undo_work_end_to_end() {
    let root = tempfile::tempdir().unwrap();
    let photo = root.path().join("group.jpg");
    std::fs::write(&photo, b"group-photo").unwrap();
    super::super::initialize_test_catalog(root.path()).unwrap();
    super::super::sync_asset_inventory(
        root.path(),
        std::slice::from_ref(&photo),
        "yunet-2023mar+sface-2021dec",
        "sface-2021dec",
    )
    .unwrap();

    // Add 4 unnamed faces: 2 in cluster A ([1,0,0,0]), 2 in cluster B ([0,1,0,0]).
    let f1 = add_manual_face(root.path(), &photo, [0.05, 0.1, 0.20, 0.3], None, None).unwrap();
    let f2 = add_manual_face(root.path(), &photo, [0.25, 0.1, 0.40, 0.3], None, None).unwrap();
    let f3 = add_manual_face(root.path(), &photo, [0.50, 0.1, 0.65, 0.3], None, None).unwrap();
    let f4 = add_manual_face(root.path(), &photo, [0.70, 0.1, 0.85, 0.3], None, None).unwrap();

    let encode = |v: [f32; 4]| -> Vec<u8> { v.into_iter().flat_map(f32::to_le_bytes).collect() };
    let conn = writable_connection(root.path()).unwrap();
    for (fid, vec) in [
        (f1, [1.0, 0.0, 0.0, 0.0]),
        (f2, [0.98, 0.1, 0.0, 0.0]),
        (f3, [0.0, 1.0, 0.0, 0.0]),
        (f4, [0.05, 0.99, 0.0, 0.0]),
    ] {
        conn.execute(
            "INSERT INTO face_embeddings(face_id, model_id, dimensions, vector, source_size, source_modified_ns, created_at)
             VALUES(?1, ?2, 4, ?3, 11, 1, datetime('now'))",
            params![fid, crate::catalog::recognition::PRODUCTION_SFACE_MODEL_ID, encode(vec)],
        )
        .unwrap();
    }
    drop(conn);

    // Clustering must find 2 clusters of 2 faces each.
    let clusters = list_unnamed_face_clusters(root.path(), None, 2, 10).unwrap();
    assert_eq!(clusters.len(), 2);
    assert_eq!(clusters[0].faces.len(), 2);
    assert_eq!(clusters[1].faces.len(), 2);

    // Create person from cluster 1, then verify Undo reverts it!
    let pid = create_person_from_faces(root.path(), "Bob", &[f1, f2]).unwrap();
    assert_eq!(
        search_people_by_name(root.path(), "bo", 10).unwrap().len(),
        1
    );
    assert!(
        undo_most_recent_decision_batch(root.path())
            .unwrap()
            .is_some()
    );
    let overlays_after_undo = list_asset_faces(root.path(), &photo).unwrap();
    assert!(
        overlays_after_undo
            .iter()
            .all(|f| f.kind == FaceAssignmentKind::Unassigned)
    );

    // Re-assign f1 to Bob, then delete Bob -> f1 returns to unnamed.
    assign_faces_to_person(root.path(), pid, &[f1]).unwrap();
    delete_person(root.path(), pid).unwrap();
    assert!(
        search_people_by_name(root.path(), "Bob", 10)
            .unwrap()
            .is_empty()
    );

    // Ignore f3 -> appears in ignored faces list -> restore -> active again.
    apply_decisions(
        root.path(),
        &DecisionBatch {
            id: "ignore-f3".to_owned(),
            commands: vec![DecisionCommand {
                face_id: f3,
                person_id: None,
                action: DecisionAction::Ignore,
            }],
        },
    )
    .unwrap();
    let ignored = list_ignored_faces_page_cancellable(
        root.path(),
        None,
        0,
        20,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(ignored.total, 1);
    assert_eq!(ignored.items[0].face_id, f3);
    assert_eq!(restore_ignored_faces(root.path(), &[f3]).unwrap(), 1);
    let ignored_after = list_ignored_faces_page_cancellable(
        root.path(),
        None,
        0,
        20,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(ignored_after.total, 0);
}
