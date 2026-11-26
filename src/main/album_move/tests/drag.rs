//! What a drag looks like while it is happening: the folder under the
//! cursor and its highlight, where an album cannot go, folders that expand
//! when hovered, the tree scrolling at its edges, and the rows still
//! behaving like rows.

use super::*;
use crate::album_move_view::drag::DropTarget;
use test_r::test;

#[gpui::test]
fn gpui_tree_drag_highlights_the_folder_under_the_cursor(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    let trips = row_of(&view, cx, "trips");
    let archive = row_of(&view, cx, "archive");

    grab(cx, trips);
    // Still over its own row: nothing to do, nothing to complain about.
    carry(cx, point(trips.center().x + px(6.0), trips.center().y));
    assert_eq!(
        hover(&view, cx),
        Some(DropTarget::NoOp(node_of(&view, cx, "trips")))
    );
    let cursor = archive.center();
    carry(cx, cursor);
    assert_eq!(
        hover(&view, cx),
        Some(DropTarget::Into(node_of(&view, cx, "archive")))
    );
    let marker = cx.debug_bounds("#album-drop-target").unwrap();
    assert!(
        (marker.center().y - archive.center().y).abs() < px(2.0)
            && marker.left() >= archive.left()
            && marker.right() <= archive.right(),
        "{marker:?} vs {archive:?}"
    );
    // The drag image follows below-right of the cursor, clear of the row.
    let preview = cx.debug_bounds("#album-drag-preview").unwrap();
    assert!(
        preview.left() > cursor.x && preview.top() > cursor.y,
        "{preview:?} / {cursor:?}"
    );
    let (across, down) = (preview.left() - cursor.x, preview.top() - cursor.y);
    assert!(across >= px(14.0) && across <= px(20.0), "{across:?}");
    assert!(down >= px(14.0) && down <= px(20.0), "{down:?}");

    // Below the last row there is no folder.
    let blank = point(cursor.x, trips.bottom() + px(60.0));
    carry(cx, blank);
    assert_eq!(hover(&view, cx), Some(DropTarget::Rejected));
    release(cx, blank);

    assert_eq!(dialog(&view, cx), None);
    assert!(view.read_with(&*cx, |view, _| view.album_move.tree_drag.is_none()));
    assert!(library.join("trips/a.jpg").is_file());
    assert!(!library.join("archive/trips").exists());
}

#[gpui::test]
fn gpui_tree_drag_cannot_drop_an_album_into_itself_or_its_own_subfolder(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    expand(&view, cx, "trips");
    let italy = row_of(&view, cx, "trips/italy");
    let trips = row_of(&view, cx, "trips");

    grab(cx, trips);
    carry(cx, italy.center());
    assert_eq!(hover(&view, cx), Some(DropTarget::Rejected));
    release(cx, italy.center());
    assert_eq!(dialog(&view, cx), None);

    grab(cx, trips);
    carry(cx, trips.center());
    assert_eq!(
        hover(&view, cx),
        Some(DropTarget::NoOp(node_of(&view, cx, "trips")))
    );
    release(cx, trips.center());
    assert_eq!(dialog(&view, cx), None);

    assert!(library.join("trips/italy").is_dir());
    assert_eq!(
        asset_paths(library.root()),
        vec![(1, PathBuf::from("trips/a.jpg"))]
    );
    assert!(
        catalog::album_move::pending_album_moves(library.root())
            .unwrap()
            .is_empty()
    );
}

#[gpui::test]
fn gpui_tree_drag_expands_a_collapsed_folder_that_is_hovered(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    fs::create_dir_all(library.join("archive/old")).unwrap();
    let (view, cx) = open(cx, &library);
    let archive = row_of(&view, cx, "archive");
    let archive_node = node_of(&view, cx, "archive");
    let from = row_of(&view, cx, "trips");
    grab(cx, from);
    carry(cx, archive.center());

    // Hovering takes a moment before it means "let me look inside".
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(!view.read_with(&*cx, |view, _| view.expanded.contains(&archive_node)));

    cx.executor().advance_clock(Duration::from_millis(400));
    wait_for(
        &view,
        cx,
        |view| view.expanded.contains(&archive_node),
        "the hovered folder to expand",
    );
    row_of(&view, cx, "archive/old");
    // Its rows appeared below it: the folder is still under the cursor and
    // still where the album would go.
    assert_eq!(hover(&view, cx), Some(DropTarget::Into(archive_node)));
    let marker = cx.debug_bounds("#album-drop-target").unwrap();
    assert!(
        (marker.center().y - archive.center().y).abs() < px(2.0)
            && marker.left() >= archive.left()
            && marker.right() <= archive.right(),
        "{marker:?} vs {archive:?}"
    );
    release(cx, archive.center());
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Confirm { ref new_parent, .. }) if new_parent == &library.join("archive")
    ));
    click(cx, "#album-move-cancel");
}

