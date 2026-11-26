//! Moving an album by dragging it in the tree, driven the way a user does
//! it: real mouse events on the tree's rows, the confirmation card, and
//! what the browser and the catalog look like afterwards.

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use gpui::{Bounds, Entity, Modifiers, MouseButton, Pixels, Point, px};
use test_r::test;

use super::*;
use crate::album_move_view::drag::DropTarget;
use crate::tests::{double_click, gpui_test_config, scaled_budget, write_photo_stub};

#[path = "tests/drag.rs"]
mod drag;
#[path = "tests/picker.rs"]
mod picker;
#[path = "tests/rename.rs"]
mod rename;

/// A library with an analyzed album: `trips` holds one photo and the empty
/// subfolder `italy`; `archive` and `other` are empty.
struct Library {
    root: tempfile::TempDir,
    cache: tempfile::TempDir,
}

impl Library {
    fn new() -> Self {
        let library = Self {
            root: tempfile::tempdir().unwrap(),
            cache: tempfile::tempdir().unwrap(),
        };
        let root = library.root();
        fs::create_dir_all(root.join("trips/italy")).unwrap();
        fs::create_dir_all(root.join("archive")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        write_photo_stub(root, "trips/a", 47.5, 19.05);
        catalog::initialize_test_catalog(root).unwrap();
        seed_asset(root, 1, "trips/a.jpg");
        library
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    fn join(&self, relative: &str) -> PathBuf {
        self.root().join(relative)
    }
}

fn seed_asset(root: &Path, id: i64, relative: &str) {
    rusqlite::Connection::open(catalog::catalog_path(root))
        .unwrap()
        .execute(
            "INSERT INTO assets(id, relative_path, scope_key) VALUES(?1, ?2, ?3)",
            rusqlite::params![
                id,
                catalog::encode_relative_path(Path::new(relative)).unwrap(),
                catalog::scope_key(Path::new(relative)).unwrap()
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

fn open<'a>(
    test: &'a mut gpui::TestAppContext,
    library: &Library,
) -> (Entity<PictureBrowser>, &'a mut gpui::VisualTestContext) {
    test.update(bind_picture_browser_keys);
    let config = gpui_test_config(library.root(), library.cache.path());
    let (view, cx) = test.add_window_view(|_, cx| PictureBrowser::new(&config, cx));
    cx.run_until_parked();
    (view, cx)
}

/// Pump until `condition` holds, while real background threads do the work.
/// `debug_bounds` takes a `&'static str`; selectors built at run time are
/// kept for the rest of the test.
fn bounds_of(cx: &mut gpui::VisualTestContext, selector: String) -> Option<Bounds<Pixels>> {
    cx.debug_bounds(Box::leak(selector.into_boxed_str()))
}

fn wait_until(
    cx: &mut gpui::VisualTestContext,
    mut condition: impl FnMut(&mut gpui::VisualTestContext) -> bool,
    what: &str,
) {
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(30));
    loop {
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn wait_for(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    ready: impl Fn(&PictureBrowser) -> bool,
    what: &str,
) {
    wait_until(cx, |cx| view.read_with(&*cx, |view, _| ready(view)), what);
}

fn row_index(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    path: &str,
) -> Option<usize> {
    view.read_with(&*cx, |view, _| {
        // The "Hidden" heading is not a folder and has no node to look up.
        view.visible.iter().position(|row| {
            row.node != HIDDEN_NODE && view.model.node(row.node).path.ends_with(path)
        })
    })
}

/// The on-screen bounds of the tree row showing the folder at `path`,
/// once it is listed.
fn row_of(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    path: &str,
) -> Bounds<Pixels> {
    fn drawn(
        view: &Entity<PictureBrowser>,
        cx: &mut gpui::VisualTestContext,
        path: &str,
    ) -> Option<Bounds<Pixels>> {
        let index = row_index(view, cx, path)?;
        bounds_of(cx, format!("#directory-{index}"))
    }
    wait_until(
        cx,
        |cx| drawn(view, cx, path).is_some(),
        &format!("a tree row for {path}"),
    );
    drawn(view, cx, path).unwrap()
}

/// Click a row (which selects the folder and focuses the tree) and expand
/// it with the keyboard.
fn expand(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext, path: &str) {
    let row = row_of(view, cx, path);
    cx.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
}

fn dialog(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
) -> Option<AlbumMoveDialog> {
    view.read_with(&*cx, |view, _| view.album_move.dialog.clone())
}

fn selected_path(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext) -> PathBuf {
    view.read_with(&*cx, |view, _| {
        view.model.node(view.selected).path.to_path_buf()
    })
}

/// Press on a folder row and move past gpui's drag threshold, still over
/// it: the drag begins.
fn grab(cx: &mut gpui::VisualTestContext, row: Bounds<Pixels>) {
    cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(row.center().x + px(4.0), row.center().y + px(4.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
}

/// Carry the grabbed folder to `to` and redraw, so that what is under the
/// cursor is current.
fn carry(cx: &mut gpui::VisualTestContext, to: Point<Pixels>) {
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn release(cx: &mut gpui::VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn click(cx: &mut gpui::VisualTestContext, selector: &str) {
    let bounds =
        bounds_of(cx, selector.to_owned()).unwrap_or_else(|| panic!("{selector} is not on screen"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Click the tree row showing the folder at `path`.
fn click_row(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext, path: &str) {
    let row = row_of(view, cx, path);
    cx.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Drag the folder at `from` out of its row and let go at `at`.
fn drop_row_at(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    from: &str,
    at: Point<Pixels>,
) {
    let row = row_of(view, cx, from);
    grab(cx, row);
    carry(cx, at);
    release(cx, at);
    settle_card(view, cx);
}

/// A request is checked on a background thread; the card that answers it is
/// the confirmation or the refusal, never the "checking" one.
fn settle_card(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext) {
    wait_for(
        view,
        cx,
        |view| {
            !matches!(
                view.album_move.dialog,
                Some(AlbumMoveDialog::Preparing { .. })
            )
        },
        "the drop to be checked",
    );
}

/// Drag the folder at `from` and drop it on the row showing `onto`.
fn drop_onto(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    from: &str,
    onto: &str,
) {
    let at = row_of(view, cx, onto).center();
    drop_row_at(view, cx, from, at);
}

/// What `trips` holds as far as the grid is concerned: one photo in one
/// subfolder.
fn library_contents() -> album_move::AlbumContents {
    album_move::AlbumContents {
        photos: 1,
        subfolders: 1,
        ..album_move::AlbumContents::default()
    }
}

fn confirm_and_finish(
    library: &Library,
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
) {
    confirm_with(library, view, cx, library_contents());
    finish(view, cx);
}

/// Answer the confirmation, having checked what it says will move.
fn confirm_with(
    library: &Library,
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    contents: album_move::AlbumContents,
) {
    assert_eq!(
        dialog(view, cx),
        Some(AlbumMoveDialog::Confirm {
            album: library.join("trips"),
            new_parent: library.join("archive"),
            contents,
        })
    );
}

/// The confirmation has been answered: wait for the move to be over.
fn finish(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext) {
    click(cx, "#album-move-confirm");
    wait_for(
        view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the move to finish",
    );
}

#[gpui::test]
fn gpui_tree_drop_moves_the_album_once_confirmed(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    drop_onto(&view, cx, "trips", "archive");
    assert_eq!(
        dialog(&view, cx).map(|dialog| matches!(dialog, AlbumMoveDialog::Confirm { .. })),
        Some(true),
        "a drop asks before it moves anything"
    );
    assert!(library.join("trips/a.jpg").is_file());
    // Until the answer the drop is already over: nothing is highlighted.
    assert!(view.read_with(&*cx, |view, _| view.album_move.tree_drag.is_none()));

    confirm_and_finish(&library, &view, cx);

    assert!(library.join("archive/trips/a.jpg").is_file());
    assert!(!library.join("trips").exists());
    assert!(library.join("archive/trips/italy").is_dir());
    // The catalog follows the folder, asset ids and all.
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("archive/trips/a.jpg"))]
    );
    assert!(
        catalog::album_move::pending_album_moves(library.root())
            .unwrap()
            .is_empty()
    );
    // So does the tree: the album is listed under its new parent.
    expand(&view, cx, "archive");
    row_of(&view, cx, "archive/trips");
    assert_eq!(row_index(&view, cx, "trips"), Some(2));
    // The focus the card held goes back to the tree: the keys work.
    cx.simulate_keystrokes("down");
    assert_eq!(selected_path(&view, cx), library.join("archive/trips"));
}

#[gpui::test]
fn gpui_tree_drop_keeps_the_open_album_with_its_selections_and_hidden_folders(
    cx: &mut gpui::TestAppContext,
) {
    use catalog::selections::{AlbumSelection, save_album_selections};
    use std::collections::HashSet;

    let library = Library::new();
    let root = library.root().to_path_buf();
    save_album_selections(
        &root,
        &root.join("trips"),
        &[AlbumSelection {
            name: "picks".to_owned(),
            members: vec![root.join("trips/a.jpg")],
            created_at: "2020-01-01".to_owned(),
        }],
    )
    .unwrap();
    catalog::save_hidden_subtrees(&root, &HashSet::from([root.join("trips/italy")])).unwrap();
    let (view, cx) = open(cx, &library);
    // The album is open in the grid when it is moved.
    click_row(&view, cx, "trips");
    wait_until(
        cx,
        |cx| cx.debug_bounds("#thumbnail-0").is_some(),
        "the grid",
    );
    let trips = view.read_with(&*cx, |view, _| view.selected);
    wait_for(
        &view,
        cx,
        |view| view.hidden_subtrees_loaded,
        "hidden folders",
    );

    drop_onto(&view, cx, "trips", "archive");
    confirm_with(
        &library,
        &view,
        cx,
        album_move::AlbumContents {
            photos: 1,
            ..album_move::AlbumContents::default()
        },
    );
    finish(&view, cx);

    view.read_with(&*cx, |view, _| {
        // The same node, still selected, now at its new path: the album
        // the user was looking at did not close.
        assert_eq!(view.selected, trips);
        assert!(
            view.model
                .node(view.selected)
                .path
                .ends_with("archive/trips")
        );
        assert!(matches!(
            &view.main_view,
            MainView::Dir(path, _) if *path == root.join("archive/trips")
        ));
        assert_eq!(
            view.model.loaded(view.selected).unwrap().images,
            vec![root.join("archive/trips/a.jpg")]
        );
        assert!(view.album_move.tree_drag.is_none());
        // Catalog-backed copies were reloaded, so they describe the new layout.
        assert_eq!(
            view.selections[&root.join("archive/trips")][0].members,
            vec![root.join("archive/trips/a.jpg")]
        );
        assert!(!view.selections.contains_key(&root.join("trips")));
        assert_eq!(
            view.hidden_subtrees,
            HashSet::from([root.join("archive/trips/italy")])
        );
        assert!(!view.expanded.contains(&view.selected));
    });
    // The grid shows the photo from where it is now.
    wait_until(
        cx,
        |cx| cx.debug_bounds("#thumbnail-0").is_some(),
        "the grid again",
    );
    assert!(view.read_with(&*cx, |view, _| view.viewer_paths.is_none()));
}

#[gpui::test]
fn gpui_tree_drop_on_its_own_parent_is_a_silent_no_op(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    expand(&view, cx, "trips");
    let italy = row_of(&view, cx, "trips/italy");
    let trips = row_of(&view, cx, "trips");

    // `italy` sits right below `trips`: its center is below, so the drop
    // lands on the row above only when aimed at it.
    grab(cx, italy);
    carry(cx, point(italy.center().x, trips.center().y));
    assert_eq!(
        hover(&view, cx),
        Some(DropTarget::NoOp(node_of(&view, cx, "trips")))
    );
    release(cx, point(italy.center().x, trips.center().y));

    assert_eq!(dialog(&view, cx), None, "nothing to ask, nothing to report");
    assert!(view.read_with(&*cx, |view, _| view.album_move.tree_drag.is_none()));
    assert!(library.join("trips/italy").is_dir());
    assert!(!library.join("italy").exists());
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("trips/a.jpg"))]
    );
}

#[gpui::test]
fn gpui_cancelling_the_confirmation_leaves_everything_where_it_was(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    drop_onto(&view, cx, "trips", "archive");
    click(cx, "#album-move-cancel");
    assert_eq!(dialog(&view, cx), None);
    assert!(library.join("trips/a.jpg").is_file());
    assert!(!library.join("archive/trips").exists());
    assert!(
        catalog::album_move::pending_album_moves(library.root())
            .unwrap()
            .is_empty()
    );

    drop_onto(&view, cx, "trips", "archive");
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Confirm { .. })
    ));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);
    assert!(library.join("trips/a.jpg").is_file());
    // Esc did not leak into the tree or the grid behind the card.
    assert!(!library.join("archive/trips").exists());
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("trips/a.jpg"))]
    );
}

