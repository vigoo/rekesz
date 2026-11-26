use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use rusqlite::{Connection, params};
use test_r::test;

use super::*;
use crate::catalog::{encode_relative_path, initialize_test_catalog, scope_key};

/// Every row that hangs off an asset id, as far as this feature is
/// concerned: a move must change the path and nothing else.
#[derive(Debug, Eq, PartialEq)]
struct AssetRows {
    id: i64,
    relative: PathBuf,
    faces: i64,
    embeddings: i64,
    assignments: i64,
    recipes: i64,
    inventory: i64,
    analysis: i64,
    scope_ancestors: i64,
}

struct Library(tempfile::TempDir);

impl Library {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        initialize_test_catalog(root.path()).unwrap();
        Self(root)
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn open(&self) -> Connection {
        Connection::open(catalog_path(self.root())).unwrap()
    }

    fn state(&self) -> Vec<AssetRows> {
        let connection = self.open();
        let mut query = connection
            .prepare(
                "SELECT asset.id, asset.relative_path,
                   (SELECT count(*) FROM faces WHERE asset_id = asset.id),
                   (SELECT count(*) FROM face_embeddings
                     WHERE face_id IN (SELECT id FROM faces WHERE asset_id = asset.id)),
                   (SELECT count(*) FROM face_assignments
                     WHERE face_id IN (SELECT id FROM faces WHERE asset_id = asset.id)),
                   (SELECT count(*) FROM develop_recipes WHERE asset_id = asset.id),
                   (SELECT count(*) FROM analysis_asset_inventory WHERE asset_id = asset.id),
                   (SELECT count(*) FROM face_analysis_state WHERE asset_id = asset.id),
                   (SELECT count(*) FROM asset_scope_ancestors WHERE asset_id = asset.id)
                 FROM assets asset ORDER BY asset.id",
            )
            .unwrap();
        let rows = query
            .query_map([], |row| {
                Ok(AssetRows {
                    id: row.get(0)?,
                    relative: decode_relative_path(&row.get::<_, Vec<u8>>(1)?).unwrap(),
                    faces: row.get(2)?,
                    embeddings: row.get(3)?,
                    assignments: row.get(4)?,
                    recipes: row.get(5)?,
                    inventory: row.get(6)?,
                    analysis: row.get(7)?,
                    scope_ancestors: row.get(8)?,
                })
            })
            .unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    }

    /// Assert the stored scope key is the one the path implies, for every
    /// asset: a rewritten path with a stale key would silently drop out of
    /// every scoped people query.
    fn assert_scope_keys_match_paths(&self) {
        let connection = self.open();
        let mut query = connection
            .prepare("SELECT relative_path, scope_key FROM assets")
            .unwrap();
        let rows = query
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .unwrap();
        for row in rows {
            let (encoded, stored) = row.unwrap();
            let relative = decode_relative_path(&encoded).unwrap();
            assert_eq!(
                stored,
                scope_key(&relative).unwrap(),
                "{}",
                relative.display()
            );
        }
    }
}

fn path(relative: &str) -> PathBuf {
    PathBuf::from(relative)
}

