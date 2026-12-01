//! UI side of moving album folders (album-move-plan.md): dragging a folder
//! onto its new parent in the tree, the "Move to…" picker, the confirmation,
//! and the refresh of everything that referenced the folder by its old path.
//!
//! The engine does the durable work off the UI thread. This module keeps the
//! tree, the open album and the catalog-backed copies in memory in step with
//! it, and keeps the background inventory pass away from an album that is
//! half moved: a pass that walks the library between the rename and the
//! catalog commit would see the photos neither here nor there and retire
//! their analysis.

mod dialog;
mod drag;
mod picker;

pub(crate) use drag::AlbumDrag;
use drag::{PressState, TreeDrag};
pub(crate) use picker::AlbumFolderPicker;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::ScrollHandle;

use super::*;
use crate::album_move::{AlbumContents, MoveProblem};

use catalog::album_move::PendingAlbumMove;

/// How long a move waits for a cancelled inventory pass to come to a stop
/// before it refuses: a folder is never moved while a pass is running.
const INVENTORY_WAIT_BUDGET: Duration = Duration::from_secs(60);
const INVENTORY_WAIT_STEP: Duration = Duration::from_millis(50);

/// What a card says when a move would have had to wait for a change that
/// is still on its way to the catalog.
const SAVE_IN_PROGRESS: &str =
    "A change to hidden folders or selections is still being saved. Try again in a moment.";

/// The modal card a move is in, if any. One move at a time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AlbumMoveDialog {
    /// Checking the request and counting the album, on a background thread.
    /// `confirm`: ask before moving (a drop); the picker already was the
    /// explicit choice.
    Preparing {
        album: PathBuf,
        new_parent: PathBuf,
        confirm: bool,
    },
    Confirm {
        album: PathBuf,
        new_parent: PathBuf,
        contents: AlbumContents,
    },
    /// The move or rename is on. While `waiting`, a background inventory
    /// pass has been asked to stop and the job is waiting for it; nothing
    /// is touched yet.
    Running {
        album: PathBuf,
        new_parent: PathBuf,
        waiting: bool,
        renaming: bool,
    },
    /// "Move to…": choosing the album's new parent.
    Picker(AlbumFolderPicker),
    /// "Rename…": the card with the `gpui-kit` name input. `error` holds the
    /// inline refusal when the text cannot be used.
    Renaming {
        album: PathBuf,
        input: Entity<InputState>,
        error: Option<String>,
    },
    /// A move was refused or failed, or one from an earlier run could not
    /// be finished. The message says which, and what state things are in.
    Failed { message: String },
}

/// A move's cards, for the screenshot tour (REKESZ_SHOT_TOUR).
#[cfg(feature = "screenshot-tour")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TourMoveCard {
    /// The confirmation after a drop.
    Confirm,
    /// A refusal: a folder with the album's name is already there.
    Refused,
    /// The "Move to…" card at the library root.
    Picker,
    /// The "Move to…" card while a new folder is being named.
    PickerNewFolder,
    /// The rename card with a name typed in.
    Rename,
}

/// A move an earlier run left unfinished, as startup found it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UnfinishedMove {
    pub(crate) pending: PendingAlbumMove,
    /// Why it could not be resolved, when the journal repair could say.
    pub(crate) reason: Option<String>,
}

/// Everything the move feature keeps on the browser.
pub(crate) struct AlbumMoveState {
    /// The modal card, while a move is being prepared, confirmed, run or
    /// reported.
    pub(crate) dialog: Option<AlbumMoveDialog>,
    focus: FocusHandle,
    /// A journal row says the catalog does not match the disk: no inventory
    /// pass may run, and the user is told. Only a fresh read of the journal
    /// lowers it — never the outcome of a request, which can be refused
    /// before it ever looks at the journal.
    pub(crate) unresolved: bool,
    /// The dialog closed from a background thread, which has no window to
    /// hand focus back with; `render` does it.
    refocus: bool,
    /// A card was opened where no window was at hand (startup): take focus
    /// on the next frame, so that it is modal for the keyboard too.
    focus_card: bool,
    /// Identifies the request being checked, so that a result arriving
    /// after the request was replaced or closed is ignored.
    request: u64,
    /// Subscription to the active rename/picker `gpui-kit` `InputState`.
    input_subscription: Option<gpui::Subscription>,
    /// A folder being dragged over the tree.
    pub(crate) tree_drag: Option<TreeDrag>,
    /// Invalidates a pending spring-load when the hover moves on.
    spring_generation: u64,
    autoscroll_running: bool,
    /// A recursive grid over a folder on either side of a move: restart it
    /// once that folder's listing has been rescanned — and only then.
    pub(crate) restart_recursive_grid_after_load: Option<NodeId>,
    /// The "Move to…" card's folder list scroll handle.
    picker_scroll: ScrollHandle,
    /// A press on the tree, until it becomes a drag or a click.
    pub(super) press: PressState,
    /// Progress of the running move/rename, shared with the engine task.
    pub(crate) progress: Arc<crate::album_move::AlbumJobProgress>,
}