#[gpui::test]
fn gpui_tree_drop_reports_a_destination_that_is_taken_on_disk(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    fs::create_dir_all(library.join("archive/trips")).unwrap();
    let (view, cx) = open(cx, &library);

    drop_onto(&view, cx, "trips", "archive");

    assert_eq!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Failed {
            message: "A folder named “trips” already exists in “archive”.".to_owned()
        })
    );
    assert!(cx.debug_bounds("#album-move-dialog").is_some());
    assert!(library.join("trips/a.jpg").is_file());
    assert_eq!(library.join("archive/trips").read_dir().unwrap().count(), 0);
    click(cx, "#album-move-dismiss");
    assert_eq!(dialog(&view, cx), None);
}

#[gpui::test]
fn gpui_tree_drop_reports_records_at_the_destination_without_touching_them(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    // An album on a disk that is not connected: records, no folder.
    seed_asset(library.root(), 9, "archive/trips/old.jpg");
    let (view, cx) = open(cx, &library);

    drop_onto(&view, cx, "trips", "archive");

    let Some(AlbumMoveDialog::Failed { message }) = dialog(&view, cx) else {
        panic!("expected the refusal card, got {:?}", dialog(&view, cx));
    };
    let place = Path::new("archive").join("trips").display().to_string();
    assert!(
        message.starts_with(&format!(
            "The catalog still lists 1 photo at “{place}”, but there is no folder there."
        )),
        "{message}"
    );
    assert!(library.join("trips/a.jpg").is_file());
    assert_eq!(
        asset_paths(library.root()),
        vec![
            (1, PathBuf::from("trips/a.jpg")),
            (9, PathBuf::from("archive/trips/old.jpg"))
        ],
        "records are never removed to make room"
    );
}