/// An asset with one of everything that hangs off an asset id.
fn seed_analyzed_asset(connection: &Connection, id: i64, relative: &str) {
    connection
        .execute(
            "INSERT INTO assets(id, relative_path, scope_key) VALUES(?1, ?2, ?3)",
            params![
                id,
                encode_relative_path(Path::new(relative)).unwrap(),
                scope_key(Path::new(relative)).unwrap()
            ],
        )
        .unwrap();
    let face = id * 10;
    connection
        .execute_batch(&format!(
            "INSERT OR IGNORE INTO people(id, display_name, created_at, updated_at)
                 VALUES(1, 'Ada', '2020-01-01', '2020-01-01');
             INSERT INTO develop_recipes(asset_id, recipe_json, recipe_digest, imported_at)
                 VALUES({id}, '{{}}', X'00', '2020-01-01');
             INSERT INTO analysis_asset_inventory(asset_id, source_size, source_modified_ns,
                 source_fingerprint, discovered_at) VALUES({id}, 10, 20, X'0102', '2020-01-01');
             INSERT INTO faces(id, asset_id, provenance, source_key, left, top, right, bottom,
                 origin, updated_at)
                 VALUES({face}, {id}, 'rekesz', 'face-{id}', .1, .1, .3, .3, 'rekesz', '2020-01-01');
             INSERT INTO face_assignments(face_id, person_id, kind, provenance, updated_at)
                 VALUES({face}, 1, 'confirmed', 'rekesz', '2020-01-01');
             INSERT INTO face_embeddings(face_id, model_id, dimensions, vector, created_at)
                 VALUES({face}, 'sface', 2, X'0102', '2020-01-01');
             INSERT INTO face_analysis_state(asset_id, detector_model_id, source_size,
                 source_modified_ns, status, attempts, updated_at)
                 VALUES({id}, 'detector', 10, 20, 'complete', 1, '2020-01-01');
             INSERT INTO asset_scope_ancestors(build_epoch, asset_id, scope_key)
                 VALUES(1, {id}, X'01');"
        ))
        .unwrap();
}

#[test]
fn commit_follows_the_folder_and_keeps_every_asset_row() {
    let library = Library::new();
    {
        let connection = library.open();
        seed_analyzed_asset(&connection, 1, "trips/a.jpg");
        seed_analyzed_asset(&connection, 2, "trips/italy/day one/b.jpg");
        seed_analyzed_asset(&connection, 3, "other/c.jpg");
        // Shares the name prefix, must not move.
        seed_analyzed_asset(&connection, 4, "trips-2024/d.jpg");
    }
    let before = library.state();

    begin_album_move(library.root(), &path("trips"), &path("archive/trips")).unwrap();
    let rewrite =
        commit_album_move(library.root(), &path("trips"), &path("archive/trips"), None).unwrap();

    assert_eq!(
        rewrite,
        AlbumMoveRewrite {
            assets: 2,
            ..AlbumMoveRewrite::default()
        }
    );
    let after = library.state();
    let relatives = after
        .iter()
        .map(|asset| (asset.id, asset.relative.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        relatives,
        vec![
            (1, path("archive/trips/a.jpg")),
            (2, path("archive/trips/italy/day one/b.jpg")),
            (3, path("other/c.jpg")),
            (4, path("trips-2024/d.jpg")),
        ]
    );
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(before.id, after.id, "asset ids must never change");
        assert_eq!(before.faces, after.faces);
        assert_eq!(before.embeddings, after.embeddings);
        assert_eq!(before.assignments, after.assignments);
        assert_eq!(before.recipes, after.recipes);
        assert_eq!(before.inventory, after.inventory);
        assert_eq!(before.analysis, after.analysis);
        assert_eq!(before.scope_ancestors, after.scope_ancestors);
    }
    library.assert_scope_keys_match_paths();
}

#[test]
fn commit_moves_hidden_roots_and_selections_with_the_album() {
    use crate::catalog::selections::{
        AlbumSelection, load_album_selections, save_album_selections,
    };
    let library = Library::new();
    let root = library.root();
    fs::create_dir_all(root.join("trips")).unwrap();
    fs::create_dir_all(root.join("other")).unwrap();
    fs::create_dir_all(root.join("elsewhere")).unwrap();
    let hidden = HashSet::from([root.join("trips/private"), root.join("elsewhere/secret")]);
    super::super::save_hidden_subtrees(root, &hidden).unwrap();
    save_album_selections(
        root,
        &root.join("trips"),
        &[AlbumSelection {
            name: "picks".to_owned(),
            members: vec![root.join("trips/a.jpg"), root.join("other/c.jpg")],
            created_at: "2020-01-01".to_owned(),
        }],
    )
    .unwrap();
    // A selection elsewhere that reaches into the album moves its member.
    save_album_selections(
        root,
        &root.join("other"),
        &[AlbumSelection {
            name: "from-trips".to_owned(),
            members: vec![root.join("trips/a.jpg")],
            created_at: "2020-01-01".to_owned(),
        }],
    )
    .unwrap();

    begin_album_move(root, &path("trips"), &path("archive/trips")).unwrap();
    let rewrite = commit_album_move(root, &path("trips"), &path("archive/trips"), None).unwrap();

    assert_eq!(rewrite.hidden_subtrees, 1);
    assert_eq!(rewrite.selections, 1);
    assert_eq!(rewrite.selection_members, 2);
    assert_eq!(
        super::super::load_hidden_subtrees(root).unwrap(),
        HashSet::from([
            root.join("archive/trips/private"),
            root.join("elsewhere/secret"),
        ])
    );
    let selections = load_album_selections(root).unwrap();
    assert!(!selections.contains_key(&root.join("trips")));
    assert_eq!(selections[&root.join("archive/trips")][0].name, "picks");
    assert_eq!(
        selections[&root.join("archive/trips")][0].members,
        vec![root.join("archive/trips/a.jpg"), root.join("other/c.jpg")]
    );
    assert_eq!(
        selections[&root.join("other")][0].members,
        vec![root.join("archive/trips/a.jpg")]
    );
}

