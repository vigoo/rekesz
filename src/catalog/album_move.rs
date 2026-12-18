//! Catalog side of moving an album folder (album-move-plan.md, Stage 1).
//!
//! A move has two durable steps that cannot share a transaction with the
//! filesystem rename between them: [`begin_album_move`] journals the intent
//! *before* the folder is renamed, [`commit_album_move`] rewrites every
//! path-keyed row *after*, and [`recover_album_moves`] closes the gap for a
//! run that ended in between.
//!
//! Asset ids never change here. Everything a move touches is keyed by path
//! (`assets.relative_path`, its `scope_key`, hidden-subtree roots, album
//! selections and their members); faces, recipes and analysis state hang off
//! the ids and simply come along.
//!
//! Nothing in this module ever deletes catalog data. A destination that
//! already has records is refused instead: records without a folder on disk
//! are how an album on a disconnected disk looks, and nothing may be moved
//! in on top of them.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{
    begin_people_summary_bulk, catalog_dir, catalog_path, decode_relative_path,
    encode_relative_path, finish_people_summary_bulk, initialize_schema, scope_key,
};

/// A move is something the user just confirmed, and maintenance writers
/// (face analysis, people summaries) hold the catalog only briefly: wait for
/// them instead of failing the move.
const MOVE_BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// How many of the album's cataloged photos recovery looks for, to tell
/// where a half-moved folder really is.
const EVIDENCE_SAMPLE: usize = 8;

type Encoded = Vec<u8>;

/// What [`commit_album_move`] changed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AlbumMoveRewrite {
    /// Assets whose path moved.
    pub assets: usize,
    pub hidden_subtrees: usize,
    pub selections: usize,
    pub selection_members: usize,
    pub story_sources: usize,
}

/// A journal row: the album's path before and after the move, relative to
/// the library root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingAlbumMove {
    pub from: PathBuf,
    pub to: PathBuf,
}

impl PendingAlbumMove {
    /// Whether `album` is this unfinished move's own folder, or lies below
    /// either of its ends. Such a move has to wait until this one is
    /// resolved: its records are not where its folder is.
    pub fn involves(&self, album: &Path) -> bool {
        album.starts_with(&self.from) || album.starts_with(&self.to)
    }

    /// Whether a destination overlaps either end of this unfinished move
    /// (at, below, or enclosing either endpoint). Moving something there
    /// would tangle it with the repair.
    pub fn contains(&self, destination: &Path) -> bool {
        destination.starts_with(&self.from)
            || destination.starts_with(&self.to)
            || self.from.starts_with(destination)
            || self.to.starts_with(destination)
    }

    /// `“trips” to “archive/trips”`, for messages.
    pub fn describe(&self) -> String {
        format!("“{}” to “{}”", self.from.display(), self.to.display())
    }
}

/// Records that already live below a destination path. The destination
/// folder does not exist on disk, so they describe files that are not there.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OccupiedDestination {
    pub assets: usize,
    pub hidden_subtrees: usize,
    pub selections: usize,
    pub selection_members: usize,
    pub story_sources: usize,
}

impl OccupiedDestination {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn photos(&self) -> usize {
        self.assets
    }
}

/// Outcome of [`begin_album_move`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BeginAlbumMove {
    Journaled,
    /// The destination path still has records; nothing was journaled.
    Occupied(OccupiedDestination),
}

/// What [`recover_album_moves`] did with the journal.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct AlbumMoveRecovery {
    /// Moves whose rename had completed: the catalog now follows the folder.
    pub committed: Vec<(PendingAlbumMove, AlbumMoveRewrite)>,
    /// Moves whose rename never completed; there was nothing to finish.
    pub discarded: Vec<PendingAlbumMove>,
    /// Moves that stay journaled, each with why it could not be resolved.
    pub unresolved: Vec<(PendingAlbumMove, String)>,
}

/// Create the journal table on new and existing catalogs alike. Additive,
/// so it needs no schema-version bump (ownership validation ignores extra
/// tables).
pub fn ensure_album_move_journal(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS album_move_journal(
             from_path BLOB PRIMARY KEY,
             to_path BLOB NOT NULL,
             started_at TEXT NOT NULL)",
    )?;
    Ok(())
}

