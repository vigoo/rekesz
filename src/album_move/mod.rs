//! Moving album folders inside the library (album-move-plan.md).
//!
//! The engine is the only code that renames a library folder. It validates
//! a request twice — once for the UI, once immediately before acting — and
//! orders the durable steps so the filesystem and the catalog never
//! disagree silently:
//!
//! 1. journal the move in the catalog (`begin_album_move`), which refuses a
//!    destination that still has records,
//! 2. rename the folder, retried while another program holds a file open,
//! 3. rewrite the catalog paths in one transaction (`commit_album_move`).
//!
//! If step 2 fails nothing has changed. If step 3 fails the folder is renamed
//! back. If the process dies in between, the journal row makes the next start
//! — or the next move — finish it. Nothing here deletes catalog data.

use std::{
    collections::HashSet,
    ffi::OsStr,
    io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU8, AtomicUsize, Ordering},
    time::Duration,
};

use anyhow::Result;

use crate::{
    catalog::{
        self, CATALOG_DIR,
        album_move::{AlbumMoveRewrite, BeginAlbumMove},
    },
    discovery::{self, RawJpegPreference},
    trace,
};

/// Progress of a running move or rename, shared with the UI through an
/// `Arc`. Phase 1 = renaming the folder on disk (fast); phase 2 = rewriting
/// the catalog, where `done`/`total` count the entries moved so far.
#[derive(Default)]
pub struct AlbumJobProgress {
    pub phase: AtomicU8,
    pub done: AtomicUsize,
    pub total: AtomicUsize,
}

pub const JOB_PHASE_RENAME: u8 = 1;
pub const JOB_PHASE_CATALOG: u8 = 2;

/// How long a rename is retried while another program holds a file in the
/// album open. Windows reports that as a sharing violation; the decoders in
/// this process are short-lived, so waiting beats failing.
const IN_USE_BUDGET: Duration = Duration::from_secs(5);
const IN_USE_RETRY_STEP: Duration = Duration::from_millis(250);

/// What an album contains, counted from disk for the confirmation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AlbumContents {
    /// Photos the grid would show: supported image files at any depth, a
    /// RAW/JPEG pair counted once.
    pub photos: u64,
    /// Folders at any depth, not counting the album itself or hidden ones.
    pub subfolders: u64,
    /// Folders that could not be listed. While this is not zero the other
    /// two counts are lower bounds.
    pub unreadable: u64,
}

impl AlbumContents {
    /// "123 photos · 4 subfolders", marked as a lower bound where folders
    /// could not be read.
    pub fn summary(&self) -> String {
        if self.photos == 0 && self.subfolders == 0 && self.unreadable == 0 {
            return "Empty folder".to_owned();
        }
        let plus = if self.unreadable == 0 { "" } else { "+" };
        format!(
            "{}{plus} {} · {}{plus} {}",
            self.photos,
            plural(self.photos, "photo"),
            self.subfolders,
            plural(self.subfolders, "subfolder")
        )
    }
}

fn plural(count: u64, noun: &str) -> String {
    if count == 1 {
        noun.to_owned()
    } else {
        format!("{noun}s")
    }
}

/// How messages name the library root. It is a description, not a name,
/// so it is not quoted like a folder's name is.
pub const LIBRARY_ROOT_LABEL: &str = "the library root";

/// A folder's name in the corner quotes messages use.
fn quoted(place: &str) -> String {
    if place == LIBRARY_ROOT_LABEL {
        place.to_owned()
    } else {
        format!("“{place}”")
    }
}

/// Where a refused move was headed, for its message. Some refusals are
/// about the folder the album goes into, others about the place the album
/// itself would have taken.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MoveDestination<'a> {
    /// The new parent, relative to the library ("the library root" at top).
    pub parent: &'a str,
    /// The album's path under that parent.
    pub album_path: &'a str,
}