#[test]
fn journaling_refuses_a_destination_that_still_has_records() {
    let library = Library::new();
    let root = library.root();
    let from = path("trips");
    let to = path("external/trips");
    {
        let connection = library.open();
        seed_analyzed_asset(&connection, 1, "trips/a.jpg");
    }
    // The album on the external disk, which is not connected: its folder is
    // not on disk, so nothing on the filesystem says the path is taken.
    seed_analyzed_asset(&library.open(), 9, "external/trips/old.jpg");
    let records = begin_album_move(root, &from, &to).unwrap();
    assert_eq!(
        records,
        BeginAlbumMove::Occupied(OccupiedDestination {
            assets: 1,
            ..OccupiedDestination::default()
        })
    );
    assert!(pending_album_moves(root).unwrap().is_empty());
    assert_eq!(
        library
            .state()
            .iter()
            .map(|asset| asset.id)
            .collect::<Vec<_>>(),
        vec![1, 9],
        "neither the album nor the records below the destination may go"
    );

    // A hidden root, a selection, or a lone selection member below the
    // destination refuses just the same.
    library.open().execute("DELETE FROM assets", []).unwrap();
    let hidden = HashSet::from([root.join("external/trips/secret")]);
    super::super::save_hidden_subtrees(root, &hidden).unwrap();
    assert_eq!(
        begin_album_move(root, &from, &to).unwrap(),
        BeginAlbumMove::Occupied(OccupiedDestination {
            hidden_subtrees: 1,
            ..OccupiedDestination::default()
        })
    );

    // Nothing was ever journaled, so a commit for this move is refused too.
    let refused = commit_album_move(root, &from, &to, None).unwrap_err();
    assert!(
        refused.to_string().contains("no album move is journaled"),
        "{refused:#}"
    );
}

#[test]
fn journaling_also_refuses_a_selection_member_below_the_destination() {
    use crate::catalog::selections::{AlbumSelection, save_album_selections};

    let library = Library::new();
    let root = library.root();
    // Another album's selection still lists a photo of the disconnected
    // disk's "trips". Rewriting a member onto that path would collide.
    save_album_selections(
        root,
        &root.join("other"),
        &[AlbumSelection {
            name: "favourites".to_owned(),
            members: vec![root.join("external/trips/old.jpg")],
            created_at: "2020-01-01".to_owned(),
        }],
    )
    .unwrap();

    let outcome = begin_album_move(root, &path("trips"), &path("external/trips")).unwrap();

    assert_eq!(
        outcome,
        BeginAlbumMove::Occupied(OccupiedDestination {
            selection_members: 1,
            ..OccupiedDestination::default()
        })
    );
    assert_eq!(
        destination_records(root, &path("external/trips")).unwrap(),
        OccupiedDestination {
            selection_members: 1,
            ..OccupiedDestination::default()
        }
    );
}