#[gpui::test]
fn gpui_tree_drop_rescans_the_folder_that_was_open(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    // The folder being left is the one that is open, and its listing shows
    // the album before the move.
    click_row(&view, cx, "trips");
    assert!(selected_path(&view, cx).ends_with("trips"));
    expand(&view, cx, "trips");
    row_of(&view, cx, "trips/italy");
    let open_folder = view.read_with(&*cx, |view, _| view.selected);

    drop_onto(&view, cx, "trips", "other");
    settle_card(&view, cx);
    click(cx, "#album-move-confirm");
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the move to finish",
    );

    // The open folder is still the open folder, and its fresh listing no
    // longer lists the album — without the test expanding anything itself.
    assert_eq!(open_folder, view.read_with(&*cx, |view, _| view.selected));
    assert!(selected_path(&view, cx).ends_with("trips"));
    // (The album is the open folder here, so its listing moved with it.)
    assert_eq!(
        view.read_with(&*cx, |view, _| view
            .model
            .loaded(view.selected)
            .map(|contents| contents.images.clone())),
        Some(vec![library.join("other/trips/a.jpg")])
    );
    // The destination parent lists it instead.
    expand(&view, cx, "other");
    row_of(&view, cx, "other/trips");
    assert!(library.join("other/trips/a.jpg").is_file());
}