impl AlbumMoveState {
    pub(crate) fn new(focus: FocusHandle) -> Self {
        Self {
            dialog: None,
            focus,
            unresolved: false,
            refocus: false,
            focus_card: false,
            request: 0,
            input_subscription: None,
            tree_drag: None,
            spring_generation: 0,
            autoscroll_running: false,
            restart_recursive_grid_after_load: None,
            picker_scroll: ScrollHandle::new(),
            press: PressState::default(),
            progress: Arc::new(crate::album_move::AlbumJobProgress::default()),
        }
    }

    /// No inventory pass may walk the library: an album is between its
    /// rename and its catalog commit, or the catalog is known not to match
    /// the disk.
    pub(crate) fn holds_inventory(&self) -> bool {
        self.unresolved || self.is_running()
    }

    /// The album is between its rename and its catalog commit.
    pub(crate) fn is_running(&self) -> bool {
        matches!(self.dialog, Some(AlbumMoveDialog::Running { .. }))
    }

    /// Whether the running job is a rename (the card must not call it a
    /// move).
    pub(crate) fn is_renaming(&self) -> bool {
        matches!(
            self.dialog,
            Some(AlbumMoveDialog::Running { renaming: true, .. })
        )
    }

    /// A move is pending, running or being chosen. Nothing may write a path
    /// to the catalog meanwhile: a save that lands during the move would
    /// describe the folder where the album was. A save that starts before
    /// the move is refused at the start, and a retry timer can start one at
    /// any moment while a card is open — so they all wait for the card.
    pub(crate) fn holds_catalog_writers(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| !matches!(dialog, AlbumMoveDialog::Failed { .. }))
    }
}

/// Catalog-backed state the UI keeps copies of, reloaded after a move: the
/// catalog now describes the new layout.
pub(crate) struct RefreshedCatalog {
    recipes: Option<HashMap<PathBuf, catalog::RecipeEntry>>,
    hidden: Option<HashSet<PathBuf>>,
    selections: Option<BTreeMap<PathBuf, Vec<catalog::selections::AlbumSelection>>>,
}

/// What a background check of a move request found.
struct Checked {
    contents: Result<AlbumContents, MoveProblem>,
    /// Albums whose interrupted moves the engine finished on the way, as
    /// (before, after) relative to the library root.
    also_moved: Vec<(PathBuf, PathBuf)>,
    /// The catalog's copies, when the check changed the catalog.
    refreshed: Option<RefreshedCatalog>,
    unfinished: bool,
}

