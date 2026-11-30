//! Unified vertical draggable scrollbar for both `UniformListScrollHandle`
//! and `ScrollHandle` viewports.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, Context, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, ScrollHandle, UniformListScrollHandle, canvas, div, point, prelude::*, px, rgb,
};

use crate::{PictureBrowser, ui};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScrollbarTarget {
    Tree,
    Grid,
    Settings,
    CacheStatistics,
    SelectionsMenu,
    ImportRows,
    TriageSwitcher,
    TriageFilmstrip,
    ExportDialog,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ScrollbarDrag {
    pub(crate) target: ScrollbarTarget,
    pub(crate) pointer_offset: Pixels,
}

/// Computes thumb height and vertical offset safely for any viewport height
/// (including viewports shorter than `MIN_THUMB_HEIGHT`).
pub(crate) fn compute_thumb_geometry(
    viewport_height: Pixels,
    max_offset: Pixels,
    scroll_y: Pixels,
) -> Option<(Pixels, Pixels, Pixels)> {
    const MIN_THUMB_HEIGHT: f32 = 28.0;
    if viewport_height <= px(0.0) || max_offset <= px(0.0) {
        return None;
    }
    let content_height = viewport_height + max_offset;
    let min_thumb = px(MIN_THUMB_HEIGHT).min(viewport_height);
    let thumb_height =
        (viewport_height * (viewport_height / content_height)).clamp(min_thumb, viewport_height);
    let travel = (viewport_height - thumb_height).max(px(0.0));
    let scroll_offset = (-scroll_y).clamp(px(0.0), max_offset);
    let thumb_top = travel * (scroll_offset / max_offset);
    Some((thumb_height, thumb_top, travel))
}

impl PictureBrowser {
    pub(crate) fn render_scrollbar(
        &self,
        id: &'static str,
        target: ScrollbarTarget,
        handle: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let base_handle = handle.0.borrow().base_handle.clone();
        self.render_scroll_handle_scrollbar(id, base_handle, target, cx)
    }

    pub(crate) fn render_scroll_handle_scrollbar(
        &self,
        id: &'static str,
        handle: ScrollHandle,
        target: ScrollbarTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewport = handle.bounds();
        let viewport_height = viewport.size.height;
        let max_offset = handle.max_offset().height;
        let entity = cx.entity();
        let Some((thumb_height, thumb_top, travel)) =
            compute_thumb_geometry(viewport_height, max_offset, handle.offset().y)
        else {
            // The scroll container's prepaint runs before this sibling's canvas
            // prepaint. If the container just became scrollable on this frame,
            // trigger one repaint so the thumb appears immediately instead of
            // lagging a frame behind.
            let observe_handle = handle.clone();
            return div()
                .id(id)
                .absolute()
                .top_0()
                .right_0()
                .size(px(0.0))
                .child(canvas(
                    move |_, _, cx| {
                        let fresh_viewport = observe_handle.bounds().size.height;
                        let fresh_max = observe_handle.max_offset().height;
                        if fresh_viewport > px(0.0) && fresh_max > px(0.0) {
                            cx.notify(entity.entity_id());
                        }
                    },
                    |_, _, _, _| {},
                ))
                .into_any_element();
        };

        let thumb_origin_y = Rc::new(Cell::new(viewport.origin.y + thumb_top));
        let thumb_origin_for_down = Rc::clone(&thumb_origin_y);
        let thumb_origin_for_canvas = Rc::clone(&thumb_origin_y);
        let observe_handle = handle.clone();
        let observe_entity = entity.clone();

        div()
            .id(id)
            .debug_selector(move || format!("#{id}"))
            .absolute()
            .top(thumb_top)
            .right_1()
            .w(px(8.0))
            .h(thumb_height)
            .rounded_lg()
            .cursor_pointer()
            .bg(rgb(ui::SCROLL_THUMB))
            .hover(|this| this.bg(rgb(ui::SCROLL_THUMB_HOVER)))
            .block_mouse_except_scroll()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.scrollbar_drag = Some(ScrollbarDrag {
                        target,
                        pointer_offset: event.position.y - thumb_origin_for_down.get(),
                    });
                    cx.stop_propagation();
                }),
            )
            .child(
                canvas(
                    move |thumb_bounds, _, cx| {
                        thumb_origin_for_canvas.set(thumb_bounds.origin.y);
                        let fresh_max = observe_handle.max_offset().height;
                        if fresh_max <= px(0.0) {
                            cx.notify(observe_entity.entity_id());
                        }
                    },
                    move |_, _, window, _| {
                        window.on_mouse_event({
                            let entity = entity.clone();
                            move |_: &MouseUpEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                entity.update(cx, |this, _| {
                                    if this
                                        .scrollbar_drag
                                        .is_some_and(|drag| drag.target == target)
                                    {
                                        this.scrollbar_drag = None;
                                    }
                                });
                            }
                        });
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            if !event.dragging() {
                                if entity
                                    .read(cx)
                                    .scrollbar_drag
                                    .is_some_and(|drag| drag.target == target)
                                {
                                    entity.update(cx, |this, _| {
                                        this.scrollbar_drag = None;
                                    });
                                }
                                return;
                            }
                            let Some(drag) = entity
                                .read(cx)
                                .scrollbar_drag
                                .filter(|drag| drag.target == target)
                            else {
                                return;
                            };
                            let thumb_top =
                                (event.position.y - viewport.origin.y - drag.pointer_offset)
                                    .clamp(px(0.0), travel);
                            let offset = if travel > px(0.0) {
                                max_offset * (thumb_top / travel)
                            } else {
                                px(0.0)
                            };
                            handle.set_offset(point(px(0.0), -offset));
                            cx.notify(entity.entity_id());
                        });
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}