#[gpui::test]
fn gpui_album_move_waits_for_a_running_inventory_pass(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    // A pass is walking the library.
    view.update(cx, |view, cx| {
        view.face_inventory_active = true;
        cx.notify();
    });

    drop_onto(&view, cx, "trips", "archive");
    click(cx, "#album-move-confirm");
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Running { .. })
    ));
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
    // The card says so, and the folder has not been touched.
    assert!(cx.debug_bounds("#album-move-dialog").is_some());
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Running { .. })
    ));
    assert!(library.join("trips/a.jpg").is_file());
    assert!(!library.join("archive/trips").exists());
    // No pass may start either, however it is asked. The simulated one is
    // still "running", so what a new one would change is its generation.
    let generation = view.read_with(&*cx, |view, _| view.face_inventory_generation);
    view.update(cx, |view, cx| view.refresh_face_inventory(cx));
    assert_eq!(
        view.read_with(&*cx, |view, _| view.face_inventory_generation),
        generation
    );

    view.update(cx, |view, cx| {
        view.face_inventory_active = false;
        cx.notify();
    });
    cx.executor().advance_clock(Duration::from_millis(60));
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the move to finish",
    );

    assert!(library.join("archive/trips/a.jpg").is_file());
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("archive/trips/a.jpg"))]
    );
}