#[test]
fn reading_never_creates_a_catalog() {
    let root = tempfile::tempdir().unwrap();

    assert!(pending_album_moves(root.path()).unwrap().is_empty());
    assert_eq!(
        destination_records(root.path(), &path("anywhere")).unwrap(),
        OccupiedDestination::default()
    );
    cancel_album_move(root.path(), &path("anywhere")).unwrap();
    let recovery = recover_album_moves(root.path()).unwrap();
    assert_eq!(recovery, AlbumMoveRecovery::default());
    assert!(!catalog_path(root.path()).exists());
}

#[test]
fn a_repeated_commit_is_refused_and_touches_nothing() {
    let library = Library::new();
    let root = library.root();
    seed_analyzed_asset(&library.open(), 1, "trips/a.jpg");
    let from = path("trips");
    let to = path("archive/trips");

    assert_eq!(
        begin_album_move(root, &from, &to).unwrap(),
        BeginAlbumMove::Journaled
    );
    assert_eq!(pending_album_moves(root).unwrap().len(), 1);
    commit_album_move(root, &from, &to, None).unwrap();
    assert!(pending_album_moves(root).unwrap().is_empty());
    let moved = library.state();

    // Once committed, the album's own rows sit at the destination, exactly
    // where records that block a move would be. The missing journal row is
    // what tells a first commit from a repeated one.
    let again = commit_album_move(root, &from, &to, None).unwrap_err();
    assert!(
        again.to_string().contains("no album move is journaled"),
        "{again:#}"
    );
    assert_eq!(library.state(), moved);

    // Committing towards a destination other than the journaled one is a
    // caller bug; it must not move half a catalog.
    begin_album_move(root, &path("other"), &path("a/other")).unwrap();
    let mismatch = commit_album_move(root, &path("other"), &path("b/other"), None).unwrap_err();
    assert!(mismatch.to_string().contains("differs"), "{mismatch:#}");
    assert_eq!(library.state(), moved);
}