#[gpui::test]
fn gpui_tree_drag_does_not_expand_a_folder_it_only_passes_over(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    fs::create_dir_all(library.join("archive/old")).unwrap();
    fs::create_dir_all(library.join("other/notes")).unwrap();
    let (view, cx) = open(cx, &library);
    let archive = node_of(&view, cx, "archive");
    let other = node_of(&view, cx, "other");

    let from = row_of(&view, cx, "trips");
    grab(cx, from);
    let onto = row_of(&view, cx, "archive").center();
    carry(cx, onto);
    cx.executor().advance_clock(Duration::from_millis(300));
    let onto = row_of(&view, cx, "other").center();
    carry(cx, onto);
    cx.executor().advance_clock(Duration::from_millis(900));
    wait_for(
        &view,
        cx,
        |view| view.expanded.contains(&other),
        "the folder that was arrived at to expand",
    );

    // The pause started over when the cursor moved on.
    assert!(view.read_with(&*cx, |view, _| !view.expanded.contains(&archive)));
    let onto = row_of(&view, cx, "other").center();
    release(cx, onto);
    click(cx, "#album-move-cancel");
}

#[gpui::test]
fn gpui_tree_drag_scrolls_the_tree_at_its_bottom_edge(cx: &mut gpui::TestAppContext) {
    let library = Library::new();
    for index in 0..80 {
        fs::create_dir_all(library.join(&format!("f{index:03}"))).unwrap();
    }
    let (view, cx) = open(cx, &library);
    // Root, archive, f000…f079, other, trips: far more rows than fit.
    let last = 83;
    assert!(
        bounds_of(cx, format!("#directory-{last}")).is_none(),
        "a row beyond the viewport is never drawn"
    );
    let tree = cx.debug_bounds("#directory-tree").unwrap();
    // Inside the scrolling strip at the bottom, and over the last row once
    // the tree has scrolled all the way.
    let edge = point(tree.center().x, tree.bottom() - px(12.0));

    let from = row_of(&view, cx, "archive");
    grab(cx, from);
    carry(cx, edge);
    for _ in 0..400 {
        cx.executor().advance_clock(Duration::from_millis(40));
        cx.run_until_parked();
    }
    wait_until(
        cx,
        |cx| bounds_of(cx, format!("#directory-{last}")).is_some(),
        "the tree to scroll to its end",
    );
    // …and then, as anyone does, back onto the folder before letting go.
    let onto = row_of(&view, cx, "trips").center();
    carry(cx, onto);
    release(cx, onto);
    settle_card(&view, cx);

    // The drop landed on the folder that scrolled under the cursor.
    let Some(AlbumMoveDialog::Confirm {
        album, new_parent, ..
    }) = dialog(&view, cx)
    else {
        panic!("expected the confirmation, got {:?}", dialog(&view, cx));
    };
    assert_eq!(album, library.join("archive"));
    assert_eq!(new_parent, library.join("trips"));
    click(cx, "#album-move-cancel");
    assert!(library.join("archive").is_dir());
}

#[gpui::test]
fn gpui_tree_rows_still_select_open_and_show_their_menu_once_draggable(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    let trips = row_of(&view, cx, "trips");

    // Press and release without moving is a click, not a drag.
    cx.simulate_click(trips.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(selected_path(&view, cx).ends_with("trips"));
    assert!(view.read_with(&*cx, |view, _| view.album_move.tree_drag.is_none()));

    double_click(cx, trips.center());
    cx.run_until_parked();
    row_of(&view, cx, "trips/italy");

    cx.simulate_mouse_down(trips.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("#toggle-hidden-subtree-menu-item")
            .is_some()
    );
    assert!(library.join("trips/a.jpg").is_file());
}

#[gpui::test]
fn gpui_tree_drag_started_on_the_expander_does_not_also_fold_the_folder(
    cx: &mut gpui::TestAppContext,
) {
    let library = Library::new();
    let (view, cx) = open(cx, &library);
    expand(&view, cx, "trips");
    let trips = node_of(&view, cx, "trips");
    let glyph = format!(
        "#directory-toggle-{}",
        row_index(&view, cx, "trips").unwrap()
    );
    assert!(view.read_with(&*cx, |view, _| view.expanded.contains(&trips)));

    let onto = row_of(&view, cx, "archive").center();
    let expander = bounds_of(cx, glyph.clone()).unwrap();
    grab(cx, expander);
    carry(cx, onto);
    release(cx, onto);
    settle_card(&view, cx);

    // The drag happened, and only the drag: the folder was not folded on
    // the way out.
    assert!(matches!(
        dialog(&view, cx),
        Some(AlbumMoveDialog::Confirm { .. })
    ));
    assert!(view.read_with(&*cx, |view, _| view.expanded.contains(&trips)));
    click(cx, "#album-move-cancel");

    // A press and release on the glyph still folds and unfolds the folder.
    click(cx, &glyph);
    assert!(!view.read_with(&*cx, |view, _| view.expanded.contains(&trips)));
    click(cx, &glyph);
    assert!(view.read_with(&*cx, |view, _| view.expanded.contains(&trips)));
}
