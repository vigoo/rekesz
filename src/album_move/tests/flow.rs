//! The move itself, end to end on a real temporary library: every way it
//! can be refused, and every way it can fail once started.

use std::{
    cell::{Cell, RefCell},
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use rusqlite::{Connection, params};
use test_r::test;

use super::{FakeEffects, asset_paths, folder, photo, seed_asset};
use crate::{
    album_move::{
        self, IN_USE_RETRY_STEP, MoveEffects, MoveOutcome, MoveProblem, inspect, inspect_rename,
        perform, rename_reporting, rename_reporting_with,
    },
    catalog::{self, encode_relative_path, scope_key},
};

fn move_with(
    root: &Path,
    album: &Path,
    new_parent: &Path,
    effects: &dyn MoveEffects,
) -> Result<MoveOutcome, MoveProblem> {
    album_move::perform_with(root, album, new_parent, effects)
}

fn move_album(root: &Path, album: &Path, new_parent: &Path) -> Result<MoveOutcome, MoveProblem> {
    perform(root, album, new_parent)
}

/// The sources of the journal rows still waiting.
fn journal(root: &Path) -> Vec<PathBuf> {
    catalog::album_move::pending_album_moves(root)
        .unwrap()
        .into_iter()
        .map(|pending| pending.from)
        .collect()
}

/// A library whose "trips" album is analyzed, and a photo to show for it.
fn library() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    catalog::initialize_test_catalog(&root).unwrap();
    let trips = folder(&root, "trips");
    photo(&trips, "a.jpg");
    let archive = folder(&root, "archive");
    seed_asset(&root, 1, "trips/a.jpg");
    (temp, root, trips, archive)
}

#[test]
fn perform_moves_the_folder_and_makes_the_catalog_follow() {
    let (_temp, root, trips, archive) = library();

    let outcome = move_album(&root, &trips, &archive).unwrap();

    assert_eq!(outcome.from, PathBuf::from("trips"));
    assert_eq!(outcome.to, PathBuf::from("archive/trips"));
    assert_eq!(outcome.rewrite.assets, 1);
    assert!(outcome.also_moved.is_empty());
    assert!(!trips.exists());
    assert!(archive.join("trips/a.jpg").is_file());
    // The album lands inside the new parent; an empty parent used to be
    // renamed over, which would have swallowed it.
    assert!(archive.is_dir(), "the destination parent must survive");
    assert_eq!(
        asset_paths(&root),
        vec![(1, PathBuf::from("archive/trips/a.jpg"))]
    );
    assert!(journal(&root).is_empty());
}

#[test]
fn perform_works_on_a_library_that_has_no_catalog_yet() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let trips = folder(root, "trips");
    photo(&trips, "a.jpg");
    let archive = folder(root, "archive");

    let outcome = move_album(root, &trips, &archive).unwrap();

    assert_eq!(outcome.to, PathBuf::from("archive/trips"));
    assert!(archive.join("trips/a.jpg").is_file());
    // The journal needed a catalog; it got one, with nothing left in it.
    assert!(catalog::catalog_path(root).is_file());
    assert!(journal(root).is_empty());
}

#[test]
fn perform_waits_for_a_folder_another_program_has_open() {
    let (_temp, root, trips, archive) = library();
    let effects = FakeEffects::sharing_violations(&root, 2, Duration::from_secs(1));

    let outcome = move_with(&root, &trips, &archive, effects.as_ref()).unwrap();

    assert_eq!(outcome.to, PathBuf::from("archive/trips"));
    assert_eq!(effects.renames.borrow().len(), 3);
    assert_eq!(effects.total_wait(), 2 * IN_USE_RETRY_STEP);
    assert!(archive.join("trips/a.jpg").is_file());
}

#[test]
fn perform_gives_up_when_the_folder_stays_in_use_and_changes_nothing() {
    let (_temp, root, trips, archive) = library();

    // Bounded: the last step is what is left of the budget.
    let budget = IN_USE_RETRY_STEP + Duration::from_millis(50);
    let effects = FakeEffects::sharing_violations(&root, 64, budget);
    assert_eq!(
        move_with(&root, &trips, &archive, effects.as_ref()).unwrap_err(),
        MoveProblem::InUse
    );
    assert_eq!(effects.total_wait(), budget);

    // No budget at all: one attempt, no waiting.
    let effects = FakeEffects::sharing_violations(&root, 64, Duration::ZERO);
    assert_eq!(
        move_with(&root, &trips, &archive, effects.as_ref()).unwrap_err(),
        MoveProblem::InUse
    );
    assert_eq!(effects.renames.borrow().len(), 1);
    assert_eq!(effects.total_wait(), Duration::ZERO);

    assert!(trips.join("a.jpg").is_file());
    assert!(!archive.join("trips").exists());
    assert_eq!(asset_paths(&root), vec![(1, PathBuf::from("trips/a.jpg"))]);
    assert!(journal(&root).is_empty());
}