#[test]
fn commit_rejects_records_that_reach_the_destination_after_journaling() {
    let library = Library::new();
    let root = library.root();
    let from = path("trips");
    let to = path("archive/trips");
    seed_analyzed_asset(&library.open(), 1, "trips/a.jpg");
    begin_album_move(root, &from, &to).unwrap();
    // Written between the rename and the commit — by anything.
    seed_analyzed_asset(&library.open(), 9, "archive/trips/a.jpg");

    let refused = commit_album_move(root, &from, &to, None).unwrap_err();

    // The move fails whole; it never resolves the clash by deleting data.
    assert!(refused.to_string().contains("UNIQUE"), "{refused:#}");
    let relatives = library
        .state()
        .iter()
        .map(|asset| (asset.id, asset.relative.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        relatives,
        vec![(1, path("trips/a.jpg")), (9, path("archive/trips/a.jpg"))]
    );
    assert_eq!(pending_album_moves(root).unwrap().len(), 1);
}

#[test]
fn commit_queues_exactly_one_people_summary_rebuild() {
    let library = Library::new();
    let source_epoch = |connection: &Connection| -> i64 {
        connection
            .query_row(
                "SELECT source_epoch FROM people_summary_epoch WHERE id=1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    {
        let connection = library.open();
        seed_analyzed_asset(&connection, 1, "trips/a.jpg");
        seed_analyzed_asset(&connection, 2, "trips/b.jpg");
    }
    let before = source_epoch(&library.open());

    begin_album_move(library.root(), &path("trips"), &path("archive/trips")).unwrap();
    commit_album_move(library.root(), &path("trips"), &path("archive/trips"), None).unwrap();

    // Every scope-keyed summary is stale after a move, and one rebuild
    // covers all of them — not one per asset.
    assert_eq!(source_epoch(&library.open()), before + 1);
}

#[test]
fn journal_holds_the_latest_intent_until_committed_or_cancelled() {
    let library = Library::new();
    let root = library.root();

    begin_album_move(root, &path("trips"), &path("a/trips")).unwrap();
    assert_eq!(
        pending_album_moves(root).unwrap(),
        vec![PendingAlbumMove {
            from: path("trips"),
            to: path("a/trips")
        }]
    );
    // Re-aiming the same album replaces the stale intent instead of piling
    // up a second row for it.
    begin_album_move(root, &path("trips"), &path("b/trips")).unwrap();
    assert_eq!(
        pending_album_moves(root).unwrap(),
        vec![PendingAlbumMove {
            from: path("trips"),
            to: path("b/trips")
        }]
    );

    cancel_album_move(root, &path("trips")).unwrap();
    assert!(pending_album_moves(root).unwrap().is_empty());
    // Cancelling something that was never journaled is not an error.
    cancel_album_move(root, &path("trips")).unwrap();
}

/// A library with `trips/a.jpg` and `other/b.jpg` analyzed, and the folders
/// to match on disk.
fn interrupted_library() -> (Library, PathBuf) {
    let library = Library::new();
    let root = library.root().to_path_buf();
    fs::create_dir_all(root.join("trips")).unwrap();
    fs::create_dir_all(root.join("other")).unwrap();
    fs::create_dir_all(root.join("archive")).unwrap();
    // Recovery tells the album from any other folder by its cataloged
    // photos, so they have to be where the catalog says.
    fs::write(root.join("trips/a.jpg"), b"photo").unwrap();
    fs::write(root.join("other/b.jpg"), b"photo").unwrap();
    {
        let connection = library.open();
        seed_analyzed_asset(&connection, 1, "trips/a.jpg");
        seed_analyzed_asset(&connection, 2, "other/b.jpg");
    }
    (library, root)
}

fn relatives(library: &Library) -> Vec<PathBuf> {
    library
        .state()
        .iter()
        .map(|asset| asset.relative.clone())
        .collect()
}

#[test]
fn recovery_finishes_a_renamed_album_and_forgets_an_unstarted_one() {
    let (library, root) = interrupted_library();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    begin_album_move(&root, &path("other"), &path("archive/other")).unwrap();
    // The process died after this rename but before the other one.
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    assert_eq!(
        recovery.committed,
        vec![(
            PendingAlbumMove {
                from: path("trips"),
                to: path("archive/trips")
            },
            AlbumMoveRewrite {
                assets: 1,
                ..AlbumMoveRewrite::default()
            }
        )]
    );
    assert_eq!(
        recovery.discarded,
        vec![PendingAlbumMove {
            from: path("other"),
            to: path("archive/other")
        }]
    );
    assert!(recovery.unresolved.is_empty());
    assert_eq!(
        relatives(&library),
        vec![path("archive/trips/a.jpg"), path("other/b.jpg")]
    );
    assert!(pending_album_moves(&root).unwrap().is_empty());
    library.assert_scope_keys_match_paths();
}

#[test]
fn startup_preparation_finishes_an_interrupted_move() {
    let (library, root) = interrupted_library();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();

    super::super::prepare_existing_catalog(&root).unwrap();

    assert_eq!(
        relatives(&library),
        vec![path("archive/trips/a.jpg"), path("other/b.jpg")]
    );
    assert!(pending_album_moves(&root).unwrap().is_empty());
}

#[test]
fn recovery_keeps_the_journal_when_the_commit_fails_again() {
    let (library, root) = interrupted_library();
    // A row whose scope says "inside trips" but whose path does not: the
    // commit refuses rather than guess, so recovery must not forget it.
    library
        .open()
        .execute(
            "INSERT INTO assets(id, relative_path, scope_key) VALUES(3, ?1, ?2)",
            params![
                encode_relative_path(&path("elsewhere/c.jpg")).unwrap(),
                scope_key(&path("trips/c.jpg")).unwrap()
            ],
        )
        .unwrap();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    let [(pending, why)] = recovery.unresolved.as_slice() else {
        panic!("expected one unresolved move, got {recovery:?}");
    };
    assert_eq!(pending.from, path("trips"));
    assert!(why.contains("scope"), "{why}");
    // The album's good rows were not moved by the failed attempt.
    assert_eq!(
        relatives(&library),
        vec![
            path("trips/a.jpg"),
            path("other/b.jpg"),
            path("elsewhere/c.jpg")
        ]
    );
    assert_eq!(pending_album_moves(&root).unwrap().len(), 1);
}

#[test]
fn recovery_keeps_a_row_whose_album_is_on_no_connected_disk() {
    let (library, root) = interrupted_library();
    begin_album_move(&root, &path("trips"), &path("external/trips")).unwrap();
    // The disk with "external" is not connected, and neither is the folder:
    // only a later start can tell whether the rename completed.
    fs::remove_dir_all(root.join("trips")).unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    let [(pending, why)] = recovery.unresolved.as_slice() else {
        panic!("expected one unresolved move, got {recovery:?}");
    };
    assert_eq!(pending.to, path("external/trips"));
    assert_eq!(why, "its photos are on neither of the two paths");
    assert_eq!(
        relatives(&library),
        vec![path("trips/a.jpg"), path("other/b.jpg")]
    );
}

#[test]
fn recovery_forgets_a_row_whose_rename_never_completed() {
    let (library, root) = interrupted_library();
    // Something else now sits at the destination, but the source is still
    // there: the rename never happened and the catalog is already right.
    fs::create_dir_all(root.join("archive/trips")).unwrap();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    assert_eq!(
        recovery.discarded,
        vec![PendingAlbumMove {
            from: path("trips"),
            to: path("archive/trips")
        }]
    );
    assert!(recovery.unresolved.is_empty());
    assert_eq!(
        relatives(&library),
        vec![path("trips/a.jpg"), path("other/b.jpg")]
    );
}

#[cfg(unix)]
#[test]
fn recovery_keeps_a_row_it_is_not_allowed_to_inspect() {
    use std::os::unix::fs::PermissionsExt as _;

    let (library, root) = interrupted_library();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();
    // The destination's parent cannot be entered, so whether the rename
    // completed cannot be established. The catalog itself stays readable.
    let archive = root.join("archive");
    let before = fs::metadata(&archive).unwrap().permissions();
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o000)).unwrap();
    let inspectable = fs::symlink_metadata(archive.join("trips")).is_ok();
    let recovery = recover_album_moves(&root);
    fs::set_permissions(&archive, before).unwrap();
    // Root bypasses file permissions; the case cannot be set up there.
    if inspectable {
        eprintln!("recovery_keeps_a_row_it_is_not_allowed_to_inspect: skipped (running as root)");
        return;
    }

    let recovery = recovery.unwrap();
    let [(_, why)] = recovery.unresolved.as_slice() else {
        panic!("expected one unresolved move, got {recovery:?}");
    };
    assert!(why.contains("could not be inspected"), "{why}");
    // A permission problem is not a missing album: nothing was committed or forgotten.
    assert_eq!(pending_album_moves(&root).unwrap().len(), 1);
    assert_eq!(
        relatives(&library),
        vec![path("trips/a.jpg"), path("other/b.jpg")]
    );
}

