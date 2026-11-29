//! Dragging an album onto its new parent in the tree, following what file
//! managers do: a chip that follows the cursor without covering the row
//! under it, the target highlighted, collapsed folders that expand when
//! hovered, scrolling at the edges, and a not-allowed cursor where the
//! album cannot go.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    AnyElement, Context, CursorStyle, Div, DragMoveEvent, Pixels, Point, Render, SharedString,
    Stateful, Window, canvas, div, point, px, rgb,
};

use super::*;
use crate::ui;

/// Hovering a collapsed folder this long expands it, so a folder inside it
/// can become the target without letting go.
const SPRING_LOAD_DELAY: Duration = Duration::from_millis(800);
/// The strips at the top and bottom of the tree that scroll it while a
/// folder is dragged over them.
const AUTOSCROLL_EDGE: f32 = 28.0;
const AUTOSCROLL_STEP: Duration = Duration::from_millis(40);
const AUTOSCROLL_PIXELS: f32 = 10.0;
/// The drag image sits this far below-right of the cursor, so it never
/// hides the row underneath.
const PREVIEW_OFFSET: f32 = 14.0;
const PREVIEW_WIDTH: f32 = 220.0;
const PREVIEW_HEIGHT: f32 = 30.0;
/// Travel up to this much is a pressed finger that shook, not a drag: the
/// row keeps its click. gpui starts a drag after 2 px, and a click that
/// starts a drag is swallowed — this puts it back.
const CLICK_JITTER: f32 = 8.0;

/// A folder row being dragged. It carries the folder's path rather than its
/// node id: ids index the tree model, which a move reshapes.
#[derive(Clone)]
pub(crate) struct AlbumDrag {
    pub path: PathBuf,
    name: SharedString,
}

/// Where the cursor is over the tree during a drag. One rule decides the
/// highlight, the cursor and what a drop does, so they cannot disagree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DropTarget {
    /// A folder the album would move into.
    Into(NodeId),
    /// Dropping here changes nothing and deserves no complaint: the album's
    /// own row, or the parent it is already in.
    NoOp(NodeId),
    /// One of the album's own subfolders.
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Edge {
    Up,
    Down,
}

/// State while a folder is dragged over the tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TreeDrag {
    pub dragged: PathBuf,
    pub hover: DropTarget,
    /// The row the rule last decided for, if any: it is re-decided when the
    /// tree scrolls under a still cursor.
    hover_node: Option<NodeId>,
    /// The edge strip the cursor is in, if any.
    edge: Option<Edge>,
    /// Where the drag began, and where the cursor was last seen.
    origin: Point<Pixels>,
    last: Point<Pixels>,
}

impl TreeDrag {
    /// How far the pointer has travelled since it went down.
    fn travel(&self) -> f32 {
        (self.last - self.origin).magnitude().abs() as f32
    }
}

/// Where the pointer went down on the tree — so that a drag knows a
/// shook press from a real one.
#[derive(Clone, Copy)]
pub(super) struct PressedRow {
    origin: Point<Pixels>,
}

/// What a press on the tree leaves behind, until it becomes a drag or a
/// click is put back in its place.
#[derive(Default)]
pub(crate) struct PressState {
    pressed: Option<PressedRow>,
    on_expander: bool,
    started: bool,
}

/// The drag image: the folder's name in a chip. It sits below-right of the
/// cursor, above it when the cursor is too near the bottom of the window to
/// fit — which is exactly where a folder is dragged to make the tree scroll.
struct AlbumDragPreview {
    name: SharedString,
    /// Where in its row the folder was grabbed; gpui places the drag view
    /// so that point stays under the cursor.
    cursor_offset: Point<Pixels>,
}