/// Why a move cannot happen, or did not happen. One type for refusals
/// before anything changed and for failures after, each with a message that
/// says exactly what state things are in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MoveProblem {
    /// The album is the library root, the catalog folder, a shortcut, or
    /// not a folder inside the library.
    NotAnAlbum,
    /// The new parent is not the library root or a real folder inside it.
    DestinationNotAFolder,
    AlreadyThere,
    InsideItself,
    /// A rename asked for the name the album already has.
    SameName,
    /// A rename asked for a name a folder cannot have, with the typed text.
    InvalidName(String),
    NameTaken,
    /// The catalog still lists this many photos below the destination
    /// although no folder is there.
    DestinationOccupied(usize),
    /// An interrupted move, described by the string, overlaps this one.
    UnfinishedMove(String),
    CrossesDevices,
    InUse,
    /// The catalog could not be updated; the folder is back where it was.
    Catalog(String),
    /// The folder moved but the catalog could not be updated and the folder
    /// could not be put back. The journal row is what repairs it.
    CatalogPending(String),
    Io(String),
}

impl MoveProblem {
    /// The sentence for the error card or the disabled-button hint. `album`
    /// is the folder's name.
    pub fn message(&self, album: &str, destination: MoveDestination<'_>) -> String {
        let MoveDestination { parent, album_path } = destination;
        match self {
            Self::NotAnAlbum => format!("“{album}” is not a folder in the library."),
            Self::DestinationNotAFolder => {
                format!("{} is not a folder in the library.", quoted(parent))
            }
            Self::AlreadyThere => {
                format!("“{album}” is already in {}.", quoted(parent))
            }
            Self::SameName => format!("“{album}” already has this name."),
            Self::InvalidName(typed) => format!(
                "“{typed}” is not a usable folder name. Names can't be empty, start or end with a dot, contain any of /, \\, <, >, :, \" (double quote), |, ? or *, or be a reserved device name (CON, NUL, …)."
            ),
            Self::InsideItself => {
                format!("“{album}” can't be moved into itself or one of its subfolders.")
            }
            Self::NameTaken => {
                format!(
                    "A folder named “{album}” already exists in {}.",
                    quoted(parent)
                )
            }
            Self::DestinationOccupied(0) => format!(
                "The catalog still has records at “{album_path}”, but there is no folder there. If they belong to a disk that isn't connected, connect it; otherwise they are left over from a folder removed outside Rekesz, and nothing can be moved there yet."
            ),
            Self::DestinationOccupied(photos) => format!(
                "The catalog still lists {} {} at “{album_path}”, but there is no folder there. If they belong to a disk that isn't connected, connect it; otherwise they are left over from a folder removed outside Rekesz, and nothing can be moved there yet.",
                photos,
                plural(*photos as u64, "photo")
            ),
            Self::UnfinishedMove(unfinished) => format!(
                "An earlier move of {unfinished} could not be finished, so “{album}” can't be moved until it is. Restart Rekesz, and make sure the disk it belongs to is connected."
            ),
            Self::CrossesDevices => format!(
                "“{album}” and {} are on different disks. Moving between disks isn't supported yet.",
                quoted(parent)
            ),
            Self::InUse => format!(
                "“{album}” is in use by another program, or you don't have permission to move it. Close the other program and try again."
            ),
            Self::Catalog(error) => {
                format!("The folder was not changed: the catalog could not be updated. {error}")
            }
            Self::CatalogPending(error) => format!(
                "“{album}” was renamed or moved, but the catalog could not be updated and the folder could not be put back. {error} Restart Rekesz: it will try again to bring the catalog up to date."
            ),
            Self::Io(error) => format!("“{album}” could not be renamed or moved: {error}."),
        }
    }
}

/// A completed move.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MoveOutcome {
    /// The album before and after the move, relative to the library root.
    pub from: PathBuf,
    pub to: PathBuf,
    pub rewrite: AlbumMoveRewrite,
    /// Other albums whose interrupted moves this move's preflight finished:
    /// each as (before, after), relative to the library root.
    pub also_moved: Vec<(PathBuf, PathBuf)>,
}

/// The effects a move has beyond validation, injectable so failure paths are
/// deterministic in tests.
pub trait MoveEffects {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Make the catalog follow a folder that was already renamed. Both
    /// paths are relative to the library root.
    fn commit(
        &self,
        from: &Path,
        to: &Path,
        progress: Option<&AlbumJobProgress>,
    ) -> Result<AlbumMoveRewrite>;
    /// How long a rename may keep being retried while the folder is in use.
    fn in_use_budget(&self) -> Duration;
    fn wait(&self, duration: Duration);
}

struct LibraryEffects<'a> {
    root: &'a Path,
}

