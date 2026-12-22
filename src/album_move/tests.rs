use std::{
    cell::{Cell, RefCell},
    collections::{HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
};

use rusqlite::params;
use test_r::test;

use super::*;
use crate::{
    catalog::{self, encode_relative_path, scope_key},
    discovery::RawJpegPreference,
};

#[path = "tests/flow.rs"]
mod flow;

fn folder(root: &Path, relative: &str) -> PathBuf {
    let path = root.join(relative);
    fs::create_dir_all(&path).unwrap();
    path
}

fn photo(directory: &Path, name: &str) -> PathBuf {
    let path = directory.join(name);
    fs::write(
        &path,
        b"not a real image; the format is chosen by extension",
    )
    .unwrap();
    path
}

fn seed_asset(root: &Path, id: i64, relative: &str) {
    let connection = rusqlite::Connection::open(catalog::catalog_path(root)).unwrap();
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
}

/// Every asset with its stored path, by id.
fn asset_paths(root: &Path) -> Vec<(i64, PathBuf)> {
    let connection = rusqlite::Connection::open(catalog::catalog_path(root)).unwrap();
    let mut query = connection
        .prepare("SELECT id, relative_path FROM assets ORDER BY id")
        .unwrap();
    let rows = query
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                catalog::decode_relative_path(&row.get::<_, Vec<u8>>(1)?).unwrap(),
            ))
        })
        .unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

/// The effects of a move with every failure switch off, plus counters for
/// what it was asked to do. Waits are recorded, never slept.
#[derive(Default)]
struct FakeEffects {
    /// Reported before the rename is really attempted.
    failures: RefCell<VecDeque<io::Error>>,
    /// Rename for real, then report a failure (a lost reply).
    lie_after_rename: bool,
    /// Refuse every rename after the first.
    fail_rollback: bool,
    /// Put the folder back for real, then report a failure.
    lie_on_rollback: bool,
    /// How many commits to fail with "catalog busy" before the real one.
    commit_failures: Cell<usize>,
    /// Commit for real, then report a failure.
    lie_after_commit: bool,
    root: PathBuf,
    renames: RefCell<Vec<(PathBuf, PathBuf)>>,
    commits: Cell<usize>,
    waits: RefCell<Duration>,
    budget: Duration,
}

impl FakeEffects {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            ..Self::default()
        }
    }

    fn sharing_violations(root: &Path, count: usize, budget: Duration) -> Rc<Self> {
        Rc::new(Self {
            root: root.to_path_buf(),
            failures: RefCell::new(
                (0..count)
                    .map(|_| io::Error::from_raw_os_error(32))
                    .collect(),
            ),
            budget,
            ..Self::default()
        })
    }

    fn total_wait(&self) -> Duration {
        *self.waits.borrow()
    }
}

impl MoveEffects for FakeEffects {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.renames
            .borrow_mut()
            .push((from.to_path_buf(), to.to_path_buf()));
        if let Some(error) = self.failures.borrow_mut().pop_front() {
            return Err(error);
        }
        if self.fail_rollback && self.renames.borrow().len() > 1 {
            return Err(io::Error::other("rollback refused"));
        }
        std::fs::rename(from, to)?;
        let putting_back = self.renames.borrow().len() > 1;
        if self.lie_after_rename || (putting_back && self.lie_on_rollback) {
            return Err(io::Error::other("reply lost"));
        }
        Ok(())
    }

    fn commit(
        &self,
        from: &Path,
        to: &Path,
        _progress: Option<&AlbumJobProgress>,
    ) -> Result<AlbumMoveRewrite> {
        self.commits.set(self.commits.get() + 1);
        if self.commit_failures.get() > 0 {
            self.commit_failures.set(self.commit_failures.get() - 1);
            return Err(anyhow::anyhow!("catalog busy"));
        }
        let rewrite = catalog::album_move::commit_album_move(&self.root, from, to, None)?;
        if self.lie_after_commit {
            return Err(anyhow::anyhow!("reply lost"));
        }
        Ok(rewrite)
    }

    fn in_use_budget(&self) -> Duration {
        self.budget
    }

    fn wait(&self, duration: Duration) {
        *self.waits.borrow_mut() += duration;
    }
}

