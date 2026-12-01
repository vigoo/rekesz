//! Unified vertical `gpui-kit` scrollbar wrapper for `UniformListScrollHandle`
//! and `ScrollHandle` viewports.

use gpui::{AnyElement, Context, ScrollHandle, UniformListScrollHandle, div, prelude::*};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle};

use crate::PictureBrowser;

pub(crate) fn render_vertical_scrollbar<H: ScrollbarHandle + Clone>(
    id: &'static str,
    handle: &H,
) -> AnyElement {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .absolute()
        .inset_0()
        .child(Scrollbar::vertical(handle))
        .into_any_element()
}

impl PictureBrowser {
    pub(crate) fn render_scrollbar(
        &self,
        id: &'static str,
        handle: &UniformListScrollHandle,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        render_vertical_scrollbar(id, handle)
    }

    pub(crate) fn render_scroll_handle_scrollbar(
        &self,
        id: &'static str,
        handle: ScrollHandle,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        render_vertical_scrollbar(id, &handle)
    }
}