#[test]
fn perform_refuses_a_cross_disk_move_without_touching_anything() {
    let (_temp, root, trips, archive) = library();
    let effects = Rc::new(FakeEffects {
        // Reported before anything is renamed, on every platform.
        failures: RefCell::new(
            std::iter::once(io::Error::from(io::ErrorKind::CrossesDevices)).collect(),
        ),
        ..FakeEffects::new(&root)
    });

    let problem = move_with(&root, &trips, &archive, effects.as_ref()).unwrap_err();

    assert_eq!(problem, MoveProblem::CrossesDevices);
    assert!(trips.join("a.jpg").is_file());
    assert_eq!(effects.total_wait(), Duration::ZERO);
    assert!(journal(&root).is_empty());
}

#[test]
fn perform_trusts_the_disk_over_a_rename_error() {
    let (_temp, root, trips, archive) = library();
    // A network filesystem can report an error for a rename that happened.
    let effects = FakeEffects {
        lie_after_rename: true,
        ..FakeEffects::new(&root)
    };

    let outcome = move_with(&root, &trips, &archive, &effects).unwrap();

    assert_eq!(outcome.to, PathBuf::from("archive/trips"));
    assert_eq!(effects.renames.borrow().len(), 1);
    assert!(archive.join("trips/a.jpg").is_file());
    assert_eq!(
        asset_paths(&root),
        vec![(1, PathBuf::from("archive/trips/a.jpg"))]
    );
    assert!(journal(&root).is_empty());
}

#[test]
fn perform_puts_the_folder_back_when_the_catalog_cannot_follow() {
    let (_temp, root, trips, archive) = library();
    let effects = FakeEffects {
        commit_failures: Cell::new(usize::MAX),
        ..FakeEffects::new(&root)
    };

    let problem = move_with(&root, &trips, &archive, &effects).unwrap_err();

    assert_eq!(problem, MoveProblem::Catalog("catalog busy".to_owned()));
    // Retried exactly once before the folder goes back.
    assert_eq!(effects.commits.get(), 2);
    assert_eq!(
        effects.renames.borrow().as_slice(),
        [
            (trips.clone(), archive.join("trips")),
            (archive.join("trips"), trips.clone()),
        ]
    );
    assert!(trips.join("a.jpg").is_file());
    assert!(!archive.join("trips").exists());
    assert!(journal(&root).is_empty());
}

#[test]
fn perform_retries_the_catalog_commit_before_putting_the_folder_back() {
    let (_temp, root, trips, archive) = library();
    let effects = FakeEffects {
        commit_failures: Cell::new(1),
        ..FakeEffects::new(&root)
    };

    let outcome = move_with(&root, &trips, &archive, &effects).unwrap();

    // A passing hiccup costs a pause, not a move that is undone.
    assert_eq!(outcome.to, PathBuf::from("archive/trips"));
    assert_eq!(effects.commits.get(), 2);
    assert_eq!(effects.renames.borrow().len(), 1);
    assert_eq!(effects.total_wait(), IN_USE_RETRY_STEP);
    assert!(archive.join("trips/a.jpg").is_file());
}

#[test]
fn a_commit_that_took_effect_but_reported_failure_is_kept() {
    let (_temp, root, trips, archive) = library();
    let effects = FakeEffects {
        lie_after_commit: true,
        ..FakeEffects::new(&root)
    };

    let outcome = move_with(&root, &trips, &archive, &effects).unwrap();

    // Putting the folder back would have split it from the catalog.
    assert_eq!(outcome.to, PathBuf::from("archive/trips"));
    assert_eq!(effects.commits.get(), 2);
    assert_eq!(effects.renames.borrow().len(), 1);
    assert!(archive.join("trips/a.jpg").is_file());
    assert_eq!(
        asset_paths(&root),
        vec![(1, PathBuf::from("archive/trips/a.jpg"))]
    );
    assert!(journal(&root).is_empty());
}