#[test]
fn check_refuses_every_impossible_move() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = root.path();
    let trips = folder(root, "trips");
    let italy = folder(root, "trips/italy");
    let archive = folder(root, "archive");
    let taken = folder(root, "archive/trips");
    let not_a_folder = photo(root, "not-a-folder.jpg");
    let catalog_folder = folder(root, ".rekesz");
    let missing = root.join("missing");

    for (album, new_parent, problem) in [
        // The library root, a file, the catalog folder, a folder outside
        // the library.
        (root, archive.as_path(), MoveProblem::NotAnAlbum),
        (
            not_a_folder.as_path(),
            archive.as_path(),
            MoveProblem::NotAnAlbum,
        ),
        (
            catalog_folder.as_path(),
            archive.as_path(),
            MoveProblem::NotAnAlbum,
        ),
        (outside.path(), archive.as_path(), MoveProblem::NotAnAlbum),
        (outside.path(), outside.path(), MoveProblem::NotAnAlbum),
        // A destination that is not a folder in the library.
        (
            trips.as_path(),
            missing.as_path(),
            MoveProblem::DestinationNotAFolder,
        ),
        (
            trips.as_path(),
            not_a_folder.as_path(),
            MoveProblem::DestinationNotAFolder,
        ),
        (
            trips.as_path(),
            catalog_folder.as_path(),
            MoveProblem::DestinationNotAFolder,
        ),
        (
            trips.as_path(),
            outside.path(),
            MoveProblem::DestinationNotAFolder,
        ),
        // No-ops and cycles.
        (italy.as_path(), trips.as_path(), MoveProblem::AlreadyThere),
        (trips.as_path(), root, MoveProblem::AlreadyThere),
        (trips.as_path(), trips.as_path(), MoveProblem::InsideItself),
        (trips.as_path(), italy.as_path(), MoveProblem::InsideItself),
        // Something with the album's name already lives there.
        (trips.as_path(), archive.as_path(), MoveProblem::NameTaken),
    ] {
        assert_eq!(
            check(root, album, new_parent).unwrap_err(),
            problem,
            "{} into {}",
            album.display(),
            new_parent.display()
        );
    }

    // A file with the album's name blocks the move just like a folder.
    fs::remove_dir(&taken).unwrap();
    let blocker = photo(&archive, "trips");
    assert_eq!(
        check(root, &trips, &archive).unwrap_err(),
        MoveProblem::NameTaken
    );
    fs::remove_file(blocker).unwrap();
    // Into a folder, and up to the library root.
    assert_eq!(check(root, &trips, &archive), Ok(()));
    assert_eq!(check(root, &italy, root), Ok(()));
}

#[cfg(unix)]
#[test]
fn check_refuses_a_shortcut_to_a_folder_elsewhere() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let trips = folder(root, "trips");
    let elsewhere = folder(root, "elsewhere");
    std::os::unix::fs::symlink(&elsewhere, root.join("shortcut")).unwrap();
    let shortcut = root.join("shortcut");
    // It looks like a folder inside the library, but moving into it would
    // put the album on disk where the catalog does not look.
    assert!(shortcut.is_dir());

    assert_eq!(
        check(root, &trips, &shortcut).unwrap_err(),
        MoveProblem::DestinationNotAFolder
    );
    assert_eq!(
        check(root, &shortcut, &trips).unwrap_err(),
        MoveProblem::NotAnAlbum
    );
}

#[test]
fn scan_album_contents_counts_what_the_grid_would_show() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let trips = folder(root, "trips");
    photo(&trips, "a.CR3");
    photo(&trips, "a.jpg");
    photo(&trips, "b.jpg");
    let italy = folder(root, "trips/italy");
    photo(&italy, "c.png");
    photo(&trips, "notes.txt");
    // Never part of an album: the catalog folder, hidden subtrees, links.
    let catalog_folder = folder(root, "trips/.rekesz");
    photo(&catalog_folder, "catalog.jpg");
    let private = folder(root, "trips/private");
    photo(&private, "d.jpg");
    #[cfg(unix)]
    {
        let elsewhere = folder(root, "elsewhere");
        photo(&elsewhere, "e.jpg");
        std::os::unix::fs::symlink(&elsewhere, trips.join("link-to-elsewhere")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("e.jpg"), trips.join("link-to-photo.jpg"))
            .unwrap();
    }
    let hidden = HashSet::from([private]);

    // The grid shows a RAW/JPEG pair as one photo.
    assert_eq!(
        scan_album_contents(&trips, RawJpegPreference::Raw, &hidden),
        AlbumContents {
            photos: 3,
            subfolders: 1,
            unreadable: 0,
        }
    );
    // A hidden folder is part of the album again once it is shown.
    assert_eq!(
        scan_album_contents(&trips, RawJpegPreference::Raw, &HashSet::new()),
        AlbumContents {
            photos: 4,
            subfolders: 2,
            unreadable: 0,
        }
    );
}

#[cfg(unix)]
#[test]
fn scan_album_contents_reports_a_folder_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let trips = folder(root, "trips");
    photo(&trips, "a.jpg");
    let locked = folder(root, "trips/locked");
    photo(&locked, "b.jpg");
    let before = fs::metadata(&locked).unwrap().permissions();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let contents = scan_album_contents(&trips, RawJpegPreference::Raw, &HashSet::new());
    fs::set_permissions(&locked, before).unwrap();
    // Root bypasses file permissions; the case cannot be set up there.
    if contents.unreadable == 0 {
        eprintln!("scan_album_contents_reports_a_folder_it_cannot_read: skipped (running as root)");
        return;
    }

    // The count is a lower bound, and the move is not the thing that fails.
    assert_eq!(
        contents,
        AlbumContents {
            photos: 1,
            subfolders: 1,
            unreadable: 1,
        }
    );
}

