//! "Move to…" from a folder's context menu: choosing the new parent in the
//! card, where the album may and may not go, and the move that follows.

use std::collections::HashSet;

use super::*;
use test_r::test;

/// Open the context menu of the row showing `path` and choose "Move to…".
fn open_move_to(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext, path: &str) {
    let row = row_of(view, cx, path);
    cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    click(cx, "#move-album-menu-item");
    wait_for(
        view,
        cx,
        |view| matches!(view.album_move.dialog, Some(AlbumMoveDialog::Picker(_))),
        "the picker card",
    );
    wait_for(view, cx, |view| picker(view).is_read(), "the folder list");
}

/// The picker card being shown.
fn picker(view: &PictureBrowser) -> &AlbumFolderPicker {
    match &view.album_move.dialog {
        Some(AlbumMoveDialog::Picker(picker)) => picker,
        other => panic!("expected the picker card, got {other:?}"),
    }
}

/// The folder on screen.
fn on_screen(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext) -> PathBuf {
    view.read_with(&*cx, |view, _| picker(view).directory.clone())
}

/// Go into subfolder number `index` and wait for its listing.
fn enter(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext, index: usize) {
    let selector = format!("#album-move-picker-entry-{index}");
    click(cx, &selector);
    wait_until(
        cx,
        |cx| view.read_with(&*cx, |view, _| picker(view).is_read()),
        "the folder to open",
    );
}

/// Whether "Move here" did anything: the card is still up, where it was.
fn move_was_not_offered(
    view: &Entity<PictureBrowser>,
    cx: &mut gpui::VisualTestContext,
    expected: &Path,
) -> bool {
    dialog(view, cx).is_some_and(|dialog| matches!(dialog, AlbumMoveDialog::Picker(_)))
        && on_screen(view, cx) == expected
}

#[gpui::test]
fn gpui_move_to_moves_the_album_into_the_chosen_folder_without_a_second_question(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_move_to(&view, cx, "trips");

    // The card starts at the library root, listing its folders.
    assert_eq!(on_screen(&view, cx), library.root().to_path_buf());
    assert!(cx.debug_bounds("#album-move-picker").is_some());
    assert!(cx.debug_bounds("#album-move-picker-entry-2").is_some());
    enter(&view, cx, 0);
    assert_eq!(on_screen(&view, cx), library.join("archive"));
    click(cx, "#album-move-picker-move");

    // No confirmation in between: the card was the explicit choice.
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the move to finish",
    );
    assert!(library.join("archive/trips/a.jpg").is_file());
    assert!(!library.join("trips").exists());
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("archive/trips/a.jpg"))]
    );
    expand(&view, cx, "archive");
    row_of(&view, cx, "archive/trips");
}

#[gpui::test]
fn gpui_move_to_cannot_enter_the_album_being_moved(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_move_to(&view, cx, "trips");
    // archive, other, trips: the album is the last of the three.
    click(cx, "#album-move-picker-entry-2");
    cx.run_until_parked();

    // Still at the library root, so none of the album's own subfolders can
    // become the destination.
    assert_eq!(on_screen(&view, cx), library.root().to_path_buf());
    assert_eq!(
        view.read_with(&*cx, |view, _| picker(view).entries.clone()),
        Some(vec![
            "archive".to_owned(),
            "other".to_owned(),
            "trips".to_owned()
        ])
    );
}