#[test]
fn a_put_back_that_took_effect_but_reported_failure_is_believed() {
    let (_temp, root, trips, archive) = library();
    let effects = FakeEffects {
        commit_failures: Cell::new(usize::MAX),
        lie_on_rollback: true,
        ..FakeEffects::new(&root)
    };

    let problem = move_with(&root, &trips, &archive, &effects).unwrap_err();

    // The disk says the folder is back, so this is an ordinary refusal.
    assert_eq!(problem, MoveProblem::Catalog("catalog busy".to_owned()));
    assert!(trips.join("a.jpg").is_file());
    assert!(!archive.join("trips").exists());
    assert!(journal(&root).is_empty());
}

#[test]
fn perform_keeps_the_journal_when_the_folder_cannot_be_put_back() {
    let (_temp, root, trips, archive) = library();
    let effects = FakeEffects {
        commit_failures: Cell::new(usize::MAX),
        fail_rollback: true,
        ..FakeEffects::new(&root)
    };

    let problem = move_with(&root, &trips, &archive, &effects).unwrap_err();

    assert_eq!(
        problem,
        MoveProblem::CatalogPending("catalog busy".to_owned())
    );
    assert!(archive.join("trips/a.jpg").is_file());
    // The next start, or the next move, finishes what this run could not.
    assert_eq!(journal(&root), vec![PathBuf::from("trips")]);
    let recovery = catalog::album_move::recover_album_moves(&root).unwrap();
    assert!(matches!(
        recovery.committed[..],
        [(_, album_move::AlbumMoveRewrite { assets: 1, .. })]
    ));
    assert_eq!(
        asset_paths(&root),
        vec![(1, PathBuf::from("archive/trips/a.jpg"))]
    );
}

#[test]
fn perform_refuses_before_creating_a_catalog() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let archive = folder(root, "archive");
    let missing = root.join("missing");

    assert_eq!(
        move_album(root, &missing, &archive).unwrap_err(),
        MoveProblem::NotAnAlbum
    );
    assert!(!catalog::catalog_path(root).exists());
}

#[test]
fn perform_refuses_a_destination_whose_records_outlived_their_folder() {
    let (_temp, root, trips, _archive) = library();
    // The mount point of a disk that is not connected: an empty folder, so
    // only the catalog knows the path below it is taken.
    let external = folder(&root, "external");
    seed_asset(&root, 9, "external/trips/old.jpg");

    assert_eq!(
        inspect(&root, &trips, &external).unwrap_err(),
        MoveProblem::DestinationOccupied(1)
    );
    assert_eq!(
        move_album(&root, &trips, &external).unwrap_err(),
        MoveProblem::DestinationOccupied(1)
    );
    // Nothing was renamed, journaled, or removed.
    assert!(trips.join("a.jpg").is_file());
    assert!(!external.join("trips").exists());
    assert!(journal(&root).is_empty());
    assert_eq!(
        asset_paths(&root),
        vec![
            (1, PathBuf::from("trips/a.jpg")),
            (9, PathBuf::from("external/trips/old.jpg"))
        ]
    );
}

#[test]
fn a_move_finishes_an_interrupted_move_of_the_same_album_first() {
    let (_temp, root, trips, archive) = library();
    let elsewhere = folder(&root, "elsewhere");
    catalog::album_move::begin_album_move(&root, Path::new("trips"), Path::new("archive/trips"))
        .unwrap();
    // The earlier run died after the rename and before the catalog commit.
    fs::rename(&trips, archive.join("trips")).unwrap();

    // Moving the album on from where it is now must not strand its records
    // at the original path.
    let outcome = move_album(&root, &archive.join("trips"), &elsewhere).unwrap();

    assert_eq!(outcome.from, PathBuf::from("archive/trips"));
    assert_eq!(outcome.to, PathBuf::from("elsewhere/trips"));
    // The browser is told, so it can move that album's tree nodes too.
    assert_eq!(
        outcome.also_moved,
        vec![(PathBuf::from("trips"), PathBuf::from("archive/trips"))]
    );
    assert_eq!(
        asset_paths(&root),
        vec![(1, PathBuf::from("elsewhere/trips/a.jpg"))]
    );
    assert!(journal(&root).is_empty());
}