impl Render for AlbumDragPreview {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mouse_y = window.mouse_position().y;
        let fits_below =
            mouse_y + px(PREVIEW_OFFSET + PREVIEW_HEIGHT) < window.viewport_size().height;
        let top = if fits_below {
            self.cursor_offset.y + px(PREVIEW_OFFSET)
        } else {
            self.cursor_offset.y - px(PREVIEW_OFFSET + PREVIEW_HEIGHT)
        };
        div()
            .flex_none()
            // Sized to reach past the chip, which is placed relative to it.
            .w(self.cursor_offset.x + px(PREVIEW_OFFSET + PREVIEW_WIDTH))
            .h(self.cursor_offset.y + px(PREVIEW_OFFSET + PREVIEW_HEIGHT))
            .child(
                div()
                    .id("album-drag-preview")
                    .debug_selector(|| "#album-drag-preview".to_owned())
                    .absolute()
                    .left(self.cursor_offset.x + px(PREVIEW_OFFSET))
                    .top(top)
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(ui::ACCENT_BORDER))
                    .bg(rgb(ui::PANEL))
                    .opacity(0.92)
                    .text_sm()
                    .text_color(rgb(ui::TEXT_EMPHASIS))
                    .whitespace_nowrap()
                    .child(format!("📁 {}", self.name)),
            )
            .into_any_element()
    }
}

impl PictureBrowser {
    /// What dropping `album` on `node` would do.
    pub(crate) fn album_drop_target(&self, album: &Path, node: NodeId) -> DropTarget {
        let target: &Path = &self.model.node(node).path;
        if target == album {
            return DropTarget::NoOp(node);
        }
        if target.starts_with(album) {
            return DropTarget::Rejected;
        }
        match album.parent() {
            Some(parent) if parent == target => DropTarget::NoOp(node),
            Some(_) => DropTarget::Into(node),
            None => DropTarget::Rejected,
        }
    }

    /// Whether the folder `node` is where a drag would move the album: it
    /// decides the row's highlight.
    pub(crate) fn is_album_drop_target(&self, node: NodeId) -> bool {
        matches!(
            self.album_move.tree_drag.as_ref().map(|drag| drag.hover),
            Some(DropTarget::Into(target)) if target == node
        )
    }