#[gpui::test]
fn gpui_an_unfinished_move_holds_inventory_scans_back(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let root = library.root().to_path_buf();
    // A run died after renaming "trips" and before the catalog could
    // follow; a row it cannot move keeps it that way.
    seed_asset(&root, 3, "stray/x.jpg");
    rusqlite::Connection::open(catalog::catalog_path(&root))
        .unwrap()
        .execute(
            "UPDATE assets SET scope_key = ?1 WHERE id = 3",
            rusqlite::params![catalog::scope_key(Path::new("trips/x.jpg")).unwrap()],
        )
        .unwrap();
    let stuck_row = catalog::album_move::PendingAlbumMove {
        from: PathBuf::from("trips"),
        to: Path::new("archive").join("trips"),
    };
    catalog::album_move::begin_album_move(&root, &stuck_row.from, &stuck_row.to).unwrap();
    fs::rename(root.join("trips"), root.join("archive/trips")).unwrap();
    let (view, cx) = open(cx, &library);
    wait_for(
        &view,
        cx,
        |view| view.album_move.unresolved,
        "startup to notice",
    );

    // Every request for an inventory pass ends here, without starting one.
    view.update(cx, |view, cx| view.refresh_face_inventory(cx));
    view.update(cx, |view, cx| view.schedule_live_face_inventory_refresh(cx));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert!(view.read_with(&*cx, |view, _| !view.face_inventory_active));
    // The user is told on a card they cannot miss, not only in Settings.
    let Some(AlbumMoveDialog::Failed { message }) = dialog(&view, cx) else {
        panic!(
            "expected the card about the unfinished move, got {:?}",
            dialog(&view, cx)
        );
    };
    assert!(
        message.starts_with(&format!(
            "An interrupted folder move could not be finished: {} —",
            stuck_row.describe()
        )),
        "{message}"
    );
    assert!(
        message.contains("Face-analysis updates are paused"),
        "{message}"
    );
    assert!(message.contains("trace log"), "{message}");
    assert!(cx.debug_bounds("#album-move-card").is_some());
    // Modal for the keyboard as well as the mouse: a shortcut behind the
    // card does nothing…
    cx.simulate_keystrokes("d");
    cx.run_until_parked();
    assert!(view.read_with(&*cx, |view, _| view.developed));
    // …and Esc closes it, which takes the card having the focus.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);
    // Closing the card does not end the pause.
    assert!(view.read_with(&*cx, |view, _| view.album_move.unresolved));

    // The album whose move is unfinished cannot be moved on; another can.
    expand(&view, cx, "archive");
    drop_onto(&view, cx, "archive/trips", "other");
    let Some(AlbumMoveDialog::Failed { message }) = dialog(&view, cx) else {
        panic!("expected the refusal card, got {:?}", dialog(&view, cx));
    };
    assert!(
        message.starts_with(&format!(
            "An earlier move of {} could not be finished",
            stuck_row.describe()
        )),
        "{message}"
    );
    assert!(message.contains("Restart Rekesz"), "{message}");
    // The refusal above must not clear the latch: the interrupted move is
    // still journaled, so the pause holds even after a refused request.
    assert!(view.read_with(&*cx, |view, _| view.album_move.unresolved));
    click(cx, "#album-move-dismiss");

    // With the card gone, a pass the card held back is due again.
    wait_for(
        &view,
        cx,
        |view| view.face_inventory_refresh_scheduled,
        "a pass to be re-armed",
    );
    assert!(view.read_with(&*cx, |view, _| view.album_move_unfinished()));
    assert!(cx.debug_bounds("#header-album-move-unresolved").is_some());
}

#[gpui::test]
fn gpui_enter_never_confirms_an_album_move(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    drop_onto(&view, cx, "trips", "archive");
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Confirm { .. })
    ));
    // Enter is not "Move": a confirmation is a click, deliberately.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Confirm { .. })
    ));
    assert!(library.join("trips/a.jpg").is_file());
    assert!(!library.join("archive/trips").exists());
    click(cx, "#album-move-cancel");
}

