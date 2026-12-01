//! "Rename…" from a folder's context menu, and F2 in the tree: the card,
//! what a usable name is, and what the rename moves.

use super::*;
use test_r::test;

/// Open the context menu of the row showing `path` and choose "Rename…".
fn open_rename(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext, path: &str) {
    let row = row_of(view, cx, path);
    cx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    click(cx, "#rename-album-menu-item");
    wait_for(
        view,
        cx,
        |view| {
            matches!(
                view.album_move.dialog,
                Some(AlbumMoveDialog::Renaming { .. })
            )
        },
        "the rename card",
    );
}

/// The text in the rename card's input.
fn draft(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext) -> String {
    view.read_with(&*cx, |view, cx| match &view.album_move.dialog {
        Some(AlbumMoveDialog::Renaming { input, .. }) => input.read(cx).value().to_string(),
        other => panic!("expected the rename card, got {other:?}"),
    })
}

/// The card's inline refusal, if any.
fn card_error(view: &Entity<PictureBrowser>, cx: &mut gpui::VisualTestContext) -> Option<String> {
    view.read_with(&*cx, |view, _| match &view.album_move.dialog {
        Some(AlbumMoveDialog::Renaming { error, .. }) => error.clone(),
        _ => None,
    })
}

#[gpui::test]
fn gpui_rename_moves_the_folder_and_the_catalog_and_relables_the_tree(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    // The album is selected before the rename, so the selection follows it.
    click_row(&view, cx, "trips");
    assert!(selected_path(&view, cx).ends_with("trips"));

    open_rename(&view, cx, "trips");
    // The input starts empty; the user types the new name.
    assert_eq!(draft(&view, cx), "");
    assert!(cx.debug_bounds("#album-rename-input").is_some());
    cx.simulate_keystrokes("I");
    cx.simulate_keystrokes("t");
    cx.simulate_keystrokes("a");
    cx.simulate_keystrokes("l");
    cx.simulate_keystrokes("y");
    assert_eq!(draft(&view, cx), "Italy");
    click(cx, "#album-rename-submit");
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the rename to finish",
    );

    // The folder, the catalog, and the tree all carry the new name.
    assert!(!library.join("trips").exists());
    assert!(library.join("Italy/a.jpg").is_file());
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("Italy/a.jpg"))]
    );
    assert!(
        catalog::album_move::pending_album_moves(library.root())
            .unwrap()
            .is_empty()
    );
    row_of(&view, cx, "Italy");
    // The selection was on the album, so it follows the rename.
    assert!(selected_path(&view, cx).ends_with("Italy"));
    // And the album is still open under its new name: nothing was closed.
    assert!(cx.debug_bounds("#thumbnail-0").is_some());
}

#[gpui::test]
fn gpui_enter_submits_a_rename_and_esc_leaves_everything_alone(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    // Enter submits, as in the selection dialogs: a rename is not
    // destructive.
    click_row(&view, cx, "trips");
    open_rename(&view, cx, "trips");
    cx.simulate_keystrokes("I");
    cx.simulate_keystrokes("t");
    cx.simulate_keystrokes("a");
    cx.simulate_keystrokes("l");
    cx.simulate_keystrokes("y");
    cx.simulate_keystrokes("enter");
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the rename to finish",
    );
    assert!(library.join("Italy/a.jpg").is_file());
    assert!(!library.join("trips").exists());

    // Esc empties the input first, then closes leaving everything as it
    // was.
    open_rename(&view, cx, "Italy");
    cx.simulate_keystrokes("2");
    cx.simulate_keystrokes("0");
    cx.simulate_keystrokes("2");
    cx.simulate_keystrokes("4");
    assert_eq!(draft(&view, cx), "2024");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(draft(&view, cx), "");
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Renaming { .. })
    ));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);
    assert!(library.join("Italy/a.jpg").is_file());
    assert!(!library.join("2024").exists());
    // The keys work again in the tree: down moves to the next row.
    cx.simulate_keystrokes("down");
    assert!(selected_path(&view, cx).ends_with("other"));
}

#[gpui::test]
fn gpui_rename_with_text_esc_empties_the_input_first(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_rename(&view, cx, "trips");
    cx.simulate_keystrokes("a");
    cx.simulate_keystrokes("b");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // First Esc empties the input; the card stays.
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Renaming { .. })
    ));
    assert_eq!(draft(&view, cx), "");
    // Second Esc closes it.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);
    assert!(library.join("trips/a.jpg").is_file());
}