/// A library whose "trips" album sits at `archive/trips` while the catalog
/// still lists it under `trips`, with a row the commit refuses to move.
fn unresolved_library() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (temp, root, trips, archive) = library();
    let elsewhere = folder(&root, "elsewhere");
    let _ = elsewhere;
    // Scope says "inside trips", path does not: the commit refuses to guess.
    Connection::open(catalog::catalog_path(&root))
        .unwrap()
        .execute(
            "INSERT INTO assets(id, relative_path, scope_key) VALUES(3, ?1, ?2)",
            params![
                encode_relative_path(Path::new("stray/x.jpg")).unwrap(),
                scope_key(Path::new("trips/x.jpg")).unwrap()
            ],
        )
        .unwrap();
    catalog::album_move::begin_album_move(&root, Path::new("trips"), Path::new("archive/trips"))
        .unwrap();
    fs::rename(&trips, archive.join("trips")).unwrap();
    let stuck = archive.join("trips");
    (temp, root, stuck)
}

/// How the unfinished move of "trips" is named, with the platform's separator.
fn unfinished() -> String {
    catalog::album_move::PendingAlbumMove {
        from: PathBuf::from("trips"),
        to: Path::new("archive").join("trips"),
    }
    .describe()
}

#[test]
fn a_move_waits_for_an_unfinished_move_of_its_own_album() {
    let (_temp, root, stuck) = unresolved_library();
    let elsewhere = folder(&root, "elsewhere");

    assert_eq!(
        move_album(&root, &stuck, &elsewhere).unwrap_err(),
        MoveProblem::UnfinishedMove(unfinished())
    );
    assert!(stuck.join("a.jpg").is_file());
    assert!(!elsewhere.join("trips").exists());
    assert_eq!(journal(&root), vec![PathBuf::from("trips")]);
}

#[test]
fn a_move_into_either_place_of_an_unfinished_move_waits_too() {
    let (_temp, root, stuck) = unresolved_library();
    let other = folder(&root, "other");
    photo(&other, "b.jpg");
    // Something else now sits where the stuck album's records still are.
    let old_place = folder(&root, "trips");

    assert_eq!(
        move_album(&root, &other, &old_place).unwrap_err(),
        MoveProblem::UnfinishedMove(unfinished())
    );
    assert_eq!(
        move_album(&root, &other, &stuck).unwrap_err(),
        MoveProblem::UnfinishedMove(unfinished())
    );
    assert!(other.join("b.jpg").is_file());
}

#[test]
fn an_unfinished_move_elsewhere_does_not_block_other_albums() {
    let (_temp, root, _stuck) = unresolved_library();
    let elsewhere = folder(&root, "elsewhere");
    let other = folder(&root, "other");
    photo(&other, "b.jpg");
    seed_asset(&root, 2, "other/b.jpg");

    let outcome = move_album(&root, &other, &elsewhere).unwrap();

    assert_eq!(outcome.to, PathBuf::from("elsewhere/other"));
    assert!(outcome.also_moved.is_empty());
    assert_eq!(
        asset_paths(&root),
        vec![
            (1, PathBuf::from("trips/a.jpg")),
            (2, PathBuf::from("elsewhere/other/b.jpg")),
            (3, PathBuf::from("stray/x.jpg"))
        ]
    );
    // The stuck move is still waiting.
    assert_eq!(journal(&root), vec![PathBuf::from("trips")]);
}

#[test]
fn an_ancestor_of_an_unfinished_album_can_still_be_moved() {
    let (_temp, root, stuck) = unresolved_library();
    let elsewhere = folder(&root, "elsewhere");

    let outcome = move_album(&root, &root.join("archive"), &elsewhere).unwrap();

    assert_eq!(outcome.to, PathBuf::from("elsewhere/archive"));
    let moved = elsewhere.join("archive/trips");
    assert!(moved.join("a.jpg").is_file());
    assert!(!stuck.exists());
    // The journal row followed the folder, so the album is still findable.
    assert_eq!(
        pending(&root),
        vec![path_pair("trips", "elsewhere/archive/trips")]
    );
    Connection::open(catalog::catalog_path(&root))
        .unwrap()
        .execute("DELETE FROM assets WHERE id = 3", [])
        .unwrap();
    let recovery = catalog::album_move::recover_album_moves(&root).unwrap();
    assert!(recovery.unresolved.is_empty(), "{recovery:?}");
    assert_eq!(
        asset_paths(&root),
        vec![(1, PathBuf::from("elsewhere/archive/trips/a.jpg"))]
    );
}

fn pending(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    catalog::album_move::pending_album_moves(root)
        .unwrap()
        .into_iter()
        .map(|pending| (pending.from, pending.to))
        .collect()
}