#[gpui::test]
fn gpui_album_move_refuses_rather_than_overlap_an_inventory_pass_that_will_not_stop(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    // A pass that ignores the request to stop.
    view.update(cx, |view, cx| {
        view.face_inventory_active = true;
        cx.notify();
    });

    drop_onto(&view, cx, "trips", "archive");
    click(cx, "#album-move-confirm");
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Running { .. })
    ));
    for _ in 0..1300 {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
    }
    wait_for(
        &view,
        cx,
        |view| {
            !matches!(
                view.album_move.dialog,
                Some(AlbumMoveDialog::Running { .. })
            )
        },
        "the move to give up waiting",
    );

    // It did not go ahead under the pass: nothing was touched, and the user
    // is told why.
    assert_eq!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Failed {
            message:
                "A background update of the library did not stop in time. Try again in a moment."
                    .to_owned()
        })
    );
    assert!(library.join("trips/a.jpg").is_file());
    assert!(!library.join("archive/trips").exists());
    assert!(
        catalog::album_move::pending_album_moves(library.root())
            .unwrap()
            .is_empty()
    );

    // Once the pass is over, the same move goes through.
    click(cx, "#album-move-dismiss");
    view.update(cx, |view, cx| {
        view.face_inventory_active = false;
        cx.notify();
    });
    drop_onto(&view, cx, "trips", "archive");
    finish(&view, cx);
    assert!(library.join("archive/trips/a.jpg").is_file());
}

#[gpui::test]
fn gpui_album_move_waits_for_a_save_that_started_while_its_card_was_open(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    drop_onto(&view, cx, "trips", "archive");
    // A save's retry timer fired while the confirmation sat open.
    view.update(cx, |view, cx| {
        view.selections_save_in_flight = true;
        cx.notify();
    });
    click(cx, "#album-move-confirm");

    assert_eq!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Failed {
            message:
                "A change to hidden folders or selections is still being saved. Try again in a moment."
                    .to_owned()
        })
    );
    assert!(library.join("trips/a.jpg").is_file());
    assert!(!library.join("archive/trips").exists());
    assert!(
        catalog::album_move::pending_album_moves(library.root())
            .unwrap()
            .is_empty()
    );
}

#[gpui::test]
fn gpui_selection_save_retries_wait_while_a_move_card_is_open(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    // A selection change is waiting to be saved.
    let other = library.join("other");
    view.update(cx, |view, cx| {
        view.selections_dirty.insert(other.clone());
        cx.notify();
    });

    // A save is on its way, held in flight so it cannot finish under the
    // test: the move is postponed, untouched.
    view.update(cx, |view, cx| {
        view.selections_save_in_flight = true;
        cx.notify();
    });
    drop_onto(&view, cx, "trips", "archive");
    let Some(AlbumMoveDialog::Failed { message }) = dialog(&view, cx) else {
        panic!(
            "expected the postponement card, got {:?}",
            dialog(&view, cx)
        );
    };
    assert_eq!(message, SAVE_IN_PROGRESS);
    assert!(view.read_with(&*cx, |view, _| view.selections_dirty.contains(&other)));
    assert!(library.join("trips/a.jpg").is_file());
    assert!(
        catalog::album_move::pending_album_moves(library.root())
            .unwrap()
            .is_empty()
    );

    // The save is over; the card closed; the same move then goes through.
    click(cx, "#album-move-dismiss");
    view.update(cx, |view, cx| {
        view.selections_save_in_flight = false;
        cx.notify();
    });
    view.update(cx, |view, cx| view.flush_selections_saves(cx));
    wait_for(
        &view,
        cx,
        |view| view.selections_dirty.is_empty(),
        "the waiting save to run",
    );
    drop_onto(&view, cx, "trips", "archive");
    settle_card(&view, cx);
    click(cx, "#album-move-confirm");
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the move to finish",
    );
    assert!(library.join("archive/trips/a.jpg").is_file());
}

fn hover(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext) -> Option<DropTarget> {
    view.read_with(&*cx, |view, _| {
        view.album_move.tree_drag.as_ref().map(|drag| drag.hover)
    })
}

fn node_of(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    path: &str,
) -> discovery::NodeId {
    view.read_with(&*cx, |view, _| {
        let root = view.settings.root.clone();
        view.model.node_id(&root.join(path)).unwrap()
    })
}