#[test]
fn recovery_drops_an_unreadable_row_without_failing_the_rest() {
    let (library, root) = interrupted_library();
    // Bytes no path encoding can decode.
    library
        .open()
        .execute(
            "INSERT INTO album_move_journal(from_path, to_path, started_at)
             VALUES (X'00ff', X'00fe', '2020-01-01')",
            [],
        )
        .unwrap();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    assert_eq!(recovery.committed.len(), 1);
    assert!(recovery.unresolved.is_empty());
    assert!(pending_album_moves(&root).unwrap().is_empty());
    assert_eq!(
        relatives(&library),
        vec![path("archive/trips/a.jpg"), path("other/b.jpg")]
    );
}

#[test]
fn a_different_folder_at_the_old_path_does_not_hide_a_completed_rename() {
    let (library, root) = interrupted_library();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();
    // Before the next start, something else is put where the album was.
    fs::create_dir_all(root.join("trips")).unwrap();
    fs::write(root.join("trips/something-else.jpg"), b"photo").unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    // Mere presence of "trips" must not read as "the rename never happened".
    assert!(recovery.unresolved.is_empty(), "{recovery:?}");
    assert_eq!(recovery.committed.len(), 1);
    assert_eq!(
        relatives(&library),
        vec![path("archive/trips/a.jpg"), path("other/b.jpg")]
    );
}