#[test]
fn summary_says_exactly_what_moves() {
    let contents = |photos, subfolders, unreadable| AlbumContents {
        photos,
        subfolders,
        unreadable,
    };
    assert_eq!(contents(0, 0, 0).summary(), "Empty folder");
    assert_eq!(contents(1, 0, 0).summary(), "1 photo · 0 subfolders");
    assert_eq!(contents(0, 1, 0).summary(), "0 photos · 1 subfolder");
    assert_eq!(contents(120, 4, 0).summary(), "120 photos · 4 subfolders");
    assert_eq!(contents(120, 4, 2).summary(), "120+ photos · 4+ subfolders");
}

#[test]
fn messages_name_the_place_each_refusal_is_about() {
    let into = MoveDestination {
        parent: "2024",
        album_path: "2024/Italy",
    };
    let message = |problem: MoveProblem| problem.message("Italy", into);
    // About the folder the album goes into.
    assert_eq!(
        message(MoveProblem::NameTaken),
        "A folder named “Italy” already exists in “2024”."
    );
    assert_eq!(
        message(MoveProblem::AlreadyThere),
        "“Italy” is already in “2024”."
    );
    assert_eq!(
        message(MoveProblem::DestinationNotAFolder),
        "“2024” is not a folder in the library."
    );
    assert_eq!(
        message(MoveProblem::InsideItself),
        "“Italy” can't be moved into itself or one of its subfolders."
    );
    // Rename-specific refusals speak of names, not places.
    assert_eq!(
        message(MoveProblem::SameName),
        "“Italy” already has this name."
    );
    let invalid = message(MoveProblem::InvalidName("..".to_owned()));
    assert!(invalid.contains("“..”"), "{invalid}");
    assert!(invalid.contains("not a usable folder name"), "{invalid}");
    assert!(
        message(MoveProblem::Io("denied".to_owned())).contains("renamed or moved"),
        "the shared failure wording covers renames"
    );
    // About the place the album itself would have taken.
    let occupied = message(MoveProblem::DestinationOccupied(3));
    assert!(
        occupied.starts_with("The catalog still lists 3 photos at “2024/Italy”, but"),
        "{occupied}"
    );
    assert!(
        message(MoveProblem::DestinationOccupied(1))
            .starts_with("The catalog still lists 1 photo at “2024/Italy”, but")
    );
    // About the move that has to be finished first, by name.
    let unfinished = message(MoveProblem::UnfinishedMove(
        "“trips” to “archive/trips”".to_owned(),
    ));
    assert!(
        unfinished.starts_with(
            "An earlier move of “trips” to “archive/trips” could not be finished, so “Italy” can't be moved until it is."
        ),
        "{unfinished}"
    );

    let at_root = MoveDestination {
        parent: "the library root",
        album_path: "Italy",
    };
    // The library root is a description, not a name: no quotes around it.
    assert_eq!(
        MoveProblem::CrossesDevices.message("Italy", at_root),
        "“Italy” and the library root are on different disks. Moving between disks isn't supported yet."
    );
    assert_eq!(
        MoveProblem::AlreadyThere.message("Italy", at_root),
        "“Italy” is already in the library root."
    );
    assert_eq!(
        MoveProblem::NameTaken.message("Italy", at_root),
        "A folder named “Italy” already exists in the library root."
    );

    // Failures state what happened to the folder.
    // Verb-neutral: the same machinery also renames.
    assert!(
        MoveProblem::Catalog("disk full".to_owned())
            .message("Italy", into)
            .starts_with("The folder was not changed: the catalog could not be updated. disk full")
    );
    let pending = MoveProblem::CatalogPending("x".to_owned()).message("Italy", into);
    assert!(
        pending.starts_with("“Italy” was renamed or moved,"),
        "{pending}"
    );
    assert!(pending.contains("could not be put back"), "{pending}");
}

#[test]
fn create_folder_creates_inside_root_and_subfolder_and_validates_names() {
    let library = tempfile::tempdir().unwrap();
    let root = library.path();
    let y2026 = folder(root, "2026");

    // Creating under a subfolder trims whitespace and supports Unicode.
    let created = create_folder(root, &y2026, "  Lengyel túra  ").unwrap();
    assert_eq!(created, y2026.join("Lengyel túra"));
    assert!(created.is_dir());

    // Creating directly under the library root is allowed.
    let top = create_folder(root, root, "Archive").unwrap();
    assert_eq!(top, root.join("Archive"));
    assert!(top.is_dir());

    // Duplicate name is refused.
    assert_eq!(
        create_folder(root, &y2026, "Lengyel túra"),
        Err(MoveProblem::NameTaken)
    );
    assert_eq!(
        check_new_folder_name(root, &y2026, "Lengyel túra"),
        Err(MoveProblem::NameTaken)
    );

    // Invalid names are refused.
    for bad in ["", "   ", ".hidden", "foo.", "a/b", "a\\b", "CON", "a:b"] {
        assert!(
            matches!(
                create_folder(root, &y2026, bad),
                Err(MoveProblem::InvalidName(_))
            ),
            "expected InvalidName for {bad:?}"
        );
    }

    // Parent outside the library is refused.
    let outside = tempfile::tempdir().unwrap();
    assert_eq!(
        create_folder(root, outside.path(), "Trips"),
        Err(MoveProblem::DestinationNotAFolder)
    );
}