impl MoveEffects for LibraryEffects<'_> {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn commit(
        &self,
        from: &Path,
        to: &Path,
        progress: Option<&AlbumJobProgress>,
    ) -> Result<AlbumMoveRewrite> {
        catalog::album_move::commit_album_move(self.root, from, to, progress)
    }

    fn in_use_budget(&self) -> Duration {
        IN_USE_BUDGET
    }

    fn wait(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// A request that passed [`inspect`]: the paths the move or rename will
/// use.
#[derive(Debug)]
pub struct Ready {
    pub from: PathBuf,
    /// The album's destination, relative to the library root.
    pub to: PathBuf,
    /// Other albums whose interrupted moves the inspection finished, each
    /// as (before, after) relative to the library root. The caller has to
    /// make the browser follow them, whatever becomes of its own request.
    pub also_moved: Vec<(PathBuf, PathBuf)>,
}

/// Everything that must be true before a move is offered to the user, and
/// again immediately before it starts. Finishes what an earlier move left
/// behind; otherwise reads only.
pub fn inspect(root: &Path, album: &Path, new_parent: &Path) -> Result<Ready, MoveProblem> {
    check(root, album, new_parent)?;
    let (album, new_parent) = relative_pair(root, album, new_parent)?;
    let to = new_parent.join(file_name(&album));
    inspect_to(root, album, to)
}

/// Validate a folder name a rename asks for, for the card's inline
/// feedback before the engine is engaged at all.
pub fn check_rename_name(root: &Path, album: &Path, new_name: &str) -> Result<(), MoveProblem> {
    let album = folder_inside_library(root, album).ok_or(MoveProblem::NotAnAlbum)?;
    if album.as_os_str().is_empty() {
        return Err(MoveProblem::NotAnAlbum);
    }
    check_name(root, &album, new_name)
}

/// Validate a folder name for creating a new subfolder under `parent`, using
/// the same cross-platform rules as [`check_rename_name`].
pub fn check_new_folder_name(
    root: &Path,
    parent: &Path,
    new_name: &str,
) -> Result<(), MoveProblem> {
    let parent_rel =
        folder_inside_library(root, parent).ok_or(MoveProblem::DestinationNotAFolder)?;
    let trimmed = validate_folder_name(new_name)?;
    let target = root.join(parent_rel).join(trimmed);
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(MoveProblem::NameTaken);
    }
    Ok(())
}

/// Create a new empty folder named `new_name` inside `parent`, after
/// validating `parent` is inside `root` and `new_name` is a portable folder
/// name that does not collide on disk. Returns the created folder's path.
pub fn create_folder(root: &Path, parent: &Path, new_name: &str) -> Result<PathBuf, MoveProblem> {
    let parent_rel =
        folder_inside_library(root, parent).ok_or(MoveProblem::DestinationNotAFolder)?;
    let trimmed = validate_folder_name(new_name)?;
    let target = root.join(parent_rel).join(trimmed);
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(MoveProblem::NameTaken);
    }
    std::fs::create_dir(&target).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            MoveProblem::NameTaken
        } else {
            MoveProblem::Io(error.to_string())
        }
    })?;
    Ok(target)
}

/// Windows reserves these device names in any component, with or without
/// an extension. A rekesz library is portable across platforms (the catalog
/// stores portable paths), so they are refused everywhere.
const WINDOWS_RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Characters Windows refuses in a folder name, beyond the separators. Same
/// portability rationale as [`WINDOWS_RESERVED`].
const WINDOWS_INVALID_CHARS: [char; 8] = ['<', '>', ':', '"', '|', '?', '*', '/'];

/// Validate a single folder-name component against the rules that the listing
/// filter, the catalog, and every supported filesystem can carry. Returns the
/// trimmed name on success.
fn validate_folder_name(new_name: &str) -> Result<&str, MoveProblem> {
    let trimmed = new_name.trim();
    // `trim()` above already removed trailing spaces, which matches what
    // Windows does at rename/create time; a trailing dot has no such
    // normalization and is refused below.
    if trimmed.is_empty()
        || trimmed.chars().all(|c| c == '.')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control())
        || WINDOWS_INVALID_CHARS.iter().any(|c| trimmed.contains(*c))
        || WINDOWS_RESERVED.iter().any(|reserved| {
            trimmed
                .split_once('.')
                .map_or(trimmed, |(stem, _)| stem)
                .eq_ignore_ascii_case(reserved)
        })
    {
        return Err(MoveProblem::InvalidName(new_name.to_owned()));
    }
    Ok(trimmed)
}