/// The path `path` refers to once everything below `from` lives below `to`.
/// `from` itself maps onto `to` exactly (no trailing separator).
pub(crate) fn relocated(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// `path` after a set of moves: below the first `to` whose `from` contains
/// it, or as it was.
fn relocated_by(path: &Path, moves: &[(PathBuf, PathBuf)]) -> PathBuf {
    moves
        .iter()
        .find_map(|(from, to)| relocated(path, from, to))
        .unwrap_or_else(|| path.to_path_buf())
}

impl PictureBrowser {
    /// `path` the way the user sees it: relative to the library root.
    pub(crate) fn library_label(&self, path: &Path) -> String {
        match path.strip_prefix(&self.settings.root) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative.display().to_string(),
            _ => album_move::LIBRARY_ROOT_LABEL.to_owned(),
        }
    }

    /// Where a move was headed, the way its messages name it: the new
    /// parent, and the album's path under it.
    fn move_destination(&self, album: &Path, new_parent: &Path) -> (String, String) {
        let parent = new_parent
            .strip_prefix(&self.settings.root)
            .unwrap_or(new_parent);
        (
            self.library_label(new_parent),
            parent.join(path_display_name(album)).display().to_string(),
        )
    }

    fn move_problem_message(
        &self,
        problem: &MoveProblem,
        album: &Path,
        new_parent: &Path,
    ) -> String {
        let (parent, album_path) = self.move_destination(album, new_parent);
        problem.message(
            &path_display_name(album),
            album_move::MoveDestination {
                parent: &parent,
                album_path: &album_path,
            },
        )
    }

    /// A change to paths is on its way to the catalog from the UI's copies:
    /// a move would cross it.
    fn catalog_save_in_progress(&self) -> Option<&'static str> {
        if self.hidden_save_in_flight
            || self.selections_save_in_flight
            || !self.selections_dirty.is_empty()
            || self.lightroom_import_in_flight
        {
            Some(SAVE_IN_PROGRESS)
        } else {
            None
        }
    }

    /// Start the move the user asked for. It is checked and counted on a
    /// background thread; then confirmed (a drop) or run (the picker).
    pub(crate) fn request_album_move(
        &mut self,
        album: PathBuf,
        new_parent: PathBuf,
        confirm: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_context_menu = None;
        self.selection_context_menu = None;
        self.selections_menu_open = false;
        self.album_move.request = self.album_move.request.wrapping_add(1);
        // A hidden-folder or selection save writes the UI's copy of the
        // catalog by path. One still on its way would write the album's old
        // path back over the move, and an unsaved edit would be lost under
        // the copy reloaded afterwards.
        if let Some(message) = self.catalog_save_in_progress() {
            self.fail_album_move(message.to_owned());
        } else {
            self.album_move.dialog = Some(AlbumMoveDialog::Preparing {
                album,
                new_parent,
                confirm,
            });
        }
        window.focus(&self.album_move.focus, cx);
        if let Some(AlbumMoveDialog::Preparing { .. }) = self.album_move.dialog {
            self.check_album_move(cx);
        }
        cx.notify();
    }

    fn check_album_move(&mut self, cx: &mut Context<Self>) {
        let Some(AlbumMoveDialog::Preparing {
            album, new_parent, ..
        }) = self.album_move.dialog.clone()
        else {
            return;
        };
        let request = self.album_move.request;
        let root = self.settings.root.clone();
        let hidden = self.hidden_subtrees.clone();
        let pair_preference = self.pair_preference;
        let report_root = root.clone();
        let work = self
            .work
            .start(format!("Checking {}…", path_display_name(&album)));
        let admission = self.maintenance_admission.clone();
        let broker = self.render_pipeline.broker().clone();
        let tracked = broker.track_task(
            crate::scheduler::TrackedTaskKind::AlbumMove,
            format!("Checking {}", path_display_name(&album)),
            crate::scheduler::TaskPriority::Interactive,
            crate::scheduler::TrackedTaskStatus::Queued,
            None,
        );
        let checking = cx.background_executor().spawn(async move {
            let _tracked = tracked;
            let _foreground = admission.begin_foreground_activity();
            let _disk_permit = broker.acquire(
                crate::scheduler::ResourceKind::DiskIo,
                crate::scheduler::TaskPriority::Interactive,
                &AtomicBool::new(false),
            );
            _tracked.set_status(crate::scheduler::TrackedTaskStatus::Running);
            // The engine finishes interrupted moves of other albums on the
            // way. They are committed by the time it answers, whatever the
            // answer is: the browser has to follow them.
            let inspected = album_move::inspect(&root, &album, &new_parent);
            let also_moved = inspected
                .as_ref()
                .map(|ready| ready.also_moved.clone())
                .unwrap_or_default();
            let refreshed = (!also_moved.is_empty()).then(|| RefreshedCatalog::load(&root));
            let contents = inspected
                .map(|_| album_move::scan_album_contents(&album, pair_preference, &hidden));
            // Whether a move is still unfinished is the journal's to say.
            // This request may have been refused before it ever looked.
            let journal = catalog::album_move::pending_album_moves(&root);
            Checked {
                contents,
                also_moved,
                refreshed,
                // A journal that cannot be read may hold anything.
                unfinished: journal.map(|pending| !pending.is_empty()).unwrap_or(true),
            }
        });
        cx.spawn(async move |this, cx| {
            let checked = checking.await;
            this.update(cx, |this, cx| {
                this.work.finish(work);
                // The request was replaced or closed while it was checked.
                if this.album_move.request != request
                    || !matches!(
                        this.album_move.dialog,
                        Some(AlbumMoveDialog::Preparing { .. })
                    )
                {
                    cx.notify();
                    return;
                }
                this.album_move.unresolved = checked.unfinished;
                let followed = checked
                    .also_moved
                    .iter()
                    .map(|(from, to)| (report_root.join(from), report_root.join(to)))
                    .collect::<Vec<_>>();
                if let Some(refreshed) = checked.refreshed {
                    this.reload_catalog_copies(refreshed, &followed);
                }
                this.relocate_in_browser(&followed, cx);
                let Some(AlbumMoveDialog::Preparing {
                    album,
                    new_parent,
                    confirm,
                }) = this.album_move.dialog.clone()
                else {
                    return;
                };
                match checked.contents {
                    Ok(contents) if confirm => {
                        this.album_move.dialog = Some(AlbumMoveDialog::Confirm {
                            album,
                            new_parent,
                            contents,
                        });
                    }
                    Ok(_) => this.start_album_move(album, new_parent, cx),
                    Err(problem) => {
                        this.fail_album_move(this.move_problem_message(
                            &problem,
                            &album,
                            &new_parent,
                        ));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The confirmation's "Move".
    pub(crate) fn confirm_album_move(&mut self, cx: &mut Context<Self>) {
        if let Some(AlbumMoveDialog::Confirm {
            album, new_parent, ..
        }) = self.album_move.dialog.clone()
        {
            self.start_album_move(album, new_parent, cx);
        }
    }
}

impl PictureBrowser {
    /// The move flow. Keep the steps in sync with [`Self::submit_album_rename`]
    /// — the two share the save/pass/latch/relocation contract — or better,
    /// fold them into one core when the next job kind arrives.
    fn start_album_move(&mut self, album: PathBuf, new_parent: PathBuf, cx: &mut Context<Self>) {
        // Checked when the request was made; a save may have started since
        // (the confirmation can sit open for a while). The last moment to
        // refuse without having touched anything.
        if let Some(message) = self.catalog_save_in_progress() {
            self.fail_album_move(message.to_owned());
            cx.notify();
            return;
        }
        self.album_move.dialog = Some(AlbumMoveDialog::Running {
            album: album.clone(),
            new_parent: new_parent.clone(),
            waiting: true,
            renaming: false,
        });
        // A pass that is walking the library right now has to stop before
        // the rename; none may start before the commit. Holding the card
        // "Running" is what keeps the pass and the catalog's other writers
        // back.
        self.face_inventory_cancelled.store(true, Ordering::Release);
        self.album_move.progress = Arc::new(Default::default());
        self.poll_album_job_progress(cx);
        let root = self.settings.root.clone();
        let work = self
            .work
            .start(format!("Moving {}…", path_display_name(&album)));
        // The background task takes its own copies; the report on the UI
        // thread needs these.
        let moving_album = album.clone();
        let moving_parent = new_parent.clone();
        let report_root = root.clone();
        let progress = self.album_move.progress.clone();
        let admission = self.maintenance_admission.clone();
        let broker = self.render_pipeline.broker().clone();
        cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            while this
                .update(cx, |this, _| this.face_inventory_active)
                .unwrap_or(false)
                && waited < INVENTORY_WAIT_BUDGET
            {
                cx.background_executor().timer(INVENTORY_WAIT_STEP).await;
                waited += INVENTORY_WAIT_STEP;
            }
            // A pass that was asked to stop and did not is not something to
            // move a folder under. Nothing has been touched yet.
            if this
                .update(cx, |this, _| this.face_inventory_active)
                .unwrap_or(true)
            {
                this.update(cx, |this, cx| {
                    this.work.finish(work);
                    this.fail_album_move(
                        "A background update of the library did not stop in time. Try again in a moment."
                            .to_owned(),
                    );
                    cx.notify();
                })
                .ok();
                return;
            }
            // The pass is over: from here on the folder is being moved.
            this.update(cx, |this, cx| {
                if let Some(AlbumMoveDialog::Running { waiting, .. }) =
                    this.album_move.dialog.as_mut()
                {
                    *waiting = false;
                }
                cx.notify();
            })
            .ok();
            let moving_label = format!("Moving {}", path_display_name(&moving_album));
            let moving = cx.background_executor().spawn(async move {
                let tracked = broker.track_task(
                    crate::scheduler::TrackedTaskKind::AlbumMove,
                    moving_label,
                    crate::scheduler::TaskPriority::Interactive,
                    crate::scheduler::TrackedTaskStatus::Queued,
                    None,
                );
                let _foreground = admission.begin_foreground_activity();
                let _disk_permit = broker.acquire(
                    crate::scheduler::ResourceKind::DiskIo,
                    crate::scheduler::TaskPriority::Interactive,
                    &AtomicBool::new(false),
                );
                tracked.set_status(crate::scheduler::TrackedTaskStatus::Running);
                let mut recovered = Vec::new();
                let moved = album_move::perform_reporting(
                    &root,
                    &moving_album,
                    &moving_parent,
                    &mut recovered,
                    Some(&progress),
                );
                // The journal once the engine is done decides whether a
                // move is still unfinished.
                let unfinished = catalog::album_move::pending_album_moves(&root)
                    .map(|pending| !pending.is_empty())
                    .unwrap_or(true);
                let refreshed = RefreshedCatalog::load(&root);
                (moved, recovered, unfinished, refreshed)
            });
            let (moved, recovered, unfinished, refreshed) = moving.await;
            this.update(cx, |this, cx| {
                this.work.finish(work);
                this.album_move.unresolved = unfinished;
                // Albums whose interrupted moves the engine finished on the
                // way, and the album itself when it moved.
                let mut moved_paths = recovered
                    .iter()
                    .map(|(from, to)| (report_root.join(from), report_root.join(to)))
                    .collect::<Vec<_>>();
                if let Ok(outcome) = &moved {
                    moved_paths.push((
                        report_root.join(&outcome.from),
                        report_root.join(&outcome.to),
                    ));
                }
                this.reload_catalog_copies(refreshed, &moved_paths);
                this.relocate_in_browser(&moved_paths, cx);
                match moved {
                    Ok(_) => {
                        this.album_move.dialog = None;
                        this.album_move.refocus = true;
                    }
                    Err(problem) => {
                        this.fail_album_move(
                            this.move_problem_message(&problem, &album, &new_parent),
                        );
                    }
                }
                // The card no longer holds them back.
                this.flush_selections_saves(cx);
                this.resume_face_inventory(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn fail_album_move(&mut self, message: String) {
        trace::slow_event(&format!("album move: {message}"));
        self.album_move.dialog = Some(AlbumMoveDialog::Failed { message });
    }

    /// Close the card and hand focus back to the tree. Nothing to cancel:
    /// a running move has no buttons.
    pub(crate) fn dismiss_album_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.album_move.is_running() {
            return;
        }
        self.album_move.dialog = None;
        window.focus(&self.tree_focus, cx);
        // Saves that waited for the card may run now, and a pass the card
        // kept back is due.
        self.flush_selections_saves(cx);
        self.resume_face_inventory(cx);
        cx.notify();
    }

    /// A card held the inventory back, or a move cancelled a pass and then
    /// failed: nothing is in the way any more, so catch up.
    fn resume_face_inventory(&mut self, cx: &mut Context<Self>) {
        if !self.album_move.holds_inventory()
            && should_start_automatic_face_inventory(&self.settings)
            && !self.face_analysis_paused
        {
            self.schedule_live_face_inventory_refresh(cx);
        }
    }

    /// Moves an earlier run left unfinished, as startup found them. They
    /// are why face-analysis updates are paused. The user is told on a card
    /// that takes the keyboard, and the pause stays on screen for as long as
    /// it lasts.
    pub(crate) fn announce_unfinished_moves(
        &mut self,
        unfinished: &[UnfinishedMove],
        cx: &mut Context<Self>,
    ) {
        self.album_move.unresolved = !unfinished.is_empty();
        if unfinished.is_empty() {
            return;
        }
        let rows = unfinished
            .iter()
            .map(|unfinished| match &unfinished.reason {
                Some(reason) => format!("{} — {reason}", unfinished.pending.describe()),
                None => unfinished.pending.describe(),
            })
            .collect::<Vec<_>>()
            .join("; ");
        let trace_log = self.settings.cache_root.join("trace.log");
        self.fail_album_move(format!(
            "An interrupted folder move could not be finished: {rows}. Face-analysis updates are paused until it is. Connect the disk the folder belongs to and restart Rekesz; if that does not clear it, the trace log ({}) says why.",
            trace_log.display()
        ));
        // There is no window here to focus the card with; the next frame
        // does it, so that the card is modal for the keyboard too.
        self.album_move.focus_card = true;
        cx.notify();
    }

    /// A move is unfinished: the pause it causes is shown until it is over.
    pub(crate) fn album_move_unfinished(&self) -> bool {
        self.album_move.unresolved
    }

    /// Tick the Running card twice a second so the progress bar tracks the
    /// engine's catalog rewrite; stops once the job is over.
    fn poll_album_job_progress(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let running = this
                    .update(cx, |this, _| {
                        matches!(
                            this.album_move.dialog,
                            Some(AlbumMoveDialog::Running { .. })
                        )
                    })
                    .unwrap_or(false);
                if !running {
                    return;
                }
                this.update(cx, |_, cx| cx.notify()).ok();
            }
        })
        .detach();
    }

    /// The progress snapshot the Running card renders: (renaming, done,
    /// total), when the catalog phase is under way.
    pub(crate) fn album_job_progress(&self) -> Option<(bool, usize, usize)> {
        let progress = &self.album_move.progress;
        let phase = progress.phase.load(Ordering::Acquire);
        if phase != crate::album_move::JOB_PHASE_CATALOG {
            return None;
        }
        let total = progress.total.load(Ordering::Acquire);
        if total == 0 {
            return None;
        }
        let done = progress.done.load(Ordering::Acquire).min(total);
        Some((self.album_move.is_renaming(), done, total))
    }

    fn album_move_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The card is modal: nothing behind it may act on a key.
        if event.keystroke.key != "escape" {
            return;
        }
        cx.stop_propagation();
        self.handle_album_move_escape(window, cx);
    }

    pub(crate) fn handle_album_move_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Esc backs out of the innermost state first: a folder name being
        // typed in either card, then the card.
        if self.album_folder_picker_dismiss_new_folder(window, cx) {
            return;
        }
        let rename_input = match &self.album_move.dialog {
            Some(AlbumMoveDialog::Renaming { input, .. }) => Some(input.clone()),
            _ => None,
        };
        if let Some(input) = rename_input
            && !input.read(cx).value().is_empty()
        {
            // Esc on a rename input with text empties it first, as a text
            // field does.
            input.update(cx, |state, cx| state.set_value("", window, cx));
            if let Some(AlbumMoveDialog::Renaming { error, .. }) = self.album_move.dialog.as_mut() {
                *error = None;
            }
            cx.notify();
            return;
        }
        self.dismiss_album_move(window, cx);
    }

    /// The catalog now describes the new layout: bring the copies the UI
    /// keeps in memory along. A copy that could not be reloaded keeps what
    /// it had, moved to the new paths — a stale copy that is saved back
    /// would undo the move in the catalog.
    fn reload_catalog_copies(&mut self, refreshed: RefreshedCatalog, moved: &[(PathBuf, PathBuf)]) {
        let RefreshedCatalog {
            recipes,
            hidden,
            selections,
        } = refreshed;
        self.recipes = match (recipes, self.recipes.take()) {
            (Some(recipes), _) => Some(Arc::new(recipes)),
            (None, previous) => previous.map(|recipes| Arc::new(relocate_recipes(&recipes, moved))),
        };
        if hidden.is_some() {
            self.hidden_subtrees_loaded = true;
        }
        let hidden = hidden.unwrap_or_else(|| relocate_set(&self.hidden_subtrees, moved));
        self.hidden_subtrees = hidden;
        if selections.is_some() {
            self.selections_loaded = true;
        }
        self.selections =
            selections.unwrap_or_else(|| relocate_selections(&self.selections, moved));
    }
}

impl PictureBrowser {
    /// Make the browser agree with the moves the engine completed: every
    /// path below an album's old location now lives below its new one.
    fn relocate_in_browser(&mut self, moved: &[(PathBuf, PathBuf)], cx: &mut Context<Self>) {
        if moved.is_empty() {
            return;
        }
        // Where the selection and the grid stand after the moves.
        let selected_inside = moved
            .iter()
            .any(|(from, _)| self.model.node(self.selected).path.starts_with(from));
        // A recursive grid over a moved folder, over a folder containing
        // one, or over the folder one moved into collected paths that
        // changed.
        let recursive = self.recursive_grid.as_ref().is_some_and(|grid| {
            let grid_root = self.model.node(grid.root).path.clone();
            moved.iter().any(|(from, to)| {
                grid_root.starts_with(from)
                    || from.starts_with(&*grid_root)
                    || to.starts_with(&grid_root)
            })
        });
        if recursive && let Some(grid) = self.recursive_grid.take() {
            grid.cancelled.store(true, Ordering::Release);
            self.reset_grid_prediction();
        }
        // Capture times were being read from the old paths: a result that
        // arrived now would be filed under paths that no longer exist.
        let enriched = self.metadata_load.as_ref().map(|(node, _, _)| *node);
        if enriched.is_some() {
            self.cancel_metadata_enrichment();
        }

        // Node ids stay what they were, so the selection, the expanded set,
        // the breadcrumbs and the map's fitted folder all keep pointing at
        // the same folders. A listing that was still being read when the
        // folder moved would come back for the old paths: it is read again.
        let mut restarted = Vec::new();
        for (from, to) in moved {
            for node in self.model.relocate_subtree(from, to) {
                if matches!(
                    self.model.node(node).contents,
                    discovery::DirectoryContents::Loading(_)
                ) {
                    self.model.invalidate(node);
                    restarted.push(node);
                }
            }
        }

        self.recent_face_assets = self
            .recent_face_assets
            .iter()
            .map(|path| relocated_by(path, moved))
            .collect();
        match &mut self.main_view {
            MainView::Dir(path, _) => *path = relocated_by(path, moved),
            MainView::Image(state) => state.path = relocated_by(&state.path, moved),
        }
        self.viewer_paths = self.viewer_paths.take().map(|paths| {
            paths
                .into_iter()
                .map(|path| relocated_by(&path, moved))
                .collect()
        });
        // Selection saves waiting for a retry name an old path.
        self.selections_dirty = self
            .selections_dirty
            .iter()
            .map(|directory| relocated_by(directory, moved))
            .collect();
        self.selections_save_retries = std::mem::take(&mut self.selections_save_retries)
            .into_iter()
            .map(|(directory, retries)| (relocated_by(&directory, moved), retries))
            .collect();

        // The listings that changed: an album left one parent and joined
        // another. A folder still being read is re-read regardless, so a
        // scan that started before the move cannot come back for the old
        // paths and plant a phantom album under both parents.
        let mut rescanned = Vec::new();
        for (from, to) in moved {
            for end in [from.parent(), to.parent()].into_iter().flatten() {
                let parent = end.to_path_buf();
                if !rescanned.contains(&parent) {
                    rescanned.push(parent);
                }
            }
        }
        let selected = self.model.node(self.selected).path.to_path_buf();
        if recursive && !selected_inside && !rescanned.contains(&selected) {
            // The recursive grid's collection is stale, and its folder is
            // not one of the parents: re-read it too, so that the restart
            // below actually happens.
            rescanned.push(selected);
        }
        for directory in &rescanned {
            if let Some(node) = self.model.node_id(directory) {
                self.model.invalidate(node);
                self.ensure_directory_loaded(node, DirectoryScanPriority::Interactive, cx);
                restarted.retain(|restarted| *restarted != node);
            }
        }
        for node in restarted {
            self.ensure_directory_loaded(node, DirectoryScanPriority::Interactive, cx);
        }

        if recursive {
            if selected_inside {
                // The album's own listing moved with it; only the collection
                // is stale.
                self.start_recursive_grid(cx);
            } else {
                // Restarted by the completion of the open folder's fresh
                // load — which the rescan above started.
                self.album_move.restart_recursive_grid_after_load = Some(self.selected);
            }
        }
        if !selected_inside {
            // The open folder's listing is being replaced; positions in it
            // may not line up.
            self.saved_selection = ImageSelection::default();
            if let MainView::Dir(_, selection) = &mut self.main_view {
                *selection = ImageSelection::default();
            }
        }
        // One enrichment runs at a time: the open album first, else the one
        // that was interrupted above.
        if selected_inside {
            self.start_metadata_enrichment(self.selected, cx);
        } else if let Some(node) = enriched {
            self.start_metadata_enrichment(node, cx);
        }
        if self.directory_view_mode == DirectoryViewMode::Map {
            self.map_card = None;
            self.clear_render_scope(MAP_CARD_SCOPE);
            self.map_pending_fit = Some(self.selected);
            self.request_map_render(cx);
        }
        if self.directory_view_mode == DirectoryViewMode::People {
            self.refresh_people_page(cx);
        }
        self.rebuild_visible();
    }

    /// Show one of a move's cards the way a drag or a click leaves it, for
    /// the screenshot tour. Nothing is moved, made or written.
    #[cfg(feature = "screenshot-tour")]
    pub(crate) fn tour_show_album_move_card(
        &mut self,
        card: TourMoveCard,
        album: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_parent = self.settings.root.clone();
        match card {
            TourMoveCard::Confirm => {
                self.album_move.dialog = Some(AlbumMoveDialog::Confirm {
                    album,
                    new_parent,
                    contents: AlbumContents {
                        photos: 1284,
                        subfolders: 6,
                        unreadable: 0,
                    },
                });
                window.focus(&self.album_move.focus, cx);
            }
            TourMoveCard::Refused => {
                let message =
                    self.move_problem_message(&MoveProblem::NameTaken, &album, &new_parent);
                self.fail_album_move(message);
                window.focus(&self.album_move.focus, cx);
            }
            TourMoveCard::Picker | TourMoveCard::PickerNewFolder => {
                self.open_album_folder_picker(album, window, cx);
                if card == TourMoveCard::PickerNewFolder {
                    self.open_album_folder_picker_new_folder("Archive 2024", window, cx);
                }
            }
            TourMoveCard::Rename => {
                self.open_album_rename_dialog(album, "Archive 2024", window, cx);
            }
        }
        cx.notify();
    }

    /// Whether the tour's "Move to…" card has read the folder it shows.
    #[cfg(feature = "screenshot-tour")]
    pub(crate) fn tour_album_move_card_ready(&self) -> bool {
        match &self.album_move.dialog {
            Some(AlbumMoveDialog::Picker(picker)) => picker.is_read(),
            Some(_) => true,
            None => false,
        }
    }
}

impl RefreshedCatalog {
    /// Read the catalog's path-keyed state: what a move just rewrote.
    fn load(root: &Path) -> Self {
        fn keep<T>(what: &str, loaded: anyhow::Result<T>) -> Option<T> {
            match loaded {
                Ok(value) => Some(value),
                Err(error) => {
                    // The move itself is complete and durable; a copy that
                    // stays stale is a lesser problem, but one to know about.
                    trace::slow_event(&format!(
                        "album move: the catalog was updated, but {what} could not be reloaded: {error:#}"
                    ));
                    None
                }
            }
        }
        Self {
            recipes: keep("develop recipes", catalog::load_recipes(root)),
            hidden: keep("hidden folders", catalog::load_hidden_subtrees(root)),
            selections: keep(
                "selections",
                catalog::selections::load_album_selections(root),
            ),
        }
    }
}

/// Develop recipes after a set of moves; entries elsewhere stay.
fn relocate_recipes(
    recipes: &HashMap<PathBuf, catalog::RecipeEntry>,
    moved: &[(PathBuf, PathBuf)],
) -> HashMap<PathBuf, catalog::RecipeEntry> {
    recipes
        .iter()
        .map(|(path, entry)| (relocated_by(path, moved), entry.clone()))
        .collect()
}

/// Hidden-subtree roots after a set of moves; roots elsewhere stay.
fn relocate_set(set: &HashSet<PathBuf>, moved: &[(PathBuf, PathBuf)]) -> HashSet<PathBuf> {
    set.iter().map(|path| relocated_by(path, moved)).collect()
}

/// Selections after a set of moves; albums elsewhere keep theirs.
fn relocate_selections(
    selections: &BTreeMap<PathBuf, Vec<catalog::selections::AlbumSelection>>,
    moved: &[(PathBuf, PathBuf)],
) -> BTreeMap<PathBuf, Vec<catalog::selections::AlbumSelection>> {
    selections
        .iter()
        .map(|(directory, selections)| (relocated_by(directory, moved), selections.clone()))
        .collect()
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

impl PictureBrowser {
    /// The context menu's "Rename…": the card with a `gpui-kit` name input.
    pub(crate) fn request_album_rename(
        &mut self,
        album: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_album_rename_dialog(album, "", window, cx);
    }

    fn open_album_rename_dialog(
        &mut self,
        album: PathBuf,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_context_menu = None;
        self.selection_context_menu = None;
        self.selections_menu_open = false;
        let input = ui::new_input_state(window, cx, "Folder name", initial, false);
        self.album_move.input_subscription = Some(cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let current = input.read(cx).value().to_string();
                    if current.contains('/') || current.contains('\\') {
                        let cleaned: String = current
                            .chars()
                            .filter(|ch| *ch != '/' && *ch != '\\')
                            .collect();
                        input.update(cx, |state, cx| state.set_value(cleaned, window, cx));
                        if let Some(AlbumMoveDialog::Renaming { error, .. }) =
                            this.album_move.dialog.as_mut()
                        {
                            *error = Some("Folder names can't contain “/” or “\\”.".to_owned());
                        }
                    } else if let Some(AlbumMoveDialog::Renaming { error, .. }) =
                        this.album_move.dialog.as_mut()
                    {
                        *error = None;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let (album, typed) = this.album_rename_draft(cx);
                    this.submit_album_rename(album, typed, cx);
                }
                _ => {}
            },
        ));
        input.read(cx).focus_handle(cx).focus(window, cx);
        self.album_move.dialog = Some(AlbumMoveDialog::Renaming {
            album,
            input,
            error: None,
        });
        cx.notify();
    }

    /// The rename card's "Rename": run the engine with the typed name.
    /// The rename flow. Keep the steps in sync with
    /// [`Self::start_album_move`] — the two share the save/pass/latch/
    /// relocation contract — or better, fold them into one core when the
    /// next job kind arrives.
    fn submit_album_rename(&mut self, album: PathBuf, typed: String, cx: &mut Context<Self>) {
        let name = typed.trim().to_owned();
        if name.is_empty() {
            if let Some(AlbumMoveDialog::Renaming { error, .. }) = self.album_move.dialog.as_mut() {
                *error = Some("Type a folder name.".to_owned());
            }
            cx.notify();
            return;
        }
        // The synchronous refusals come back inline: the user corrects the
        // name instead of dismissing a card.
        if let Err(problem) = album_move::check_rename_name(&self.settings.root, &album, &name) {
            let parent = album.parent().unwrap_or(Path::new(""));
            let album_path = parent.join(&name);
            let parent_label = self.library_label(parent);
            let message = problem.message(
                &name,
                album_move::MoveDestination {
                    parent: &parent_label,
                    album_path: &album_path.display().to_string(),
                },
            );
            if let Some(AlbumMoveDialog::Renaming { error, .. }) = self.album_move.dialog.as_mut() {
                *error = Some(message);
            }
            cx.notify();
            return;
        }
        // Checked when the card is submitted: a save may have started while
        // it sat open.
        if let Some(message) = self.catalog_save_in_progress() {
            self.fail_album_move(message.to_owned());
            cx.notify();
            return;
        }
        self.album_move.dialog = Some(AlbumMoveDialog::Running {
            album: album.clone(),
            new_parent: album.parent().unwrap_or(Path::new("")).to_path_buf(),
            waiting: true,
            renaming: true,
        });
        self.face_inventory_cancelled.store(true, Ordering::Release);
        self.album_move.progress = Arc::new(Default::default());
        self.poll_album_job_progress(cx);
        let root = self.settings.root.clone();
        let report_root = root.clone();
        let album_name = path_display_name(&album);
        let parent_label = self.library_label(album.parent().unwrap_or(Path::new("")));
        let work = self
            .work
            .start(format!("Renaming {}…", path_display_name(&album)));
        let renaming_album = album.clone();
        let renaming_name = name.clone();
        let progress = self.album_move.progress.clone();
        let admission = self.maintenance_admission.clone();
        let broker = self.render_pipeline.broker().clone();
        cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            while this
                .update(cx, |this, _| this.face_inventory_active)
                .unwrap_or(false)
                && waited < INVENTORY_WAIT_BUDGET
            {
                cx.background_executor().timer(INVENTORY_WAIT_STEP).await;
                waited += INVENTORY_WAIT_STEP;
            }
            if this
                .update(cx, |this, _| this.face_inventory_active)
                .unwrap_or(true)
            {
                this.update(cx, |this, cx| {
                    this.work.finish(work);
                    this.fail_album_move(
                        "A background update of the library did not stop in time. Try again in a moment."
                            .to_owned(),
                    );
                    cx.notify();
                })
                .ok();
                return;
            }
            this.update(cx, |this, cx| {
                if let Some(AlbumMoveDialog::Running { waiting, .. }) =
                    this.album_move.dialog.as_mut()
                {
                    *waiting = false;
                }
                cx.notify();
            })
            .ok();
            let renaming_label = format!("Renaming {}", path_display_name(&renaming_album));
            let renaming = cx.background_executor().spawn(async move {
                let tracked = broker.track_task(
                    crate::scheduler::TrackedTaskKind::AlbumMove,
                    renaming_label,
                    crate::scheduler::TaskPriority::Interactive,
                    crate::scheduler::TrackedTaskStatus::Queued,
                    None,
                );
                let _foreground = admission.begin_foreground_activity();
                let _disk_permit = broker.acquire(
                    crate::scheduler::ResourceKind::DiskIo,
                    crate::scheduler::TaskPriority::Interactive,
                    &AtomicBool::new(false),
                );
                tracked.set_status(crate::scheduler::TrackedTaskStatus::Running);
                let mut recovered = Vec::new();
                let renamed = album_move::rename_reporting(
                    &root,
                    &renaming_album,
                    &renaming_name,
                    &mut recovered,
                    Some(&progress),
                );
                // The journal once the engine is done decides whether a move
                // is still unfinished.
                let unfinished = catalog::album_move::pending_album_moves(&root)
                    .map(|pending| !pending.is_empty())
                    .unwrap_or(true);
                let refreshed = RefreshedCatalog::load(&root);
                (renamed, recovered, unfinished, refreshed)
            });
            let (renamed, recovered, unfinished, refreshed) = renaming.await;
            this.update(cx, |this, cx| {
                this.work.finish(work);
                this.album_move.unresolved = unfinished;
                let mut moved_paths = recovered
                    .iter()
                    .map(|(from, to)| (report_root.join(from), report_root.join(to)))
                    .collect::<Vec<_>>();
                if let Ok(outcome) = &renamed {
                    moved_paths.push((
                        report_root.join(&outcome.from),
                        report_root.join(&outcome.to),
                    ));
                }
                this.reload_catalog_copies(refreshed, &moved_paths);
                this.relocate_in_browser(&moved_paths, cx);
                match renamed {
                    Ok(_) => {
                        this.album_move.dialog = None;
                        this.album_move.refocus = true;
                    }
                    Err(problem) => {
                        // The refusal names the folder the album would have
                        // had: the same parent, the typed name. `NameTaken`
                        // speaks of that name, not of the album's old one.
                        let typed = album_move::MoveProblem::NameTaken;
                        let album_named_as_typed = if problem == typed {
                            name.clone()
                        } else {
                            album_name.clone()
                        };
                        let album_path = report_root
                            .join(&album)
                            .parent()
                            .unwrap_or(Path::new(""))
                            .join(&name);
                        this.fail_album_move(problem.message(
                            &album_named_as_typed,
                            album_move::MoveDestination {
                                parent: &parent_label,
                                album_path: &album_path
                                    .strip_prefix(&report_root)
                                    .unwrap_or(&album_path)
                                    .display()
                                    .to_string(),
                            },
                        ));
                    }
                }
                this.flush_selections_saves(cx);
                this.resume_face_inventory(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}