#[test]
fn a_different_folder_at_the_destination_is_not_given_the_records() {
    let (library, root) = interrupted_library();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    // The album itself is gone, and something else carries its name now.
    fs::remove_dir_all(root.join("trips")).unwrap();
    fs::create_dir_all(root.join("archive/trips")).unwrap();
    fs::write(root.join("archive/trips/something-else.jpg"), b"photo").unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    let [(_, why)] = recovery.unresolved.as_slice() else {
        panic!("expected one unresolved move, got {recovery:?}");
    };
    assert_eq!(why, "its photos are on neither of the two paths");
    assert_eq!(
        relatives(&library),
        vec![path("trips/a.jpg"), path("other/b.jpg")]
    );
}

#[test]
fn a_row_is_kept_while_its_photos_are_in_both_places() {
    let (library, root) = interrupted_library();
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    // A copy is left where the album was going.
    let destination = root.join("archive/trips");
    fs::create_dir_all(&destination).unwrap();
    fs::copy(root.join("trips/a.jpg"), destination.join("a.jpg")).unwrap();

    let recovery = recover_album_moves(&root).unwrap();

    // The photos of the album are on both paths; which folder is the moved
    // one is not for recovery to guess.
    let [(_, why)] = recovery.unresolved.as_slice() else {
        panic!("expected one unresolved move, got {recovery:?}");
    };
    assert_eq!(why, "its photos are on both of the two paths");
    assert_eq!(
        relatives(&library),
        vec![path("trips/a.jpg"), path("other/b.jpg")]
    );
}

#[test]
fn moving_an_ancestor_carries_interrupted_moves_along() {
    let (library, root) = interrupted_library();
    // "trips" was renamed into "archive" when the run died, and its commit
    // cannot succeed while the stray row below is there.
    begin_album_move(&root, &path("trips"), &path("archive/trips")).unwrap();
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();
    library
        .open()
        .execute(
            "INSERT INTO assets(id, relative_path, scope_key) VALUES(3, ?1, ?2)",
            params![
                encode_relative_path(&path("stray/x.jpg")).unwrap(),
                scope_key(&path("trips/x.jpg")).unwrap()
            ],
        )
        .unwrap();
    assert_eq!(recover_album_moves(&root).unwrap().unresolved.len(), 1);

    // The user moves "archive" on regardless.
    fs::create_dir_all(root.join("elsewhere")).unwrap();
    assert_eq!(
        begin_album_move(&root, &path("archive"), &path("elsewhere/archive")).unwrap(),
        BeginAlbumMove::Journaled
    );
    fs::rename(root.join("archive"), root.join("elsewhere/archive")).unwrap();
    commit_album_move(&root, &path("archive"), &path("elsewhere/archive"), None).unwrap();

    assert_eq!(
        pending_album_moves(&root).unwrap(),
        vec![PendingAlbumMove {
            from: path("trips"),
            to: path("elsewhere/archive/trips")
        }]
    );
    // Once the stray row is repaired, the next start finds the album.
    library
        .open()
        .execute("DELETE FROM assets WHERE id = 3", [])
        .unwrap();
    let recovery = recover_album_moves(&root).unwrap();
    assert!(recovery.unresolved.is_empty(), "{recovery:?}");
    assert_eq!(
        relatives(&library),
        vec![path("elsewhere/archive/trips/a.jpg"), path("other/b.jpg")]
    );
}

#[test]
fn commit_refuses_to_leave_behind_a_row_it_cannot_follow() {
    let library = Library::new();
    let root = library.root();
    {
        let connection = library.open();
        seed_analyzed_asset(&connection, 1, "trips/a.jpg");
        // Its path is below the album, its scope key is not: the scope-key
        // select would never find it, and it would stay at the old path.
        connection
            .execute(
                "INSERT INTO assets(id, relative_path, scope_key) VALUES(2, ?1, ?2)",
                params![
                    encode_relative_path(&path("trips/b.jpg")).unwrap(),
                    scope_key(&path("elsewhere/b.jpg")).unwrap()
                ],
            )
            .unwrap();
    }
    let from = path("trips");
    let to = path("archive/trips");
    begin_album_move(root, &from, &to).unwrap();

    let refused = commit_album_move(root, &from, &to, None).unwrap_err();

    assert!(refused.to_string().contains("needs repair"), "{refused:#}");
    assert_eq!(
        relatives(&library),
        vec![path("trips/a.jpg"), path("trips/b.jpg")],
        "a move that cannot be whole is not made at all"
    );
    assert_eq!(pending_album_moves(root).unwrap().len(), 1);
}