fn path_pair(from: &str, to: &str) -> (PathBuf, PathBuf) {
    (PathBuf::from(from), PathBuf::from(to))
}

// APFS (macOS) enforces UTF-8 filenames at the syscall level, so a
// non-UTF-8 album can only exist on Linux filesystems.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_album_names_are_kept_as_they_are() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    catalog::initialize_test_catalog(root).unwrap();
    // "réunion" in Latin-1: not valid UTF-8.
    let name = OsStr::from_bytes(b"r\xE9union");
    let album = root.join(name);
    fs::create_dir_all(&album).unwrap();
    photo(&album, "a.jpg");
    let relative = PathBuf::from(name).join("a.jpg");
    Connection::open(catalog::catalog_path(root))
        .unwrap()
        .execute(
            "INSERT INTO assets(id, relative_path, scope_key) VALUES(1, ?1, ?2)",
            params![
                encode_relative_path(&relative).unwrap(),
                scope_key(&relative).unwrap()
            ],
        )
        .unwrap();
    let archive = folder(root, "archive");

    let outcome = move_album(root, &album, &archive).unwrap();

    // Renaming to a lossy copy of the name would lose the original for good.
    assert_eq!(outcome.to, PathBuf::from("archive").join(name));
    assert!(archive.join(name).join("a.jpg").is_file());
    assert!(!album.exists());
    assert_eq!(
        asset_paths(root),
        vec![(1, PathBuf::from("archive").join(&relative))]
    );
}

fn rename_to(root: &Path, album: &Path, new_name: &str) -> Result<MoveOutcome, MoveProblem> {
    rename_reporting(root, album, new_name, &mut Vec::new(), None)
}

fn library_with_album(relative: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    catalog::initialize_test_catalog(&root).unwrap();
    let album = folder(&root, relative);
    photo(&album, "a.jpg");
    seed_asset(&root, 1, &format!("{relative}/a.jpg"));
    (temp, root, album)
}

#[test]
fn rename_refuses_every_unusable_name() {
    let (_temp, root, album) = library_with_album("trips");
    let italy = folder(&root, "trips/italy");
    photo(&italy, "b.jpg");
    let sibling = folder(&root, "archive");

    for name in [
        "",
        "   ",
        ".",
        "..",
        "...",
        ".hidden",
        "a/b",
        "a\\b",
        "trips/italy",
        ".rekesz",
        "line\u{0007}break",
        // Windows strips a trailing dot at rename time while the catalog
        // would keep it: refused everywhere (the P0).
        "Trip 2023.",
        // Reserved device names and Windows-invalid characters: a library
        // is portable across platforms, so they are refused everywhere.
        "CON",
        "con.txt",
        "NUL",
        "a<b",
        "a:b",
    ] {
        let problem = rename_to(&root, &album, name).unwrap_err();
        assert!(
            matches!(problem, MoveProblem::InvalidName(_)),
            "{name:?} -> {problem:?}"
        );
    }

    // Its own name, and a sibling that exists (folder or file).
    assert_eq!(
        rename_to(&root, &album, "trips").unwrap_err(),
        MoveProblem::SameName
    );
    assert_eq!(
        rename_to(&root, &album, "archive").unwrap_err(),
        MoveProblem::NameTaken
    );
    fs::remove_dir(&sibling).unwrap();
    let blocker = photo(&folder(&root, "archive"), "blocked.jpg");
    assert_eq!(
        rename_to(&root, &album, "archive").unwrap_err(),
        MoveProblem::NameTaken
    );
    fs::remove_file(blocker).unwrap();
    fs::remove_dir(root.join("archive")).unwrap();

    // Nothing was renamed, journaled, or moved in the catalog.
    assert!(root.join("trips/a.jpg").is_file());
    assert_eq!(asset_paths(&root), vec![(1, PathBuf::from("trips/a.jpg"))]);
}

