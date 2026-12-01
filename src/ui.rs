//! Shared UI design tokens and small element builders (ui-redesign-plan
//! Stage 0; see `design/ui-guidelines.md`).
//!
//! Colors, type sizes, and control idioms are defined once here so every
//! surface stays consistent. Never hard-code a color or size in a render
//! function when a token exists — add a token instead.

use std::rc::Rc;

use gpui::{
    AnyView, App, AppContext as _, BoxShadow, Div, Entity, FontWeight, MouseButton, Role,
    SharedString, Stateful, Window, div, point, prelude::*, px, rgb, rgba,
};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::{DialogDescription, DialogFooter, DialogTitle},
    input::{Input, InputState},
    menu::PopupMenuItem,
    progress::Progress,
    select::{SearchableVec, Select, SelectItem, SelectState},
    tooltip::Tooltip,
};

/// Photo canvas (the darkest background; images sit on this).
pub const CANVAS_DEEP: u32 = 0x0b0d10;
/// Window canvas behind panels.
pub const CANVAS: u32 = 0x101318;
/// Raised panel background (sidebars, rails, inspector).
pub const PANEL: u32 = 0x171b22;
/// Dialog card background: the one surface every dialog in the app uses.
pub const DIALOG: u32 = 0x252932;
/// Dialog card outer border.
pub const DIALOG_BORDER: u32 = 0x4a5260;
/// Inset panel background (headers, docks, segmented tracks).
pub const PANEL_SUNK: u32 = 0x14171d;
pub const BORDER: u32 = 0x23262e;
pub const BORDER_STRONG: u32 = 0x2c3340;
/// Subtle row separator inside dialogs and sidebars.
pub const ROW_DIVIDER: u32 = 0x30343d;
pub const TEXT: u32 = 0xcdd3dc;
pub const TEXT_DIM: u32 = 0x8b93a0;
pub const TEXT_FAINT: u32 = 0x5c6470;
pub const TEXT_EMPHASIS: u32 = 0xeef2f8;
/// Fixed-height list row title text (`design/ui-guidelines.md` §4).
pub const ROW_TITLE: u32 = 0xe1e5ec;
/// Fixed-height list row muted status text (`design/ui-guidelines.md` §4).
pub const STATUS_TEXT: u32 = 0x9da7b6;
pub const ACCENT: u32 = 0x4f7cd9;
pub const ACCENT_SURFACE: u32 = 0x243045;
pub const ACCENT_BORDER: u32 = 0x3c5f9e;
pub const ACCENT_TEXT: u32 = 0xcfe0f8;
pub const INFO_SURFACE: u32 = 0x1a2130;
pub const INFO_BORDER: u32 = 0x31456b;
pub const INFO_TEXT: u32 = 0x8fb0e8;
pub const INFO_HOVER: u32 = 0x22304a;
pub const SUCCESS: u32 = 0x3e7d4f;
pub const PRIMARY_SURFACE: u32 = 0x2c4a7c;
pub const PRIMARY_BORDER: u32 = 0x3c5f9e;
pub const PRIMARY_TEXT: u32 = 0xeaf1fb;
pub const PRIMARY_HOVER: u32 = 0x35568c;
pub const DEFAULT_SURFACE: u32 = 0x1d222b;
pub const DEFAULT_HOVER: u32 = 0x252b35;
pub const CONTROL_SURFACE: u32 = 0x343943;
pub const CONTROL_HOVER: u32 = 0x465064;
pub const DANGER_SURFACE: u32 = 0x5a2d28;
pub const DANGER_BORDER: u32 = 0x7c3f36;
pub const DANGER_TEXT: u32 = 0xf2d7d3;
pub const DANGER_HOVER: u32 = 0x6b382f;
/// High-water capacity warning fill (e.g. map cache bar >= 90%).
pub const CAPACITY_WARN: u32 = 0xc06052;
pub const ERROR_TEXT: u32 = 0xe8a598;
/// Neutral chip/button label color.
pub const CHIP_TEXT: u32 = 0xaeb6c2;
/// The translucent scrim behind a modal card.
pub const SCRIM: u32 = 0x000000aa;
/// Translucent floating bar background (e.g. bottom floating mode switcher).
pub const FLOATING_BAR: u32 = 0x202630ee;
/// Pane splitter idle and hover fills.
pub const SPLITTER: u32 = 0x30343d;
pub const SPLITTER_HOVER: u32 = 0x5577aa;
/// The scrollbar thumb, and its hover color.
pub const SCROLL_THUMB: u32 = 0x596273;
pub const SCROLL_THUMB_HOVER: u32 = 0x788397;
/// Menu-item hover surface (legacy menus; new menus use tokens).
pub const MENU_HOVER: u32 = 0x3b4658;
/// A quiet button that is not on offer right now.
pub const TEXT_INACTIVE: u32 = 0x5c6470;