/// Journal a move before anything touches the filesystem. Refuses, in the
/// same transaction, a destination that still has records. `from` and `to`
/// are the album's paths relative to the library root, before and after.
pub fn begin_album_move(root: &Path, from: &Path, to: &Path) -> Result<BeginAlbumMove> {
    portable_relative(from)?;
    portable_relative(to)?;
    let mut connection = open_writer(root)?;
    let transaction = immediate(&mut connection)?;
    let occupied = destination_occupied(&transaction, to)?;
    if !occupied.is_empty() {
        return Ok(BeginAlbumMove::Occupied(occupied));
    }
    transaction.execute(
        "INSERT INTO album_move_journal(from_path, to_path, started_at)
         VALUES (?1, ?2, datetime('now'))
         ON CONFLICT(from_path) DO UPDATE SET to_path=excluded.to_path,
           started_at=excluded.started_at",
        params![encode_relative_path(from)?, encode_relative_path(to)?],
    )?;
    transaction.commit()?;
    Ok(BeginAlbumMove::Journaled)
}

/// Forget a journaled move whose rename did not happen.
pub fn cancel_album_move(root: &Path, from: &Path) -> Result<()> {
    if !catalog_path(root).is_file() {
        return Ok(());
    }
    let mut connection = open_writer(root)?;
    let transaction = immediate(&mut connection)?;
    transaction.execute(
        "DELETE FROM album_move_journal WHERE from_path = ?1",
        [encode_relative_path(from)?],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Whether a move of `from` is still journaled. Reads only; a library
/// without a catalog journals nothing.
pub fn is_journaled(root: &Path, from: &Path) -> Result<bool> {
    let from = encode_relative_path(from)?;
    Ok(journal_rows(root)?
        .iter()
        .any(|(journaled, _)| *journaled == from))
}

/// Make the catalog follow a folder that has already been renamed on disk:
/// one transaction rewriting every path under `from` to the same path under
/// `to`, and removing the journal row with it.
///
/// Refuses a move that was never journaled. After a commit the album's own
/// rows sit at the destination; the journal row — removed in this same
/// transaction — is what tells a first commit from a repeated one.
pub fn commit_album_move(
    root: &Path,
    from: &Path,
    to: &Path,
    progress: Option<&crate::album_move::AlbumJobProgress>,
) -> Result<AlbumMoveRewrite> {
    portable_relative(from)?;
    portable_relative(to)?;
    if !catalog_path(root).is_file() {
        bail!("no album move is journaled for this album");
    }
    let mut connection = open_writer(root)?;
    let transaction = immediate(&mut connection)?;
    let journaled_to = transaction
        .query_row(
            "SELECT to_path FROM album_move_journal WHERE from_path = ?1",
            [encode_relative_path(from)?],
            |row| row.get::<_, Encoded>(0),
        )
        .optional()?;
    match journaled_to {
        Some(journaled) if journaled == encode_relative_path(to)? => {}
        Some(_) => bail!("the journaled destination differs from the requested one"),
        None => bail!("no album move is journaled for this album"),
    }
    // One rebuild of the scope-keyed people summaries for the whole rewrite
    // instead of one per row.
    begin_people_summary_bulk(&transaction)?;
    let scope = scope_key(from)?;
    // The catalog rewrite is the long phase; report how far along it is.
    if let Some(progress) = progress {
        progress.phase.store(
            crate::album_move::JOB_PHASE_CATALOG,
            std::sync::atomic::Ordering::Release,
        );
        let total: i64 = if let Some(upper) = super::scope_prefix_upper_bound(&scope) {
            transaction.query_row(
                "SELECT count(*) FROM assets WHERE scope_key > ?1 AND scope_key < ?2",
                params![scope.as_slice(), upper.as_slice()],
                |row| row.get(0),
            )?
        } else {
            transaction.query_row(
                "SELECT count(*) FROM assets WHERE scope_key > ?1",
                params![scope.as_slice()],
                |row| row.get(0),
            )?
        };
        progress
            .total
            .store(total as usize, std::sync::atomic::Ordering::Release);
        progress.done.store(0, std::sync::atomic::Ordering::Release);
    }
    let assets = relocate_assets(&transaction, from, to, &scope, progress)?;
    // Rows are selected by scope key. One whose path lies below the album
    // but whose scope key does not would be left behind without a sound;
    // refuse the whole move rather than half-follow the folder.
    let stranded = assets_with_path_below(&transaction, from)?;
    if stranded != 0 {
        bail!(
            "{stranded} assets have a path below {} but a scope key elsewhere; the catalog needs repair before folders can be moved",
            from.display()
        );
    }
    let hidden_subtrees = relocate_hidden_subtrees(&transaction, from, to)?;
    let (selections, selection_members) = relocate_selections(&transaction, from, to)?;
    let story_sources = relocate_story_sources(&transaction, from, to)?;
    // Moves interrupted below this folder follow it, so a later recovery
    // still finds both of their ends.
    relocate_journal(&transaction, from, to)?;
    #[cfg(test)]
    if let Some(fail) = BEFORE_JOURNAL_REMOVAL.with(|slot| slot.borrow_mut().take()) {
        fail()?;
    }
    transaction.execute(
        "DELETE FROM album_move_journal WHERE from_path = ?1",
        [encode_relative_path(from)?],
    )?;
    finish_people_summary_bulk(&transaction)?;
    transaction.commit()?;
    Ok(AlbumMoveRewrite {
        assets,
        hidden_subtrees,
        selections,
        selection_members,
        story_sources,
    })
}

/// Resolve every move an earlier run left in the journal. A row that cannot
/// be resolved stays journaled and is reported, never dropped.
pub fn recover_album_moves(root: &Path) -> Result<AlbumMoveRecovery> {
    let mut recovery = AlbumMoveRecovery::default();
    // Iterate until a full pass makes zero commits/discards. When committing a
    // parent move relocates a child's journal row via `relocate_journal`, we
    // re-evaluate remaining rows in a fresh pass so stale pre-relocation paths
    // are never left in `recovery.unresolved`.
    loop {
        let mut progress = false;
        let mut pass_unresolved = Vec::new();
        for (encoded_from, encoded_to) in journal_rows(root)? {
            let pending = match (
                decode_relative_path(&encoded_from),
                decode_relative_path(&encoded_to),
            ) {
                (Ok(from), Ok(to)) => PendingAlbumMove { from, to },
                (Err(error), _) | (_, Err(error)) => {
                    // A row that cannot be read can never resolve, and keeping
                    // it would shadow every later move of the same album. What
                    // it said stays in the trace in case it is ever needed.
                    forget_row(root, &encoded_from)?;
                    crate::trace::slow_event(&format!(
                        "album move recovery: dropped a journal row that cannot be read ({error:#}); it was {} -> {}",
                        hex(&encoded_from),
                        hex(&encoded_to)
                    ));
                    progress = true;
                    break;
                }
            };
            let location = where_is_the_album(root, &pending)
                .unwrap_or_else(|error| Location::Unknown(format!("{error:#}")));
            let resolution = match location {
                // The rename completed; the catalog still points at the old path.
                Location::Destination => {
                    match commit_album_move(root, &pending.from, &pending.to, None) {
                        Ok(rewrite) => Resolution::Committed(rewrite),
                        Err(error) => Resolution::Unresolved(format!("{error:#}")),
                    }
                }
                // The rename never completed and the catalog is already right,
                // whatever else sits at the destination.
                Location::Source => match cancel_album_move(root, &pending.from) {
                    Ok(()) => Resolution::Discarded,
                    Err(error) => Resolution::Unresolved(format!("{error:#}")),
                },
                // Possibly a disk that is not connected right now: only a later
                // start can tell.
                Location::Nowhere => {
                    Resolution::Unresolved("its photos are on neither of the two paths".to_owned())
                }
                Location::Both => {
                    Resolution::Unresolved("its photos are on both of the two paths".to_owned())
                }
                Location::Unknown(why) => Resolution::Unresolved(why),
            };
            match resolution {
                Resolution::Committed(rewrite) => {
                    recovery.committed.push((pending, rewrite));
                    progress = true;
                    // Re-read the journal immediately so any child rows
                    // relocated by `commit_album_move` are visited with their
                    // updated paths.
                    break;
                }
                Resolution::Discarded => {
                    recovery.discarded.push(pending);
                    progress = true;
                    break;
                }
                Resolution::Unresolved(why) => {
                    pass_unresolved.push((pending, why));
                }
            }
        }
        if !progress {
            for (pending, why) in pass_unresolved {
                crate::trace::slow_event(&format!(
                    "album move recovery: {} stays journaled: {why}",
                    pending.describe()
                ));
                recovery.unresolved.push((pending, why));
            }
            break;
        }
    }
    Ok(recovery)
}

/// True when `a` and `b` resolve to the exact same directory on disk (such as a
/// case-only rename `"Trips"` -> `"trips"` on a case-insensitive filesystem).
pub fn same_directory(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let (Ok(ma), Ok(mb)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) else {
            return false;
        };
        ma.is_dir() && mb.is_dir() && ma.dev() == mb.dev() && ma.ino() == mb.ino()
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

/// Checks whether `path`'s parent directory contains an entry with the exact
/// case-sensitive file name of `path`. Used to disambiguate case-only renames
/// on case-insensitive filesystems (APFS/NTFS).
pub fn exact_entry_present(path: &Path) -> Option<bool> {
    let (Some(parent), Some(expected)) = (path.parent(), path.file_name()) else {
        return None;
    };
    let entries = fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        if entry.file_name() == expected {
            return Some(true);
        }
    }
    Some(false)
}

fn disambiguate_case_only_location(source: &Path, destination: &Path) -> Option<Location> {
    if source == destination || !same_directory(source, destination) {
        return None;
    }
    match (
        exact_entry_present(source),
        exact_entry_present(destination),
    ) {
        (Some(true), Some(false)) => Some(Location::Source),
        (Some(false), Some(true)) => Some(Location::Destination),
        _ => None,
    }
}

/// Where the photos of a half-moved album are. Whether a folder exists at a
/// path is not enough: another folder may have been created at an old path
/// since. The album's own cataloged photos say which folder is which, on
/// every filesystem.
#[derive(Debug, Eq, PartialEq)]
enum Location {
    Source,
    Destination,
    Both,
    Nowhere,
    Unknown(String),
}

fn where_is_the_album(root: &Path, pending: &PendingAlbumMove) -> Result<Location> {
    let source = root.join(&pending.from);
    let destination = root.join(&pending.to);
    let evidence = cataloged_photos(root, &pending.from)?;
    if evidence.is_empty() {
        // Nothing cataloged to look for (never analyzed, or hidden): all
        // there is to go by is whether the folders exist.
        return Ok(match (lookup(&source), lookup(&destination)) {
            (Look::Unreadable(why), _) | (_, Look::Unreadable(why)) => Location::Unknown(why),
            (Look::There, Look::There) => {
                disambiguate_case_only_location(&source, &destination).unwrap_or(Location::Both)
            }
            (Look::There, Look::Missing) => Location::Source,
            (Look::Missing, Look::There) => Location::Destination,
            (Look::Missing, Look::Missing) => Location::Nowhere,
        });
    }
    let source_holds = holds(&source, &evidence)?;
    let destination_holds = holds(&destination, &evidence)?;
    Ok(match (source_holds, destination_holds) {
        (true, false) => Location::Source,
        (false, true) => Location::Destination,
        (true, true) => {
            disambiguate_case_only_location(&source, &destination).unwrap_or(Location::Both)
        }
        (false, false) => Location::Nowhere,
    })
}

/// Whether `folder` exists and holds at least one of the sampled cataloged
/// photos. Requiring any (rather than all) avoids stranding recovery if a
/// single sampled file was removed externally before a crash, while still
/// refusing an unrelated folder that holds none of the album's photos.
fn holds(folder: &Path, evidence: &[PathBuf]) -> Result<bool> {
    match lookup(folder) {
        Look::There => {}
        Look::Missing => return Ok(false),
        Look::Unreadable(why) => bail!(why),
    }
    let mut found = false;
    for rest in evidence {
        match lookup(&folder.join(rest)) {
            Look::There => found = true,
            Look::Missing => {}
            Look::Unreadable(why) => bail!(why),
        }
    }
    Ok(found)
}

/// A few of the album's cataloged photos, as paths below the album.
fn cataloged_photos(root: &Path, from: &Path) -> Result<Vec<PathBuf>> {
    let Some(connection) = open_reader(root)? else {
        return Ok(Vec::new());
    };
    let scope = scope_key(from)?;
    let mut evidence = Vec::new();
    let encoded_rows: Vec<Encoded> = if let Some(upper) = super::scope_prefix_upper_bound(&scope) {
        let mut query = connection.prepare(
            "SELECT relative_path FROM assets
              WHERE scope_key > ?1 AND scope_key < ?2
              ORDER BY id LIMIT ?3",
        )?;
        let rows = query.query_map(
            params![scope.as_slice(), upper.as_slice(), EVIDENCE_SAMPLE as i64],
            |row| row.get::<_, Encoded>(0),
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut query = connection.prepare(
            "SELECT relative_path FROM assets
              WHERE scope_key > ?1
              ORDER BY id LIMIT ?2",
        )?;
        let rows = query.query_map(params![scope.as_slice(), EVIDENCE_SAMPLE as i64], |row| {
            row.get::<_, Encoded>(0)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for encoded in encoded_rows {
        let relative = decode_relative_path(&encoded)?;
        if let Ok(rest) = relative.strip_prefix(from) {
            evidence.push(rest.to_path_buf());
        }
    }
    Ok(evidence)
}

enum Resolution {
    Committed(AlbumMoveRewrite),
    Discarded,
    Unresolved(String),
}

enum Look {
    There,
    Missing,
    Unreadable(String),
}

/// Only "there is nothing here" counts as missing. A lookup that fails for
/// any other reason (permissions, I/O) must not pass for an absent folder.
fn lookup(path: &Path) -> Look {
    match fs::symlink_metadata(path) {
        Ok(_) => Look::There,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Look::Missing
        }
        Err(error) => Look::Unreadable(format!(
            "{} could not be inspected: {error}",
            path.display()
        )),
    }
}

/// Only "there is nothing here" counts as absent. Shared with the engine,
/// which must not take a rename error for a folder that is still there.
pub fn absent(path: &Path) -> bool {
    matches!(lookup(path), Look::Missing)
}

/// Every move an earlier run left in the journal. The UI asks this at
/// startup to hold inventory scans back while a move is unresolved.
pub fn pending_album_moves(root: &Path) -> Result<Vec<PendingAlbumMove>> {
    journal_rows(root)?
        .into_iter()
        .map(|(from, to)| {
            Ok(PendingAlbumMove {
                from: decode_relative_path(&from)?,
                to: decode_relative_path(&to)?,
            })
        })
        .collect()
}

/// Records that already live below `relative`, for a destination that is
/// about to be offered to the user. Reads only; a library without a catalog
/// has no records.
pub fn destination_records(root: &Path, relative: &Path) -> Result<OccupiedDestination> {
    portable_relative(relative)?;
    let Some(connection) = open_reader(root)? else {
        return Ok(OccupiedDestination::default());
    };
    destination_occupied(&connection, relative)
}

/// Open the catalog for reading, if the library has one.
fn open_reader(root: &Path) -> Result<Option<Connection>> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(None);
    }
    Ok(Some(super::open_catalog_reader(&path)?))
}

/// The journal as stored. A library without a catalog has no journal, and
/// reading must not be what creates one.
fn journal_rows(root: &Path) -> Result<Vec<(Encoded, Encoded)>> {
    let Some(connection) = open_reader(root)? else {
        return Ok(Vec::new());
    };
    // A catalog last written before the journal existed has no table yet.
    let table: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='album_move_journal')",
        [],
        |row| row.get(0),
    )?;
    if !table {
        return Ok(Vec::new());
    }
    let mut query = connection.prepare(
        "SELECT from_path, to_path FROM album_move_journal ORDER BY started_at, from_path",
    )?;
    let rows = query.query_map([], |row| {
        Ok((row.get::<_, Encoded>(0)?, row.get::<_, Encoded>(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn forget_row(root: &Path, encoded_from: &[u8]) -> Result<()> {
    let mut connection = open_writer(root)?;
    let transaction = immediate(&mut connection)?;
    transaction.execute(
        "DELETE FROM album_move_journal WHERE from_path = ?1",
        [encoded_from],
    )?;
    transaction.commit()?;
    Ok(())
}

fn open_writer(root: &Path) -> Result<Connection> {
    fs::create_dir_all(catalog_dir(root))?;
    let mut connection = super::open_catalog_writer(&catalog_path(root), MOVE_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    Ok(connection)
}

/// Take the write lock up front. A default transaction starts out as a
/// reader, and a reader that turns writer after another connection committed
/// fails with SQLITE_BUSY_SNAPSHOT, which the busy timeout does not cover.
fn immediate(connection: &mut Connection) -> Result<rusqlite::Transaction<'_>> {
    Ok(connection.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

fn portable_relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        bail!(
            "album move paths must be relative with normal components: {}",
            path.display()
        );
    }
    Ok(())
}

/// Records below `relative`. A scope key is component-length-prefixed, so
/// the prefix match is exact: `trips` never matches `trips-2024`.
fn destination_occupied(connection: &Connection, relative: &Path) -> Result<OccupiedDestination> {
    let scope = scope_key(relative)?;
    let assets: i64 = if let Some(upper) = super::scope_prefix_upper_bound(&scope) {
        connection.query_row(
            "SELECT count(*) FROM assets WHERE scope_key > ?1 AND scope_key < ?2",
            params![scope.as_slice(), upper.as_slice()],
            |row| row.get(0),
        )?
    } else {
        connection.query_row(
            "SELECT count(*) FROM assets WHERE scope_key > ?1",
            params![scope.as_slice()],
            |row| row.get(0),
        )?
    };
    let hidden_subtrees = count_below(
        connection,
        "SELECT relative_path FROM hidden_subtrees",
        relative,
    )?;
    let selections = count_below(
        connection,
        "SELECT directory_relative_path FROM album_selections",
        relative,
    )?;
    let selection_members = count_below(
        connection,
        "SELECT asset_relative_path FROM album_selection_members",
        relative,
    )?;
    let has_story_sources: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='story_sources')",
        [],
        |row| row.get(0),
    )?;
    let story_sources = if has_story_sources {
        count_below(
            connection,
            "SELECT directory_relative_path FROM story_sources",
            relative,
        )?
    } else {
        0
    };
    Ok(OccupiedDestination {
        assets: assets as usize,
        hidden_subtrees,
        selections,
        selection_members,
        story_sources,
    })
}

fn count_below(connection: &Connection, sql: &str, relative: &Path) -> Result<usize> {
    let mut query = connection.prepare(sql)?;
    let rows = query.query_map([], |row| row.get::<_, Encoded>(0))?;
    let mut count = 0;
    for encoded in rows {
        if decode_relative_path(&encoded?)?.starts_with(relative) {
            count += 1;
        }
    }
    Ok(count)
}

/// `(key, decoded relative path)` pairs of a two-column select.
fn keyed_paths(connection: &Connection, sql: &str) -> Result<Vec<(i64, PathBuf)>> {
    let mut query = connection.prepare(sql)?;
    let rows = query.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, Encoded>(1)?))
    })?;
    rows.map(|row| {
        let (key, encoded) = row?;
        Ok((key, decode_relative_path(&encoded)?))
    })
    .collect()
}

/// The part of `path` below `directory`, or `None` when it is not inside it.
fn below<'a>(path: &'a Path, directory: &Path) -> Option<&'a Path> {
    path.strip_prefix(directory).ok()
}