/// Validate a folder name a rename asks for: what the listing filter, the
/// catalog, and every supported filesystem can carry, and what does not
/// collide on disk. The rules follow Windows Explorer — the strictest of
/// the three platforms — so a library stays portable: no trailing dots or
/// spaces (Windows normalizes them away at rename time, which would leave
/// the catalog pointing at a folder that is not there), no reserved device
/// names, no invalid characters.
fn check_name(root: &Path, album: &Path, new_name: &str) -> Result<(), MoveProblem> {
    let trimmed = validate_folder_name(new_name)?;
    if album
        .file_name()
        .is_some_and(|current| current.to_str() == Some(trimmed))
    {
        return Err(MoveProblem::SameName);
    }
    // `.rekesz` (the catalog folder's name) needs no arm of its own: the
    // leading-dot rule above already refuses it.
    let parent = album.parent().unwrap_or(Path::new(""));
    let target = root.join(parent).join(trimmed);
    if std::fs::symlink_metadata(&target).is_ok()
        && !catalog::album_move::same_directory(&root.join(album), &target)
    {
        return Err(MoveProblem::NameTaken);
    }
    Ok(())
}

/// True when `from` moved to `to` on disk, including case-only renames on
/// case-insensitive filesystems where both paths resolve to the same inode.
fn disk_shows_moved(from: &Path, to: &Path) -> bool {
    if catalog::album_move::absent(from) && !catalog::album_move::absent(to) {
        return true;
    }
    if from != to && catalog::album_move::same_directory(from, to) {
        return catalog::album_move::exact_entry_present(to) == Some(true)
            && catalog::album_move::exact_entry_present(from) == Some(false);
    }
    false
}

/// Everything that must be true before a rename is offered to the user,
/// and again immediately before it starts.
pub fn inspect_rename(root: &Path, album: &Path, new_name: &str) -> Result<Ready, MoveProblem> {
    let album = folder_inside_library(root, album).ok_or(MoveProblem::NotAnAlbum)?;
    if album.as_os_str().is_empty() {
        return Err(MoveProblem::NotAnAlbum);
    }
    check_name(root, &album, new_name)?;
    let to = album
        .parent()
        .unwrap_or(Path::new(""))
        .join(new_name.trim());
    inspect_to(root, album, to)
}

/// The shared body of [`inspect`] and [`inspect_rename`]: both paths are
/// relative to the library root and already validated. Finishes what an
/// earlier move left behind; otherwise reads only.
fn inspect_to(root: &Path, album: PathBuf, to: PathBuf) -> Result<Ready, MoveProblem> {
    let catalog = |error: anyhow::Error| MoveProblem::Catalog(format!("{error:#}"));
    // Start from a catalog that agrees with the disk. A half-finished move
    // of this very album would otherwise strand its records at the old path.
    let recovery = catalog::album_move::recover_album_moves(root).map_err(catalog)?;
    let also_moved = recovery
        .committed
        .iter()
        .map(|(pending, _)| (pending.from.clone(), pending.to.clone()))
        .collect();
    if let Some((pending, why)) = recovery
        .unresolved
        .iter()
        .find(|(pending, _)| pending.involves(&album) || pending.contains(&to))
    {
        trace::slow_event(&format!(
            "album move: {} overlaps an unfinished move: {why}",
            pending.describe()
        ));
        return Err(MoveProblem::UnfinishedMove(pending.describe()));
    }
    let records = catalog::album_move::destination_records(root, &to).map_err(catalog)?;
    if !records.is_empty() {
        return Err(MoveProblem::DestinationOccupied(records.photos()));
    }
    Ok(Ready {
        from: album,
        to,
        also_moved,
    })
}

/// Refuse a move that cannot happen. Reads the filesystem only.
pub fn check(root: &Path, album: &Path, new_parent: &Path) -> Result<(), MoveProblem> {
    let (album, new_parent) = relative_pair(root, album, new_parent)?;
    if album.parent() == Some(new_parent.as_path()) {
        return Err(MoveProblem::AlreadyThere);
    }
    if new_parent.starts_with(&album) {
        return Err(MoveProblem::InsideItself);
    }
    if std::fs::symlink_metadata(root.join(&new_parent).join(file_name(&album))).is_ok() {
        return Err(MoveProblem::NameTaken);
    }
    #[cfg(any(unix, windows))]
    if crosses_devices(&root.join(&album), &root.join(&new_parent)) {
        return Err(MoveProblem::CrossesDevices);
    }
    Ok(())
}