/// Visual weight of a [`button`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ButtonVariant {
    /// The one advancing action of the current view.
    Primary,
    /// Standard secondary action.
    Default,
    /// Borderless quiet action.
    Subtle,
    /// Destructive or cancelling action.
    Danger,
}

/// A labeled `gpui-kit` button: id, `debug_selector`, variant, and label are
/// applied; the caller attaches `.on_click` / `.on_key_down` and extra
/// spacing.
pub fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
) -> Button {
    let id = id.into();
    let selector = format!("#{id}");
    let button = Button::new(id)
        .small()
        .label(label.into())
        .debug_selector(move || selector.clone());
    match variant {
        ButtonVariant::Primary => button.primary(),
        ButtonVariant::Default => button.outline(),
        ButtonVariant::Subtle => button.ghost(),
        ButtonVariant::Danger => button.danger(),
    }
}

/// Visual weight of a [`chip`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChipVariant {
    /// Neutral state chip (counts, scopes).
    Default,
    /// Informational accent chip (offers, hints).
    Info,
}

/// A non-interactive state chip. Chips carry state, not actions; an
/// element that acts on click is a `button`.
pub fn chip(text: impl Into<SharedString>, variant: ChipVariant) -> Div {
    let (surface, border, text_color) = match variant {
        ChipVariant::Default => (DEFAULT_SURFACE, BORDER_STRONG, CHIP_TEXT),
        ChipVariant::Info => (INFO_SURFACE, INFO_BORDER, INFO_TEXT),
    };
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .text_xs()
        .bg(rgb(surface))
        .border_1()
        .border_color(rgb(border))
        .text_color(rgb(text_color))
        .child(text.into())
}

/// One option button inside a segmented pair (`design/ui-guidelines.md` §2).
/// Caller attaches `.on_click(...)` and places both options inside
/// [`segmented_track`].
pub fn segmented_option(
    id: &'static str,
    label: impl Into<SharedString>,
    selected: bool,
) -> Button {
    let button = Button::new(id)
        .small()
        .compact()
        .label(label.into())
        .selected(selected)
        .debug_selector(move || format!("#{id}"));
    if selected {
        button.secondary()
    } else {
        button.ghost()
    }
}

/// A themed `gpui-kit` horizontal progress bar for a `0.0..=1.0` fraction.
pub fn progress_bar(id: &'static str, fraction: f32) -> Progress {
    Progress::new(id)
        .small()
        .value((fraction * 100.0).clamp(0.0, 100.0))
}

/// An indeterminate `gpui-kit` horizontal progress bar.
pub fn progress_bar_indeterminate(id: &'static str) -> Progress {
    Progress::new(id).small().loading(true)
}

/// Builds a themed `gpui-kit` text tooltip view.
pub fn tooltip_view(text: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::new(text.into()).build(window, cx)
}

/// Outer container track for a segmented pair, carrying the pair's stable
/// `debug_selector`.
pub fn segmented_track(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .p(px(2.0))
        .rounded_md()
        .bg(rgb(PANEL_SUNK))
        .border_1()
        .border_color(rgb(BORDER_STRONG))
}

/// Formats a byte count in binary MiB/GiB units for dialogs, status bars, and
/// import capacity summaries.
pub fn format_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

/// The standard header row height including its bottom border; right
/// panels and dropdowns align against it.
pub const HEADER_HEIGHT: f32 = 44.0;

/// The standard 44px header row: full window width, panels sit below it.
pub fn header_row() -> Div {
    div()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .px_4()
        .bg(rgb(PANEL))
        .border_b_1()
        .border_color(rgb(BORDER_STRONG))
        .text_sm()
        .text_color(rgb(TEXT))
}

/// Elevation shadow for modal dialog cards.
pub fn dialog_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x000000cc).into(),
        offset: point(px(0.0), px(12.0)),
        blur_radius: px(32.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Elevation shadow for context menus and popup menus.
pub fn menu_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x000000b8).into(),
        offset: point(px(0.0), px(6.0)),
        blur_radius: px(18.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Full-window translucent scrim for modal dialogs. Always sets `Role::Dialog`,
/// `.occlude()`, and `.text_color(rgb(TEXT))` so dialogs never inherit GPUI's
/// default black text or leak pointer events to the workspace underneath.
pub fn dialog_backdrop(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Dialog)
        .debug_selector(move || format!("#{id}"))
        .absolute()
        .inset_0()
        .occlude()
        .bg(rgba(SCRIM))
        .text_color(rgb(TEXT))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p_4()
}

/// Centered modal dialog card: consistent surface, border, elevation shadow,
/// and readable text color (`design/ui-guidelines.md` §2).
pub fn dialog_card(id: &'static str, width: f32) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .w(px(width))
        .max_w_full()
        .rounded_lg()
        .bg(rgb(DIALOG))
        .text_color(rgb(TEXT))
        .border_1()
        .border_color(rgb(DIALOG_BORDER))
        .shadow(dialog_shadow())
        .flex()
        .flex_col()
}