#[test]
fn rename_moves_the_folder_and_the_catalog_under_its_parent() {
    let (_temp, root, album) = library_with_album("trips");
    let italy = folder(&root, "trips/italy");
    photo(&italy, "b.jpg");
    seed_asset(&root, 2, "trips/italy/b.jpg");
    let other = folder(&root, "other");
    photo(&other, "c.jpg");
    seed_asset(&root, 3, "other/c.jpg");

    let outcome = rename_to(&root, &album, "2024 Trips").unwrap();

    assert_eq!(outcome.from, PathBuf::from("trips"));
    assert_eq!(outcome.to, PathBuf::from("2024 Trips"));
    assert_eq!(outcome.rewrite.assets, 2);
    assert!(outcome.also_moved.is_empty());
    assert!(!root.join("trips").exists());
    assert!(root.join("2024 Trips/a.jpg").is_file());
    assert_eq!(
        asset_paths(&root),
        vec![
            (1, PathBuf::from("2024 Trips/a.jpg")),
            (2, PathBuf::from("2024 Trips/italy/b.jpg")),
            (3, PathBuf::from("other/c.jpg")),
        ]
    );
    // Whitespace the card will trim before asking, but the engine trims
    // too — including a trailing space, which matches what Windows does at
    // rename time.
    let outcome = rename_to(&root, &root.join("2024 Trips"), "  Archive 2024  ").unwrap();
    assert_eq!(outcome.to, PathBuf::from("Archive 2024"));
    assert!(root.join("Archive 2024/a.jpg").is_file());
    let outcome = rename_to(&root, &root.join("Archive 2024"), "The trip ").unwrap();
    assert_eq!(outcome.to, PathBuf::from("The trip"));
    assert!(root.join("The trip/a.jpg").is_file());
    // Inner dots and spaces are fine; only the ends are restricted.
    let outcome = rename_to(&root, &root.join("The trip"), "Vol. 2 - the trip").unwrap();
    assert_eq!(outcome.to, PathBuf::from("Vol. 2 - the trip"));
    assert!(root.join("Vol. 2 - the trip/a.jpg").is_file());
    assert!(
        catalog::album_move::pending_album_moves(&root)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rename_finishes_an_interrupted_move_of_another_album_on_the_way() {
    let (_temp, root, album) = library_with_album("trips");
    let stuck = folder(&root, "other");
    photo(&stuck, "b.jpg");
    seed_asset(&root, 2, "other/b.jpg");
    let archive = folder(&root, "archive");
    catalog::album_move::begin_album_move(&root, Path::new("other"), Path::new("archive/other"))
        .unwrap();
    fs::rename(&stuck, archive.join("other")).unwrap();

    let outcome = rename_to(&root, &album, "2024 Trips").unwrap();

    assert_eq!(outcome.to, PathBuf::from("2024 Trips"));
    // The interrupted move was finished first, and reported so the browser
    // can follow it too.
    assert_eq!(
        outcome.also_moved,
        vec![(PathBuf::from("other"), PathBuf::from("archive/other"))]
    );
    assert_eq!(
        asset_paths(&root),
        vec![
            (1, PathBuf::from("2024 Trips/a.jpg")),
            (2, PathBuf::from("archive/other/b.jpg")),
        ]
    );
    assert!(
        catalog::album_move::pending_album_moves(&root)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rename_puts_the_name_back_when_the_catalog_cannot_follow() {
    let (_temp, root, album) = library_with_album("trips");
    let effects = FakeEffects {
        commit_failures: Cell::new(usize::MAX),
        ..FakeEffects::new(&root)
    };

    // The rename shares the move's machinery: a failing commit rolls the
    // name back and clears the journal.
    let problem =
        rename_reporting_with(&root, &album, "renamed", &effects, &mut Vec::new()).unwrap_err();
    assert_eq!(problem, MoveProblem::Catalog("catalog busy".to_owned()));
    assert!(root.join("trips/a.jpg").is_file());
    assert!(!root.join("renamed").exists());
    assert_eq!(asset_paths(&root), vec![(1, PathBuf::from("trips/a.jpg"))]);
    assert!(
        catalog::album_move::pending_album_moves(&root)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rename_of_a_moved_album_uses_the_journal_paths() {
    let (_temp, root, trips, archive) = library();
    catalog::album_move::begin_album_move(&root, Path::new("trips"), Path::new("archive/trips"))
        .unwrap();
    // The earlier run died after the rename and before the catalog commit.
    fs::rename(&trips, archive.join("trips")).unwrap();

    // Renaming the album where it is now finishes the interrupted move
    // first, then renames.
    let outcome = rename_to(&root, &archive.join("trips"), "Italy 2024").unwrap();

    assert_eq!(outcome.from, PathBuf::from("archive/trips"));
    assert_eq!(outcome.to, Path::new("archive").join("Italy 2024"));
    assert!(outcome.also_moved.len() == 1);
    assert_eq!(
        asset_paths(&root),
        vec![(1, Path::new("archive").join("Italy 2024").join("a.jpg"))]
    );
    assert!(journal(&root).is_empty());
}