#[test]
fn a_commit_that_fails_halfway_changes_nothing() {
    use crate::catalog::selections::{
        AlbumSelection, load_album_selections, save_album_selections,
    };

    let library = Library::new();
    let root = library.root();
    seed_analyzed_asset(&library.open(), 1, "trips/a.jpg");
    save_album_selections(
        root,
        &root.join("trips"),
        &[AlbumSelection {
            name: "picks".to_owned(),
            members: vec![root.join("trips/a.jpg")],
            created_at: "2020-01-01".to_owned(),
        }],
    )
    .unwrap();
    let source_epoch = |connection: &Connection| -> i64 {
        connection
            .query_row(
                "SELECT source_epoch FROM people_summary_epoch WHERE id=1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let from = path("trips");
    let to = path("archive/trips");
    begin_album_move(root, &from, &to).unwrap();
    let before = (relatives(&library), source_epoch(&library.open()));

    fail_next_commit_after_relocation("disk full");
    let refused = commit_album_move(root, &from, &to, None).unwrap_err();

    // The rewrite, the selection and the journal row live in one
    // transaction: a failure anywhere leaves everything as it was.
    assert!(refused.to_string().contains("disk full"), "{refused:#}");
    assert_eq!((relatives(&library), source_epoch(&library.open())), before);
    assert_eq!(
        load_album_selections(root).unwrap()[&root.join("trips")][0].name,
        "picks"
    );
    assert_eq!(pending_album_moves(root).unwrap().len(), 1);

    commit_album_move(root, &from, &to, None).unwrap();
    assert_eq!(relatives(&library), vec![path("archive/trips/a.jpg")]);
}

#[test]
fn a_commit_without_a_catalog_does_not_create_one() {
    let root = tempfile::tempdir().unwrap();

    let refused =
        commit_album_move(root.path(), &path("trips"), &path("archive/trips"), None).unwrap_err();

    assert!(
        refused.to_string().contains("no album move is journaled"),
        "{refused:#}"
    );
    assert!(!catalog_path(root.path()).exists());
    assert!(!is_journaled(root.path(), &path("trips")).unwrap());
}

#[test]
fn only_a_path_that_is_not_there_counts_as_absent() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("a.jpg");
    fs::write(&file, b"photo").unwrap();

    // Whatever the platform reports for "nothing here": a missing name, a
    // name below a missing folder, a name below a file.
    assert!(absent(&temp.path().join("missing")));
    assert!(absent(&temp.path().join("missing").join("a.jpg")));
    assert!(absent(&file.join("a.jpg")));
    assert!(absent(&file.join("missing")));
    // What is there, is there.
    assert!(!absent(temp.path()));
    assert!(!absent(&file));
}

#[test]
fn commit_reports_catalog_progress() {
    use crate::album_move::AlbumJobProgress;
    use std::sync::atomic::Ordering;

    let library = Library::new();
    let root = library.root();
    seed_analyzed_asset(&library.open(), 1, "trips/a.jpg");
    seed_analyzed_asset(&library.open(), 2, "trips/b.jpg");
    seed_analyzed_asset(&library.open(), 3, "trips/c.jpg");
    let from = path("trips");
    let to = path("archive/trips");
    begin_album_move(root, &from, &to).unwrap();

    let progress = AlbumJobProgress::default();
    let rewrite = commit_album_move(root, &from, &to, Some(&progress)).unwrap();
    assert_eq!(rewrite.assets, 3);

    // The rewrite ran through the catalog phase and counted every entry.
    assert_eq!(
        progress.phase.load(Ordering::Acquire),
        crate::album_move::JOB_PHASE_CATALOG
    );
    assert_eq!(progress.total.load(Ordering::Acquire), 3);
    assert_eq!(progress.done.load(Ordering::Acquire), 3);
}