#[gpui::test]
fn gpui_rename_reports_an_unusable_name_inline(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_rename(&view, cx, "trips");
    // A separator cannot even be typed, and the card says why.
    cx.simulate_keystrokes("a");
    cx.simulate_keystrokes("/");
    assert!(
        card_error(&view, cx)
            .unwrap_or_default()
            .contains("can't contain"),
        "{:?}",
        card_error(&view, cx)
    );
    // Typing a usable character clears the note.
    cx.simulate_keystrokes("b");
    assert_eq!(draft(&view, cx), "ab");
    assert_eq!(card_error(&view, cx), None);

    // A name that is only dots is refused when the card is submitted: the
    // card stays and the user can correct the name.
    view.update_in(cx, |view, window, cx| {
        if let Some(AlbumMoveDialog::Renaming { input, .. }) = view.album_move.dialog.as_ref() {
            input.update(cx, |state, cx| state.set_value("..", window, cx));
        }
        cx.notify();
    });
    click(cx, "#album-rename-submit");
    wait_until(
        cx,
        |cx| card_error(&view, cx).is_some(),
        "the inline refusal",
    );
    let error = card_error(&view, cx).unwrap_or_default();
    assert!(error.contains("not a usable folder name"), "{error}");
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Renaming { .. })
    ));
    assert!(library.join("trips/a.jpg").is_file());

    // Dismissing the refusal is not possible from here: the card stays and
    // the user can correct the name.
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Renaming { .. })
    ));
}

#[gpui::test]
fn gpui_rename_refuses_a_name_a_sibling_already_has(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_rename(&view, cx, "trips");
    cx.simulate_keystrokes("o");
    cx.simulate_keystrokes("t");
    cx.simulate_keystrokes("h");
    cx.simulate_keystrokes("e");
    cx.simulate_keystrokes("r");
    click(cx, "#album-rename-submit");
    // The refusal comes back inline, naming the typed name.
    let error = card_error(&view, cx).unwrap_or_default();
    assert!(
        error.starts_with("A folder named “other” already exists in the library root."),
        "{error}"
    );
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Renaming { .. })
    ));
    assert!(library.join("trips/a.jpg").is_file());
    assert!(library.join("other").is_dir());
}

#[gpui::test]
fn gpui_f2_renames_the_selected_folder(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    // Select the row, press F2: the card opens for that folder.
    click_row(&view, cx, "trips");
    cx.simulate_keystrokes("f2");
    wait_for(
        &view,
        cx,
        |view| {
            matches!(
                view.album_move.dialog,
                Some(AlbumMoveDialog::Renaming { .. })
            )
        },
        "the rename card",
    );
    cx.simulate_keystrokes("I");
    cx.simulate_keystrokes("t");
    cx.simulate_keystrokes("a");
    cx.simulate_keystrokes("l");
    cx.simulate_keystrokes("y");
    cx.simulate_keystrokes("enter");
    wait_for(
        &view,
        cx,
        |view| view.album_move.dialog.is_none(),
        "the rename to finish",
    );
    assert!(library.join("Italy/a.jpg").is_file());
}

#[gpui::test]
fn gpui_f2_is_a_no_op_for_the_root_and_a_hidden_folder(cx: &mut gpui::TestAppContext) {
    use std::collections::HashSet;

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

    // F2 on the library root: nothing happens.
    click_row(&view, cx, "archive");
    cx.simulate_keystrokes("up");
    assert!(selected_path(&view, cx) == root);
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);

    // F2 on a folder shown under "Hidden": nothing happens either — unhide
    // first.
    let rows = view.read_with(&*cx, |view, _| view.visible.len());
    let hidden = bounds_of(cx, format!("#directory-{}", rows - 1)).unwrap();
    cx.simulate_click(hidden.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    assert_eq!(dialog(&view, cx), None);
    assert!(library.join("trips/a.jpg").is_file());
}

#[gpui::test]
fn gpui_rename_card_keeps_shortcuts_from_acting_behind_it(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);

    open_rename(&view, cx, "trips");
    // PictureBrowser's Developed toggle defaults to true; the point is that
    // the plain-letter shortcut does not flip it behind the card — the
    // letter goes into the input instead.
    let developed_before = view.read_with(&*cx, |view, _| view.developed);
    cx.simulate_keystrokes("d");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(&*cx, |view, _| view.developed),
        developed_before
    );
    assert_eq!(draft(&view, cx), "d");
    // An accelerator behind the card is equally inert.
    cx.simulate_keystrokes("ctrl-,");
    cx.run_until_parked();
    assert!(view.read_with(&*cx, |view, _| view.settings_draft.is_none()));
    click(cx, "#album-rename-cancel");
}