    /// Make a folder row a drop target, and draggable unless it is the
    /// library root (which has nowhere to go).
    pub(crate) fn album_drag_row(
        &self,
        row: Stateful<Div>,
        node: NodeId,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let path = self.model.node(node).path.to_path_buf();
        let row = row
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<AlbumDrag>, _, cx| {
                    this.album_drag_over_row(event, node, cx);
                }),
            )
            .on_drop(cx.listener(move |this, drag: &AlbumDrag, window, cx| {
                this.album_dropped(drag, node, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, _| {
                    // The row owns the press; if the expander glyph fired in
                    // this same mouse-down (bubble phase), `on_expander` was
                    // just set with this exact position — consume that handoff
                    // so a stale expander click cannot corrupt later row clicks.
                    let same_press = this.album_move.press.on_expander
                        && this
                            .album_move
                            .press
                            .pressed
                            .is_some_and(|pressed| pressed.origin == event.position);
                    if !same_press {
                        this.album_move.press.on_expander = false;
                        this.album_move.press.pressed = Some(PressedRow {
                            origin: event.position,
                        });
                    }
                    this.album_move.press.started = false;
                }),
            );
        if node == self.model.root() {
            return row;
        }
        let name: SharedString = self.model.node(node).name.to_string().into();
        row.on_drag(
            AlbumDrag { path, name },
            |drag: &AlbumDrag, cursor_offset, _, cx| {
                cx.new(|_| AlbumDragPreview {
                    name: drag.name.clone(),
                    cursor_offset,
                })
            },
        )
    }

    /// The pointer went down on a row's expander glyph. The glyph's click
    /// still folds the folder; this only remembers it, so that a drag that
    /// starts here is not mistaken for a row selection.
    pub(crate) fn album_expander_pressed(&mut self, _node: NodeId, position: Point<Pixels>) {
        self.album_move.press.on_expander = true;
        self.album_move.press.pressed = Some(PressedRow { origin: position });
    }

    /// A drag ended (or the press was taken over): forget the press.
    fn press_done(&mut self) {
        self.album_move.press.on_expander = false;
        self.album_move.press.pressed = None;
        self.album_move.press.started = false;
    }

    /// The tree's own view of the drag: whether the cursor is in a scrolling
    /// edge strip, and where the cursor is.
    pub(crate) fn album_drag_over_tree(
        &mut self,
        event: &DragMoveEvent<AlbumDrag>,
        cx: &mut Context<Self>,
    ) {
        let dragged = event.drag(cx).path.clone();
        let position = event.event.position;
        self.begin_tree_drag(&dragged, position);
        if let Some(drag) = self.album_move.tree_drag.as_mut() {
            drag.last = position;
        }
        // Only the tree scrolls at its edges — not the whole window.
        let inside_tree = event.bounds.contains(&position);
        let y = f32::from(position.y - event.bounds.origin.y);
        let height = f32::from(event.bounds.size.height);
        let edge = if !inside_tree {
            None
        } else if y < AUTOSCROLL_EDGE {
            Some(Edge::Up)
        } else if y > height - AUTOSCROLL_EDGE {
            Some(Edge::Down)
        } else {
            None
        };
        let Some(drag) = self.album_move.tree_drag.as_mut() else {
            return;
        };
        if drag.edge == edge {
            return;
        }
        drag.edge = edge;
        cx.notify();
        if edge.is_some() {
            self.tree_autoscroll(cx);
        }
    }

    /// Forget the drag. Called when the button is released anywhere; a
    /// pressed finger that shook keeps its click.
    pub(crate) fn album_drag_ended(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(drag) = self.album_move.tree_drag.take() else {
            return;
        };
        self.album_move.spring_generation = self.album_move.spring_generation.wrapping_add(1);
        if drag.travel() <= CLICK_JITTER
            && let Some(node) = self.model.node_id(&drag.dragged)
        {
            // A click that started a drag: do what the click would have.
            if self.album_move.press.on_expander {
                self.toggle(node, cx);
            } else {
                self.select(node, cx);
            }
        }
        self.press_done();
        if let Some(window) = window {
            window.focus(&self.tree_focus);
        }
        cx.notify();
    }

    fn begin_tree_drag(&mut self, dragged: &Path, position: Point<Pixels>) {
        if self
            .album_move
            .tree_drag
            .as_ref()
            .is_none_or(|drag| drag.dragged != dragged)
        {
            let origin = self
                .album_move
                .press
                .pressed
                .as_ref()
                .map(|pressed| pressed.origin)
                .unwrap_or(position);
            self.album_move.tree_drag = Some(TreeDrag {
                dragged: dragged.to_path_buf(),
                hover: DropTarget::Rejected,
                hover_node: None,
                edge: None,
                origin,
                last: position,
            });
            self.album_move.press.started = true;
        }
    }

    /// Called for every folder row on every mouse move of the drag, with
    /// that row's bounds: each row works out for itself whether the cursor
    /// is over the part of it that is on screen — a row scrolled halfway
    /// out of the tree is a target only where it is actually drawn, which
    /// is the same part the drop itself will use.
    fn album_drag_over_row(
        &mut self,
        event: &DragMoveEvent<AlbumDrag>,
        node: NodeId,
        cx: &mut Context<Self>,
    ) {
        let dragged = event.drag(cx).path.clone();
        let position = event.event.position;
        self.begin_tree_drag(&dragged, position);
        if let Some(drag) = self.album_move.tree_drag.as_mut() {
            drag.last = position;
        }
        let was_this = matches!(
            self.album_move.tree_drag.as_ref().map(|drag| drag.hover_node),
            Some(Some(hovered)) if hovered == node
        );
        // The same part of the row the drop will use: its bounds clipped to
        // the tree's viewport.
        let viewport = self.scroll.0.borrow().base_handle.bounds();
        let visible = event.bounds.intersect(&viewport);
        let inside = visible.contains(&position);
        let after = if inside {
            self.album_drop_target(&dragged, node)
        } else if was_this {
            DropTarget::Rejected
        } else {
            return;
        };
        let Some(drag) = self.album_move.tree_drag.as_mut() else {
            return;
        };
        let changed = drag.hover != after;
        drag.hover = after;
        drag.hover_node = (!matches!(after, DropTarget::Rejected)).then_some(node);
        if changed {
            cx.notify();
        }
        if inside && after == DropTarget::Into(node) && !was_this {
            self.schedule_spring_load(node, cx);
        }
    }

    fn schedule_spring_load(&mut self, node: NodeId, cx: &mut Context<Self>) {
        self.album_move.spring_generation = self.album_move.spring_generation.wrapping_add(1);
        let generation = self.album_move.spring_generation;
        let timer = cx.background_executor().timer(SPRING_LOAD_DELAY);
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                let hovered = this
                    .album_move
                    .tree_drag
                    .as_ref()
                    .is_some_and(|drag| drag.hover == DropTarget::Into(node));
                if !hovered
                    || this.album_move.spring_generation != generation
                    || this.expanded.contains(&node)
                {
                    return;
                }
                // The folder's rows appear below it, so the cursor is still
                // over the folder and it stays the target.
                this.open(node, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn tree_autoscroll(&mut self, cx: &mut Context<Self>) {
        if self.album_move.autoscroll_running {
            return;
        }
        self.album_move.autoscroll_running = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSCROLL_STEP).await;
            this.update(cx, |this, cx| {
                this.album_move.autoscroll_running = false;
                let Some(edge) = this
                    .album_move
                    .tree_drag
                    .as_ref()
                    .and_then(|drag| drag.edge)
                else {
                    return;
                };
                let handle = this.scroll.0.borrow().base_handle.clone();
                let furthest = handle.max_offset().height;
                let distance = px(AUTOSCROLL_PIXELS);
                let offset = handle.offset();
                // gpui keeps a scrolled-down offset negative: the content
                // has moved up by that much.
                let step = match edge {
                    Edge::Up => distance,
                    Edge::Down => -distance,
                };
                let next = point(offset.x, (offset.y + step).clamp(-furthest, px(0.0)));
                if next.y != offset.y {
                    handle.set_offset(next);
                    // The rows moved under a still cursor: decide the rule
                    // again for the row it was over, so that highlight,
                    // cursor and drop keep saying the same thing.
                    let target = this
                        .album_move
                        .tree_drag
                        .as_ref()
                        .and_then(|drag| drag.hover_node);
                    let dragged = this
                        .album_move
                        .tree_drag
                        .as_ref()
                        .map(|drag| drag.dragged.clone());
                    if let (Some(dragged), Some(node)) = (dragged, target) {
                        let hover = this.album_drop_target(&dragged, node);
                        if let Some(drag) = this.album_move.tree_drag.as_mut() {
                            drag.hover = hover;
                            drag.hover_node =
                                (!matches!(hover, DropTarget::Rejected)).then_some(node);
                        }
                    }
                    // Keep going while the cursor stays in the strip.
                    this.tree_autoscroll(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn album_dropped(
        &mut self,
        drag: &AlbumDrag,
        node: NodeId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let travel = self
            .album_move
            .tree_drag
            .as_ref()
            .map(|tree_drag| tree_drag.travel())
            .unwrap_or(f32::INFINITY);
        self.album_drag_ended(Some(window), cx);
        if travel <= CLICK_JITTER {
            // A shook press, not a drag: the click was put back by the
            // drag's end, and the row it is on is where it started.
            return;
        }
        let new_parent = self.model.node(node).path.to_path_buf();
        match self.album_drop_target(&drag.path, node) {
            DropTarget::Into(_) => {
                self.request_album_move(drag.path.clone(), new_parent, true, window, cx);
            }
            DropTarget::NoOp(_) => {}
            DropTarget::Rejected => {
                trace::event(&format!(
                    "album move: drop on {} refused",
                    new_parent.display()
                ));
            }
        }
    }

    /// Painted above the rows while a drag is on, so it has the last word
    /// on the cursor: the arrow where the album may go, not-allowed elsewhere.
    pub(crate) fn render_tree_drag_overlay(&self) -> AnyElement {
        let rejected = self
            .album_move
            .tree_drag
            .as_ref()
            .is_some_and(|drag| drag.hover == DropTarget::Rejected);
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.set_window_cursor_style(if rejected {
                    CursorStyle::OperationNotAllowed
                } else {
                    CursorStyle::Arrow
                });
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
}