/// Count what the album contains, so a confirmation can say what moves.
/// The same rules as the listing scan decide what a photo is (format,
/// RAW/JPEG pairing, the catalog folder); hidden subtrees are not part of
/// the album. Never fails: a folder that cannot be listed is reported
/// instead of stopping the move.
pub fn scan_album_contents(
    album: &Path,
    pair_preference: RawJpegPreference,
    hidden: &HashSet<PathBuf>,
) -> AlbumContents {
    let mut contents = AlbumContents::default();
    let mut pending = vec![album.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(scan) = discovery::scan_directory(&directory, pair_preference) else {
            contents.unreadable += 1;
            continue;
        };
        contents.photos += scan.images.len() as u64;
        for child in scan.directories {
            if hidden.iter().any(|root| child.starts_with(root)) {
                continue;
            }
            contents.subfolders += 1;
            pending.push(child);
        }
    }
    contents
}

/// Move `album` into `new_parent` (both library-absolute) with the real
/// filesystem and catalog. Blocking: call it off the UI thread. Tests use
/// this and [`perform_with`] directly; the UI calls [`perform_reporting`].
#[cfg(test)]
pub fn perform(root: &Path, album: &Path, new_parent: &Path) -> Result<MoveOutcome, MoveProblem> {
    perform_reporting(root, album, new_parent, &mut Vec::new(), None)
}

/// [`perform`], reporting interrupted moves of *other* albums it finished on
/// the way in `recovered` before anything else can go wrong — they are
/// committed by then, whether or not this move succeeds.
pub fn perform_reporting(
    root: &Path,
    album: &Path,
    new_parent: &Path,
    recovered: &mut Vec<(PathBuf, PathBuf)>,
    progress: Option<&AlbumJobProgress>,
) -> Result<MoveOutcome, MoveProblem> {
    perform_reporting_with(
        root,
        album,
        new_parent,
        &LibraryEffects { root },
        recovered,
        progress,
    )
}

#[cfg(test)]
fn perform_with(
    root: &Path,
    album: &Path,
    new_parent: &Path,
    effects: &dyn MoveEffects,
) -> Result<MoveOutcome, MoveProblem> {
    perform_reporting_with(root, album, new_parent, effects, &mut Vec::new(), None)
}

#[allow(clippy::too_many_arguments)]
fn perform_reporting_with(
    root: &Path,
    album: &Path,
    new_parent: &Path,
    effects: &dyn MoveEffects,
    recovered: &mut Vec<(PathBuf, PathBuf)>,
    progress: Option<&AlbumJobProgress>,
) -> Result<MoveOutcome, MoveProblem> {
    // Validation ran before the user confirmed; the filesystem and the
    // catalog may have changed since, so all of it runs again first.
    let Ready {
        from,
        to,
        also_moved,
    } = inspect(root, album, new_parent)?;
    recovered.extend(also_moved.iter().cloned());
    perform_to(
        root,
        &root.join(&from),
        &from,
        &to,
        also_moved,
        effects,
        progress,
    )
}