/// Standard modal dialog title (`gpui-kit` [`DialogTitle`]).
pub fn dialog_title(title: impl Into<SharedString>) -> DialogTitle {
    DialogTitle::new()
        .text_lg()
        .text_color(rgb(TEXT_EMPHASIS))
        .child(title.into())
}

/// Standard modal dialog subtitle / description (`gpui-kit` [`DialogDescription`]).
pub fn dialog_subtitle(text: impl Into<SharedString>) -> DialogDescription {
    DialogDescription::new()
        .text_sm()
        .text_color(rgb(TEXT_DIM))
        .child(text.into())
}

/// Standard right-aligned modal dialog action footer (`gpui-kit` [`DialogFooter`])
/// separated by a subtle divider.
pub fn dialog_footer() -> DialogFooter {
    DialogFooter::new()
        .flex_none()
        .pt_3()
        .border_t_1()
        .border_color(rgb(ROW_DIVIDER))
}

/// Creates a single-line `gpui-kit` [`InputState`] with optional initial text
/// and pre-selection.
pub fn new_input_state(
    window: &mut Window,
    cx: &mut App,
    placeholder: impl Into<SharedString>,
    initial: impl Into<SharedString>,
    select_all: bool,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let initial = initial.into();
    let state = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder(placeholder);
        if !initial.is_empty() {
            s = s.default_value(initial);
        }
        s
    });
    if select_all {
        state.update(cx, |s, cx| s.select_all(window, cx));
    }
    state
}

/// Renders a `gpui-kit` [`Input`] wrapped in a container carrying `#id` as a
/// `debug_selector`.
pub fn input_field(id: &'static str, state: &Entity<InputState>) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .w_full()
        .child(Input::new(state).id(id).small())
}

/// Renders a clearable `gpui-kit` [`Input`] (e.g. search fields) wrapped in a
/// container carrying `#id` as a `debug_selector`.
pub fn input_field_cleanable(id: &'static str, state: &Entity<InputState>) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .w_full()
        .child(Input::new(state).id(id).small().cleanable(true))
}

/// Section heading inside dialogs and inspector forms.
pub fn section_heading(label: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_DIM))
        .child(label.into())
}

/// Inline validation error banner inside dialogs and forms.
pub fn inline_error(message: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded_sm()
        .bg(rgb(DANGER_SURFACE))
        .border_1()
        .border_color(rgb(DANGER_BORDER))
        .text_sm()
        .text_color(rgb(DANGER_TEXT))
        .child(message.into())
}

/// Builds a `gpui-kit` [`PopupMenuItem`] carrying a stable `debug_selector`
/// that activates cleanly on mouse-down, click, or keyboard Enter.
pub fn popup_menu_item(
    id: &'static str,
    label: impl Into<SharedString>,
    danger: bool,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    let label = label.into();
    let on_activate = Rc::new(on_activate);
    let on_down = Rc::clone(&on_activate);
    PopupMenuItem::element(move |_window, cx| {
        let on_down = Rc::clone(&on_down);
        div()
            .id(id)
            .debug_selector(move || format!("#{id}"))
            .w_full()
            .text_sm()
            .when(danger, |this| this.text_color(cx.theme().danger))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                on_down(window, cx);
                cx.stop_propagation();
            })
            .child(label.clone())
    })
    .on_click(move |_, window, cx| {
        on_activate(window, cx);
    })
}

/// Standard `gpui-kit` checkbox with label (`design/ui-guidelines.md` §2).
/// Caller attaches `.on_click(...)` or `.on_change(...)`.
pub fn checkbox(id: &'static str, label: impl Into<SharedString>, checked: bool) -> Checkbox {
    Checkbox::new(id)
        .label(label.into())
        .checked(checked)
        .debug_selector(move || format!("#{id}"))
}

/// One labeled item inside a `gpui-kit` [`Select`] dropdown carrying a stable
/// `#<option_prefix>-<index>` `debug_selector`.
#[derive(Clone, Debug)]
pub struct SelectOption<T: Clone + PartialEq + 'static> {
    pub value: T,
    pub label: SharedString,
    pub option_prefix: &'static str,
    pub index: usize,
}

impl<T: Clone + PartialEq + 'static> SelectItem for SelectOption<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let prefix = self.option_prefix;
        let index = self.index;
        div()
            .id((prefix, index))
            .debug_selector(move || format!("#{prefix}-{index}"))
            .w_full()
            .truncate()
            .child(self.label.clone())
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

/// Renders a `gpui-kit` [`Select`] wrapped in a container carrying `#id` as a
/// `debug_selector`.
pub fn select_field<T: Clone + PartialEq + 'static>(
    id: &'static str,
    state: &Entity<SelectState<SearchableVec<SelectOption<T>>>>,
    disabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .w_full()
        .child(Select::new(state).id(id).small().disabled(disabled))
}