#[gpui::test]
fn gpui_move_to_offers_the_move_only_where_the_album_can_go(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    // A folder with the album's name in "archive"; records without a
    // folder in "other".
    fs::create_dir_all(library.join("archive/trips")).unwrap();
    seed_asset(library.root(), 9, "other/trips/old.jpg");
    let (view, cx) = open(cx, &library);

    open_move_to(&view, cx, "trips");
    // The album is in the library root already.
    click(cx, "#album-move-picker-move");
    assert!(move_was_not_offered(&view, cx, library.root()));

    enter(&view, cx, 0);
    click(cx, "#album-move-picker-move");
    assert!(move_was_not_offered(&view, cx, &library.join("archive")));

    click(cx, "#album-move-picker-up");
    wait_until(
        cx,
        |cx| view.read_with(&*cx, |view, _| picker(view).is_read()),
        "the library root again",
    );
    assert_eq!(on_screen(&view, cx), library.root().to_path_buf());
    enter(&view, cx, 1);
    click(cx, "#album-move-picker-move");
    assert!(move_was_not_offered(&view, cx, &library.join("other")));

    assert!(library.join("trips/a.jpg").is_file());
    assert_eq!(
        asset_paths(library.root()),
        vec![
            (1, PathBuf::from("trips/a.jpg")),
            (9, PathBuf::from("other/trips/old.jpg"))
        ]
    );
    click(cx, "#album-move-picker-cancel");
    assert_eq!(dialog(&view, cx), None);
}

#[gpui::test]
fn gpui_move_to_new_folder_creates_it_and_moves_the_album_into_it(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_move_to(&view, cx, "trips");
    enter(&view, cx, 0);
    click(cx, "#album-move-picker-new-folder");
    assert!(
        cx.debug_bounds("#album-move-picker-new-folder-input")
            .is_some()
    );
    cx.simulate_keystrokes("2 0 2 4");
    cx.run_until_parked();
    // Nothing exists until the name is confirmed.
    assert!(!library.join("archive/2024").exists());
    cx.simulate_keystrokes("enter");

    // The folder is made, and the card lands inside it.
    wait_for(
        &view,
        cx,
        |view| picker(view).directory == library.join("archive/2024") && picker(view).is_read(),
        "the new folder",
    );
    assert!(library.join("archive/2024").is_dir());
    click(cx, "#album-move-picker-move");
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the move to finish",
    );
    assert!(library.join("archive/2024/trips/a.jpg").is_file());
    assert!(!library.join("trips").exists());
    // A folder made in the card is a folder the tree knows about.
    expand(&view, cx, "archive");
    row_of(&view, cx, "archive/2024");
}

#[gpui::test]
fn gpui_move_to_cancelled_leaves_everything_where_it_was(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_move_to(&view, cx, "trips");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);
    assert!(library.join("trips/a.jpg").is_file());
    assert!(!library.join("archive/trips").exists());

    open_move_to(&view, cx, "trips");
    click(cx, "#album-move-picker-cancel");
    assert_eq!(dialog(&view, cx), None);
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("trips/a.jpg"))]
    );
    // The keys work again in the tree: focus did not stay on the card.
    cx.simulate_keystrokes("down");
    assert!(selected_path(&view, cx).ends_with("archive"));
}

#[gpui::test]
fn gpui_move_to_is_offered_for_album_folders_only(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let root = library.root().to_path_buf();
    catalog::save_hidden_subtrees(&root, &HashSet::from([root.join("trips")])).unwrap();
    let (view, cx) = open(cx, &library);
    wait_for(
        &view,
        cx,
        |view| view.hidden_subtrees_loaded,
        "hidden folders",
    );

    // The library root has nowhere to go.
    let root_row = cx.debug_bounds("#directory-0").unwrap();
    cx.simulate_mouse_down(root_row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("#toggle-hidden-subtree-menu-item")
            .is_none()
    );
    // Neither has a folder shown under "Hidden": that list is for showing
    // a folder again, not for rearranging it.
    let rows = view.read_with(&*cx, |view, _| view.visible.len());
    let hidden = bounds_of(cx, format!("#directory-{}", rows - 1)).unwrap();
    // Clicking the heading lists the hidden folders.
    cx.simulate_click(hidden.center(), Modifiers::none());
    cx.run_until_parked();
    let row = row_of(&view, cx, "trips");
    cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("#toggle-hidden-subtree-menu-item")
            .is_some()
    );

    // Neither menu ever offered a move.
    assert!(cx.debug_bounds("#move-album-menu-item").is_none());
    assert_eq!(dialog(&view, cx), None);
}