/// [`rename_reporting`] with injected effects, for tests that drive the
/// failure paths deterministically.
#[cfg(test)]
pub fn rename_reporting_with(
    root: &Path,
    album: &Path,
    new_name: &str,
    effects: &dyn MoveEffects,
    recovered: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<MoveOutcome, MoveProblem> {
    rename_reporting_inner(root, album, new_name, effects, recovered, None)
}

/// Rename `album` (library-absolute) to `new_name` in the folder it is in,
/// with the real filesystem and catalog. Blocking: call it off the UI
/// thread. Interrupted moves of other albums it finished on the way are
/// reported in `recovered` before anything else can go wrong.
pub fn rename_reporting(
    root: &Path,
    album: &Path,
    new_name: &str,
    recovered: &mut Vec<(PathBuf, PathBuf)>,
    progress: Option<&AlbumJobProgress>,
) -> Result<MoveOutcome, MoveProblem> {
    rename_reporting_inner(
        root,
        album,
        new_name,
        &LibraryEffects { root },
        recovered,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn rename_reporting_inner(
    root: &Path,
    album: &Path,
    new_name: &str,
    effects: &dyn MoveEffects,
    recovered: &mut Vec<(PathBuf, PathBuf)>,
    progress: Option<&AlbumJobProgress>,
) -> Result<MoveOutcome, MoveProblem> {
    // Validation ran before the card was submitted; run all of it again.
    let Ready {
        from,
        to,
        also_moved,
    } = inspect_rename(root, album, new_name)?;
    recovered.extend(also_moved.iter().cloned());
    perform_to(root, album, &from, &to, also_moved, effects, progress)
}

/// The durable core both a move and a rename run: journal, rename with
/// retry, commit with retry, put-back. `album_abs` is where the folder is
/// on disk now; `from`/`to` are the paths relative to the library root that
/// the journal and the catalog rewrite use.
fn perform_to(
    root: &Path,
    album_abs: &Path,
    from: &Path,
    to: &Path,
    also_moved: Vec<(PathBuf, PathBuf)>,
    effects: &dyn MoveEffects,
    progress: Option<&AlbumJobProgress>,
) -> Result<MoveOutcome, MoveProblem> {
    let destination = root.join(to);
    let catalog = |error: anyhow::Error| MoveProblem::Catalog(format!("{error:#}"));
    match catalog::album_move::begin_album_move(root, from, to).map_err(catalog)? {
        BeginAlbumMove::Journaled => {}
        BeginAlbumMove::Occupied(records) => {
            return Err(MoveProblem::DestinationOccupied(records.photos()));
        }
    }
    if let Some(progress) = progress {
        progress.phase.store(JOB_PHASE_RENAME, Ordering::Release);
    }
    let started = std::time::Instant::now();
    if let Err(problem) = rename_with_retry(effects, album_abs, &destination) {
        // Some network filesystems report an error for a rename that did
        // happen. The disk decides.
        let renamed_anyway = disk_shows_moved(album_abs, &destination);
        if !renamed_anyway {
            cancel_quietly(root, from);
            trace::slow_event(&format!(
                "album move refused: {} -> {}: {problem:?}",
                from.display(),
                to.display()
            ));
            return Err(problem);
        }
    }
    if let Some(progress) = progress {
        progress.phase.store(JOB_PHASE_CATALOG, Ordering::Release);
    }
    let rewrite = match commit_with_retry(effects, from, to, progress) {
        Ok(rewrite) => rewrite,
        Err(error) => {
            // A commit can be durable and still report an error. The journal
            // row goes in the same transaction as the rewrite, so a row that
            // is gone means the catalog already follows the folder.
            let journaled = catalog::album_move::is_journaled(root, from).unwrap_or(true);
            if !journaled {
                trace::slow_event(&format!(
                    "album move: {} -> {} is in the catalog although its commit reported: {error:#}",
                    from.display(),
                    to.display()
                ));
                return Ok(MoveOutcome {
                    from: from.to_path_buf(),
                    to: to.to_path_buf(),
                    rewrite: AlbumMoveRewrite::default(),
                    also_moved,
                });
            }
            return Err(put_back(
                effects,
                root,
                album_abs,
                &destination,
                from,
                error,
            ));
        }
    };
    trace::slow_event(&format!(
        "album move: {} -> {} ({} assets, {} hidden roots, {} selections, {} members, {} story sources; {} other interrupted moves finished), took {}",
        from.display(),
        to.display(),
        rewrite.assets,
        rewrite.hidden_subtrees,
        rewrite.selections,
        rewrite.selection_members,
        rewrite.story_sources,
        also_moved.len(),
        trace::secs(started.elapsed())
    ));
    Ok(MoveOutcome {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        rewrite,
        also_moved,
    })
}

fn cancel_quietly(root: &Path, from: &Path) {
    if let Err(error) = catalog::album_move::cancel_album_move(root, from) {
        trace::slow_event(&format!(
            "album move: could not clear the journal for {}: {error:#}",
            from.display()
        ));
    }
}

/// The folder is at its new place but the catalog still points at the old
/// one. Put it back; if even that fails, leave the journal row for the next
/// start or move to finish it.
fn put_back(
    effects: &dyn MoveEffects,
    root: &Path,
    album: &Path,
    destination: &Path,
    from: &Path,
    error: anyhow::Error,
) -> MoveProblem {
    let back = match rename_with_retry(effects, destination, album) {
        Ok(()) => true,
        // Here too the disk decides, not the reported result.
        Err(_) => disk_shows_moved(destination, album),
    };
    if back {
        cancel_quietly(root, from);
        return MoveProblem::Catalog(format!("{error:#}"));
    }
    MoveProblem::CatalogPending(format!("{error:#}"))
}

/// A second attempt turns a passing catalog hiccup into a slower move
/// instead of a folder that is put back.
fn commit_with_retry(
    effects: &dyn MoveEffects,
    from: &Path,
    to: &Path,
    progress: Option<&AlbumJobProgress>,
) -> Result<AlbumMoveRewrite, anyhow::Error> {
    match effects.commit(from, to, progress) {
        Ok(rewrite) => Ok(rewrite),
        Err(_) => {
            effects.wait(IN_USE_RETRY_STEP);
            effects.commit(from, to, progress)
        }
    }
}

/// The album and its new parent relative to the library root (the empty
/// path for the root), after checking both are folders in the library.
fn relative_pair(
    root: &Path,
    album: &Path,
    new_parent: &Path,
) -> Result<(PathBuf, PathBuf), MoveProblem> {
    let album = folder_inside_library(root, album).ok_or(MoveProblem::NotAnAlbum)?;
    if album.as_os_str().is_empty() {
        return Err(MoveProblem::NotAnAlbum);
    }
    let parent =
        folder_inside_library(root, new_parent).ok_or(MoveProblem::DestinationNotAFolder)?;
    Ok((album, parent))
}

/// `path` relative to the library root if it is the root itself or a real
/// folder inside it, the catalog folder and shortcuts excluded. A shortcut
/// to a folder elsewhere would move the album off the library on disk while
/// the catalog keeps listing it inside.
fn folder_inside_library(root: &Path, path: &Path) -> Option<PathBuf> {
    let relative = path.strip_prefix(root).ok()?;
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
        || relative.starts_with(CATALOG_DIR)
        || !path.is_dir()
    {
        return None;
    }
    let mut reached = root.to_path_buf();
    for component in relative.components() {
        reached.push(component.as_os_str());
        if std::fs::symlink_metadata(&reached)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
    }
    Some(relative.to_path_buf())
}

fn file_name(relative: &Path) -> &OsStr {
    relative.file_name().unwrap_or(relative.as_os_str())
}

fn rename_with_retry(effects: &dyn MoveEffects, from: &Path, to: &Path) -> Result<(), MoveProblem> {
    let budget = effects.in_use_budget();
    let mut waited = Duration::ZERO;
    loop {
        match effects.rename(from, to) {
            Ok(()) => return Ok(()),
            // Nothing moved on any platform: a directory cannot be renamed
            // across volumes.
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                return Err(MoveProblem::CrossesDevices);
            }
            Err(error) if !in_use(&error) => return Err(MoveProblem::Io(error.to_string())),
            Err(_) if waited < budget => {
                let step = IN_USE_RETRY_STEP.min(budget - waited);
                effects.wait(step);
                waited += step;
            }
            Err(_) => return Err(MoveProblem::InUse),
        }
    }
}

/// Whether another program holding a file open explains this rename error:
/// Windows sharing/lock violations (32, 33) and access denied, EBUSY.
fn in_use(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
    ) || matches!(error.raw_os_error(), Some(16) | Some(32) | Some(33))
}

#[cfg(unix)]
fn crosses_devices(album: &Path, new_parent: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    match (std::fs::metadata(album), std::fs::metadata(new_parent)) {
        (Ok(album), Ok(parent)) => album.dev() != parent.dev(),
        _ => false,
    }
}

#[cfg(windows)]
fn crosses_devices(album: &Path, new_parent: &Path) -> bool {
    // A canonical path starts with its volume (`\\?\C:\…`). Another drive is
    // caught here; another volume mounted into a folder of the same drive
    // is caught by the rename itself.
    match (album.canonicalize(), new_parent.canonicalize()) {
        (Ok(album), Ok(parent)) => album.components().next() != parent.components().next(),
        _ => false,
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