fn relocate_assets(
    transaction: &rusqlite::Transaction<'_>,
    from: &Path,
    to: &Path,
    scope: &[u8],
    progress: Option<&crate::album_move::AlbumJobProgress>,
) -> Result<usize> {
    let rows = if let Some(upper) = super::scope_prefix_upper_bound(scope) {
        let mut query = transaction.prepare(
            "SELECT id, relative_path FROM assets
             WHERE scope_key > ?1 AND scope_key < ?2 ORDER BY id",
        )?;
        let rows = query.query_map(params![scope, upper.as_slice()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Encoded>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut query = transaction.prepare(
            "SELECT id, relative_path FROM assets
             WHERE scope_key > ?1 ORDER BY id",
        )?;
        let rows = query.query_map(params![scope], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Encoded>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut update = transaction
        .prepare("UPDATE assets SET relative_path = ?1, scope_key = ?2 WHERE id = ?3")?;
    let mut moved = 0;
    for (id, encoded) in rows {
        let relative = decode_relative_path(&encoded)?;
        let rest = below(&relative, from).with_context(|| {
            format!(
                "asset {id} has scope {} but a path outside it: {}",
                from.display(),
                relative.display()
            )
        })?;
        let relocated = to.join(rest);
        update.execute(params![
            encode_relative_path(&relocated)?,
            scope_key(&relocated)?,
            id
        ])?;
        moved += 1;
        if let Some(progress) = progress {
            progress
                .done
                .store(moved, std::sync::atomic::Ordering::Release);
        }
    }
    Ok(moved)
}

/// Assets whose stored path lies below `directory`, whatever their scope
/// key says.
fn assets_with_path_below(connection: &Connection, directory: &Path) -> Result<usize> {
    let mut query = connection.prepare("SELECT relative_path FROM assets")?;
    let rows = query.query_map([], |row| row.get::<_, Encoded>(0))?;
    let mut left = 0;
    for encoded in rows {
        if decode_relative_path(&encoded?)?.starts_with(directory) {
            left += 1;
        }
    }
    Ok(left)
}

fn relocate_hidden_subtrees(
    transaction: &rusqlite::Transaction<'_>,
    from: &Path,
    to: &Path,
) -> Result<usize> {
    let encoded: Vec<Encoded> = {
        let mut query = transaction.prepare("SELECT relative_path FROM hidden_subtrees")?;
        let rows = query.query_map([], |row| row.get::<_, Encoded>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut update = transaction
        .prepare("UPDATE hidden_subtrees SET relative_path = ?1 WHERE relative_path = ?2")?;
    let mut moved = 0;
    for encoded in encoded {
        let relative = decode_relative_path(&encoded)?;
        if let Some(rest) = below(&relative, from) {
            update.execute(params![encode_relative_path(&to.join(rest))?, encoded])?;
            moved += 1;
        }
    }
    Ok(moved)
}

/// Selections of the moving album follow their directory; members follow
/// wherever their selection lives. Nothing below the destination survives
/// journaling, so a rewritten member can never collide with one.
fn relocate_selections(
    transaction: &rusqlite::Transaction<'_>,
    from: &Path,
    to: &Path,
) -> Result<(usize, usize)> {
    let directories = keyed_paths(
        transaction,
        "SELECT id, directory_relative_path FROM album_selections",
    )?;
    let mut update = transaction
        .prepare("UPDATE album_selections SET directory_relative_path = ?1 WHERE id = ?2")?;
    let mut moved_directories = 0;
    for (id, relative) in &directories {
        if let Some(rest) = below(relative, from) {
            update.execute(params![encode_relative_path(&to.join(rest))?, id])?;
            moved_directories += 1;
        }
    }
    let members = keyed_paths(
        transaction,
        "SELECT rowid, asset_relative_path FROM album_selection_members",
    )?;
    let mut update = transaction
        .prepare("UPDATE album_selection_members SET asset_relative_path = ?1 WHERE rowid = ?2")?;
    let mut moved_members = 0;
    for (rowid, relative) in members {
        if let Some(rest) = below(&relative, from) {
            update.execute(params![encode_relative_path(&to.join(rest))?, rowid])?;
            moved_members += 1;
        }
    }
    Ok((moved_directories, moved_members))
}

fn relocate_story_sources(
    transaction: &rusqlite::Transaction<'_>,
    from: &Path,
    to: &Path,
) -> Result<usize> {
    let rows: Vec<(i64, i64, PathBuf, Option<String>)> = {
        let mut query = transaction.prepare(
            "SELECT rowid, story_id, directory_relative_path, default_selection_name
             FROM story_sources",
        )?;
        let mapped = query.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Encoded>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        mapped
            .map(|row| {
                let (rowid, story_id, encoded, selection) = row?;
                Ok((rowid, story_id, decode_relative_path(&encoded)?, selection))
            })
            .collect::<Result<Vec<_>>>()?
    };
    let mut exists_stmt = transaction.prepare(
        "SELECT rowid FROM story_sources WHERE story_id = ?1 AND directory_relative_path = ?2",
    )?;
    let mut merge_stmt = transaction.prepare(
        "UPDATE story_sources
         SET default_selection_name = COALESCE(default_selection_name, ?1)
         WHERE rowid = ?2",
    )?;
    let mut delete_stmt = transaction.prepare("DELETE FROM story_sources WHERE rowid = ?1")?;
    let mut update = transaction
        .prepare("UPDATE story_sources SET directory_relative_path = ?1 WHERE rowid = ?2")?;
    let mut moved = 0;
    for (rowid, story_id, relative, selection) in rows {
        if let Some(rest) = below(&relative, from) {
            let relocated = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
            let encoded = encode_relative_path(&relocated)?;
            if let Some(existing_rowid) = exists_stmt
                .query_row(params![story_id, encoded.as_slice()], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?
            {
                if existing_rowid != rowid {
                    merge_stmt.execute(params![selection, existing_rowid])?;
                    delete_stmt.execute([rowid])?;
                    moved += 1;
                }
            } else {
                update.execute(params![encoded.as_slice(), rowid])?;
                moved += 1;
            }
        }
    }
    Ok(moved)
}

/// Journal rows with an end below the moved folder follow it, so a later
/// recovery still finds both of their ends.
fn relocate_journal(
    transaction: &rusqlite::Transaction<'_>,
    from: &Path,
    to: &Path,
) -> Result<usize> {
    let rows = {
        let mut query = transaction.prepare("SELECT from_path, to_path FROM album_move_journal")?;
        let rows = query.query_map([], |row| {
            Ok((row.get::<_, Encoded>(0)?, row.get::<_, Encoded>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut moved = 0;
    for (encoded_from, encoded_to) in rows {
        let pending_from = decode_relative_path(&encoded_from)?;
        let pending_to = decode_relative_path(&encoded_to)?;
        // Strictly below: the row being committed has `from` itself, and
        // rewriting it here would leave it behind when it is deleted by
        // its old key.
        let next_from = below(&pending_from, from)
            .filter(|rest| !rest.as_os_str().is_empty())
            .map(|rest| to.join(rest));
        let next_to = below(&pending_to, from)
            .filter(|rest| !rest.as_os_str().is_empty())
            .map(|rest| to.join(rest));
        if next_from.is_none() && next_to.is_none() {
            continue;
        }
        transaction.execute(
            "UPDATE album_move_journal SET from_path = ?1, to_path = ?2 WHERE from_path = ?3",
            params![
                encode_relative_path(next_from.as_deref().unwrap_or(&pending_from))?,
                encode_relative_path(next_to.as_deref().unwrap_or(&pending_to))?,
                encoded_from
            ],
        )?;
        moved += 1;
    }
    Ok(moved)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A failure to raise at one exact point of the next commit.
#[cfg(test)]
type CommitFailure = Box<dyn Fn() -> Result<()>>;

#[cfg(test)]
thread_local! {
    static BEFORE_JOURNAL_REMOVAL: std::cell::RefCell<Option<CommitFailure>> =
        const { std::cell::RefCell::new(None) };
}

/// Make the next commit fail after it relocated everything and before it
/// removed the journal row: none of that may survive.
#[cfg(test)]
pub fn fail_next_commit_after_relocation(message: &'static str) {
    BEFORE_JOURNAL_REMOVAL.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || bail!("{message}")));
    });
}

#[cfg(test)]
#[path = "album_move_tests.rs"]
mod tests;
