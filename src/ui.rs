//! Shared UI design tokens and small element builders (ui-redesign-plan
//! Stage 0; see `design/ui-guidelines.md`).
//!
//! Colors, type sizes, and control idioms are defined once here so every
//! surface stays consistent. Never hard-code a color or size in a render
//! function when a token exists — add a token instead.

use std::ops::{Deref, Range};

use gpui::{
    AnyElement, BoxShadow, Div, FontWeight, KeyDownEvent, SharedString, Stateful, div, point,
    prelude::*, px, rgb, rgba,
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

/// A labeled button: id, `debug_selector`, tokens, hover state, and label are
/// applied; the caller attaches `.on_click` / `.on_key_down` and extra
/// spacing.
pub fn button(
    id: &'static str,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
) -> Stateful<Div> {
    let (surface, border, text, hover) = match variant {
        ButtonVariant::Primary => (PRIMARY_SURFACE, PRIMARY_BORDER, PRIMARY_TEXT, PRIMARY_HOVER),
        ButtonVariant::Default => (DEFAULT_SURFACE, BORDER_STRONG, TEXT, DEFAULT_HOVER),
        ButtonVariant::Subtle => (PANEL, BORDER, TEXT_DIM, DEFAULT_SURFACE),
        ButtonVariant::Danger => (DANGER_SURFACE, DANGER_BORDER, DANGER_TEXT, DANGER_HOVER),
    };
    let button = div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .bg(rgb(surface))
        .text_color(rgb(text))
        .hover(move |this| this.bg(rgb(hover)))
        .child(label.into());
    // Subtle is the borderless variant (guidelines §2).
    if variant == ButtonVariant::Subtle {
        button
    } else {
        button.border_1().border_color(rgb(border))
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
) -> Stateful<Div> {
    let mut item = div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .flex_none()
        .whitespace_nowrap()
        .px_3()
        .py_1()
        .rounded_sm()
        .text_sm()
        .cursor_pointer()
        .text_color(rgb(if selected { TEXT_EMPHASIS } else { TEXT_DIM }))
        .child(label.into());
    if selected {
        item = item.bg(rgb(ACCENT_SURFACE));
    } else {
        item = item.hover(|this| this.bg(rgb(DEFAULT_HOVER)));
    }
    item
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
    }]
}

/// Elevation shadow for context menus and popup menus.
pub fn menu_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x000000b8).into(),
        offset: point(px(0.0), px(6.0)),
        blur_radius: px(18.0),
        spread_radius: px(0.0),
    }]
}

/// Subtle focus halo for focused text inputs.
pub fn focus_ring_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x4f7cd955).into(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(2.0),
    }]
}

/// Full-window translucent scrim for modal dialogs. Always sets `.occlude()`
/// and `.text_color(rgb(TEXT))` so dialogs never inherit GPUI's default black
/// text or leak pointer events to the workspace underneath.
pub fn dialog_backdrop(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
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

/// Standard modal dialog title.
pub fn dialog_title(title: impl Into<SharedString>) -> Div {
    div()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_EMPHASIS))
        .child(title.into())
}

/// Standard modal dialog subtitle / description line.
pub fn dialog_subtitle(text: impl Into<SharedString>) -> Div {
    div().text_sm().text_color(rgb(TEXT_DIM)).child(text.into())
}

/// Standard right-aligned modal dialog action footer separated by a subtle
/// divider.
pub fn dialog_footer() -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_end()
        .gap_2()
        .pt_3()
        .border_t_1()
        .border_color(rgb(ROW_DIVIDER))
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

/// Unified popup / context menu container. Every menu in the app should use
/// this so menus share identical surface, border, shadow, occlusion, and text
/// contrast.
pub fn context_menu(id: &'static str, left: f32, top: f32, width: f32) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .p_1()
        .occlude()
        .rounded_md()
        .bg(rgb(DIALOG))
        .text_color(rgb(TEXT))
        .border_1()
        .border_color(rgb(DIALOG_BORDER))
        .shadow(menu_shadow())
}

/// Non-interactive muted context header at the top of a context menu (e.g.
/// `"5 selected photos"`).
pub fn menu_header(label: impl Into<SharedString>) -> Div {
    div()
        .px_2()
        .py_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_DIM))
        .truncate()
        .child(label.into())
}

/// Subtle horizontal divider between groups of items in a popup/context menu.
pub fn menu_separator() -> Div {
    div().my_1().h(px(1.0)).w_full().bg(rgb(ROW_DIVIDER))
}

/// Standard interactive item inside [`context_menu`]. Caller attaches
/// `.on_mouse_down(MouseButton::Left, ...)` or `.on_click(...)`.
pub fn menu_item(id: &'static str, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .h(px(28.0))
        .px_2()
        .flex()
        .items_center()
        .justify_between()
        .rounded_sm()
        .text_sm()
        .text_color(rgb(TEXT))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(MENU_HOVER)).text_color(rgb(TEXT_EMPHASIS)))
        .child(label.into())
}

/// Destructive interactive item inside [`context_menu`] (e.g. `"Delete…"`).
pub fn menu_item_danger(id: &'static str, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .h(px(28.0))
        .px_2()
        .flex()
        .items_center()
        .justify_between()
        .rounded_sm()
        .text_sm()
        .text_color(rgb(ERROR_TEXT))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(DANGER_SURFACE)).text_color(rgb(DANGER_TEXT)))
        .child(label.into())
}

/// Standard checkbox with label (`design/ui-guidelines.md` §2). Caller
/// attaches `.on_click(...)`.
pub fn checkbox(id: &'static str, label: impl Into<SharedString>, checked: bool) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .text_sm()
        .text_color(rgb(TEXT))
        .child(
            div()
                .size(px(16.0))
                .flex_none()
                .rounded_xs()
                .border_1()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .when(checked, |box_div| {
                    box_div
                        .bg(rgb(ACCENT))
                        .border_color(rgb(ACCENT))
                        .text_color(rgb(TEXT_EMPHASIS))
                        .child("✓")
                })
                .when(!checked, |box_div| {
                    box_div
                        .bg(rgb(CANVAS_DEEP))
                        .border_color(rgb(DIALOG_BORDER))
                }),
        )
        .child(label.into())
}

/// Result of routing a key-down event through [`TextFieldState::handle_key_down`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextFieldKeyOutcome {
    /// Text content changed.
    Changed,
    /// Only cursor or selection changed (text unchanged).
    CursorMoved,
    /// Key was not consumed by text editing (e.g. Enter, Escape, Tab).
    Ignored,
}

/// Reusable single-line text editing state with cursor, selection, arrow-key
/// navigation, select-all, and clipboard operations.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextFieldState {
    text: String,
    /// Caret position in Unicode scalar values (`0..=text.chars().count()`).
    cursor: usize,
    /// Selection anchor in Unicode scalar values, when a selection is active.
    selection_anchor: Option<usize>,
}

impl TextFieldState {
    /// Creates a text field with the caret positioned at the end of `text`.
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self {
            text,
            cursor,
            selection_anchor: None,
        }
    }

    /// Creates a text field with all of `text` pre-selected (ideal for rename
    /// dialogs so typing immediately replaces the old name while arrow keys
    /// let the user adjust it).
    pub fn selected(text: impl Into<String>) -> Self {
        let text = text.into();
        let len = text.chars().count();
        Self {
            text,
            cursor: len,
            selection_anchor: (len > 0).then_some(0),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.chars().count();
        self.selection_anchor = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.selection_anchor = None;
    }

    pub fn select_all(&mut self) {
        let len = self.text.chars().count();
        self.cursor = len;
        self.selection_anchor = (len > 0).then_some(0);
    }

    pub fn selection_range(&self) -> Range<usize> {
        match self.selection_anchor {
            Some(anchor) if anchor < self.cursor => anchor..self.cursor,
            Some(anchor) if anchor > self.cursor => self.cursor..anchor,
            _ => self.cursor..self.cursor,
        }
    }

    pub fn selected_text(&self) -> String {
        let range = self.selection_range();
        if range.is_empty() {
            return String::new();
        }
        let start = char_to_byte_index(&self.text, range.start);
        let end = char_to_byte_index(&self.text, range.end);
        self.text[start..end].to_owned()
    }

    /// Replaces the active selection (or inserts at the cursor if empty) with
    /// `replacement`, stripping newlines so the field stays single-line.
    pub fn replace_selection(&mut self, replacement: &str) {
        let clean: String = replacement.chars().filter(|ch| !ch.is_control()).collect();
        let range = self.selection_range();
        let start = char_to_byte_index(&self.text, range.start);
        let end = char_to_byte_index(&self.text, range.end);
        self.text.replace_range(start..end, &clean);
        self.cursor = range.start + clean.chars().count();
        self.selection_anchor = None;
    }

    /// Handles standard single-line editing keystrokes: navigation
    /// (Left/Right/Home/End, with Shift selection), Backspace/Delete,
    /// Select All (Ctrl/Cmd+A), Cut/Copy/Paste (Ctrl/Cmd+X/C/V), and printable
    /// characters. Leaves Enter, Escape, and Tab to the hosting dialog.
    pub fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        read_clipboard: impl FnOnce() -> Option<String>,
        write_clipboard: impl FnOnce(String),
    ) -> TextFieldKeyOutcome {
        let key = event.keystroke.key.as_str();
        let secondary = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        let shift = event.keystroke.modifiers.shift;
        let alt = event.keystroke.modifiers.alt;
        let len = self.text.chars().count();

        if secondary && !alt {
            match key {
                "a" => {
                    self.select_all();
                    return TextFieldKeyOutcome::CursorMoved;
                }
                "c" => {
                    let selected = self.selected_text();
                    if !selected.is_empty() {
                        write_clipboard(selected);
                    }
                    return TextFieldKeyOutcome::CursorMoved;
                }
                "x" => {
                    let selected = self.selected_text();
                    if !selected.is_empty() {
                        write_clipboard(selected);
                        self.replace_selection("");
                        return TextFieldKeyOutcome::Changed;
                    }
                    return TextFieldKeyOutcome::CursorMoved;
                }
                "v" => {
                    if let Some(pasted) = read_clipboard() {
                        self.replace_selection(&pasted);
                        return TextFieldKeyOutcome::Changed;
                    }
                    return TextFieldKeyOutcome::CursorMoved;
                }
                "backspace" => {
                    if self.selection_range().is_empty() && self.cursor > 0 {
                        let start = prev_word_boundary(&self.text, self.cursor);
                        self.selection_anchor = Some(start);
                    }
                    if !self.selection_range().is_empty() {
                        self.replace_selection("");
                        return TextFieldKeyOutcome::Changed;
                    }
                    return TextFieldKeyOutcome::CursorMoved;
                }
                _ => return TextFieldKeyOutcome::Ignored,
            }
        }

        if alt {
            return TextFieldKeyOutcome::Ignored;
        }

        match key {
            "left" | "right" | "home" | "end" => {
                let old_cursor = self.cursor;
                let range = self.selection_range();
                self.cursor = match key {
                    "left" => {
                        if !shift && !range.is_empty() {
                            range.start
                        } else {
                            self.cursor.saturating_sub(1)
                        }
                    }
                    "right" => {
                        if !shift && !range.is_empty() {
                            range.end
                        } else {
                            self.cursor.saturating_add(1).min(len)
                        }
                    }
                    "home" => 0,
                    "end" => len,
                    _ => self.cursor,
                };
                if shift {
                    self.selection_anchor.get_or_insert(old_cursor);
                } else {
                    self.selection_anchor = None;
                }
                TextFieldKeyOutcome::CursorMoved
            }
            "backspace" => {
                if self.selection_range().is_empty() {
                    if self.cursor == 0 {
                        return TextFieldKeyOutcome::CursorMoved;
                    }
                    self.selection_anchor = Some(self.cursor - 1);
                }
                self.replace_selection("");
                TextFieldKeyOutcome::Changed
            }
            "delete" => {
                if self.selection_range().is_empty() {
                    if self.cursor >= len {
                        return TextFieldKeyOutcome::CursorMoved;
                    }
                    self.selection_anchor = Some(self.cursor + 1);
                }
                self.replace_selection("");
                TextFieldKeyOutcome::Changed
            }
            "enter" | "escape" | "tab" | "up" | "down" => TextFieldKeyOutcome::Ignored,
            _ => {
                let inserted = event
                    .keystroke
                    .key_char
                    .as_deref()
                    .or_else(|| (key == "space").then_some(" "));
                if let Some(text) = inserted
                    && !text.is_empty()
                    && !text.chars().all(|ch| ch.is_control())
                {
                    self.replace_selection(text);
                    return TextFieldKeyOutcome::Changed;
                }
                TextFieldKeyOutcome::Ignored
            }
        }
    }
}

impl Deref for TextFieldState {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

fn char_to_byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte_index, _)| byte_index)
}

fn prev_word_boundary(text: &str, cursor: usize) -> usize {
    let chars: Vec<char> = text.chars().take(cursor).collect();
    let mut index = chars.len();
    while index > 0 && chars[index - 1].is_whitespace() {
        index -= 1;
    }
    while index > 0 && !chars[index - 1].is_whitespace() {
        index -= 1;
    }
    index
}

/// Renders a single-line text input with high-contrast text, visible focus
/// border + halo, selection highlight, and cursor caret.
///
/// The caller attaches `.on_click(...)` / `.on_mouse_down(...)` /
/// `.track_focus(...)` / `.on_key_down(...)` as appropriate for its modal or
/// inline focus model.
pub fn text_input(
    id: &'static str,
    state: &TextFieldState,
    placeholder: impl Into<SharedString>,
    focused: bool,
    has_error: bool,
) -> Stateful<Div> {
    let border_color = if has_error {
        DANGER_BORDER
    } else if focused {
        ACCENT
    } else {
        BORDER_STRONG
    };
    let caret = || {
        div()
            .debug_selector(move || format!("#{id}-caret"))
            .flex_none()
            .w(px(2.0))
            .h(px(16.0))
            .bg(rgb(TEXT_EMPHASIS))
    };

    let content: AnyElement = if state.text().is_empty() {
        div()
            .flex()
            .items_center()
            .min_w_0()
            .w_full()
            .overflow_hidden()
            .when(focused, |row| row.child(caret()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(TEXT_FAINT))
                    .child(placeholder.into()),
            )
            .into_any_element()
    } else {
        let range = state.selection_range();
        let text = state.text();
        let mut row = div()
            .flex()
            .items_center()
            .min_w_0()
            .w_full()
            .overflow_hidden()
            .whitespace_nowrap();
        if !range.is_empty() {
            let start = char_to_byte_index(text, range.start);
            let end = char_to_byte_index(text, range.end);
            let before = &text[..start];
            let selected = &text[start..end];
            let after = &text[end..];
            if !before.is_empty() {
                row = row.child(
                    div()
                        .flex_none()
                        .text_color(rgb(TEXT_EMPHASIS))
                        .child(before.to_owned()),
                );
            }
            row = row.child(
                div()
                    .flex_none()
                    .rounded_xs()
                    .bg(rgb(if focused { ACCENT } else { ACCENT_SURFACE }))
                    .text_color(rgb(TEXT_EMPHASIS))
                    .child(selected.to_owned()),
            );
            if !after.is_empty() {
                row = row.child(
                    div()
                        .flex_none()
                        .text_color(rgb(TEXT_EMPHASIS))
                        .child(after.to_owned()),
                );
            }
        } else {
            let split = char_to_byte_index(text, state.cursor());
            let before = &text[..split];
            let after = &text[split..];
            if !before.is_empty() {
                row = row.child(
                    div()
                        .flex_none()
                        .text_color(rgb(TEXT_EMPHASIS))
                        .child(before.to_owned()),
                );
            }
            if focused {
                row = row.child(caret());
            }
            if !after.is_empty() {
                row = row.child(
                    div()
                        .flex_none()
                        .text_color(rgb(TEXT_EMPHASIS))
                        .child(after.to_owned()),
                );
            }
        }
        row.into_any_element()
    };

    let mut box_div = div()
        .id(id)
        .debug_selector(move || format!("#{id}"))
        .h(px(34.0))
        .px_2p5()
        .rounded_sm()
        .border_1()
        .border_color(rgb(border_color))
        .bg(rgb(CANVAS_DEEP))
        .text_sm()
        .text_color(rgb(TEXT_EMPHASIS))
        .cursor_text()
        .flex()
        .items_center()
        .child(content);
    if focused && !has_error {
        box_div = box_div.shadow(focus_ring_shadow());
    }
    box_div
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Keystroke, Modifiers};
    use test_r::test;

    fn key_event(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_owned(),
                key_char: key_char.map(str::to_owned),
            },
            is_held: false,
        }
    }

    #[test]
    fn text_field_typing_cursor_navigation_and_deletion() {
        let mut field = TextFieldState::new("abc");
        assert_eq!(field.cursor(), 3);
        let outcome =
            field.handle_key_down(&key_event("left", None, Modifiers::none()), || None, |_| {});
        assert_eq!(outcome, TextFieldKeyOutcome::CursorMoved);
        assert_eq!(field.cursor(), 2);

        let outcome = field.handle_key_down(
            &key_event("x", Some("x"), Modifiers::none()),
            || None,
            |_| {},
        );
        assert_eq!(outcome, TextFieldKeyOutcome::Changed);
        assert_eq!(field.text(), "abxc");
        assert_eq!(field.cursor(), 3);

        field.handle_key_down(&key_event("home", None, Modifiers::none()), || None, |_| {});
        assert_eq!(field.cursor(), 0);
        field.handle_key_down(
            &key_event("delete", None, Modifiers::none()),
            || None,
            |_| {},
        );
        assert_eq!(field.text(), "bxc");
    }

    #[test]
    fn text_field_select_all_and_clipboard() {
        let mut field = TextFieldState::selected("Selection 1");
        assert_eq!(field.selected_text(), "Selection 1");

        let mut copied = String::new();
        field.handle_key_down(
            &key_event(
                "c",
                None,
                Modifiers {
                    control: true,
                    ..Modifiers::none()
                },
            ),
            || None,
            |s| copied = s,
        );
        assert_eq!(copied, "Selection 1");

        // Typing replaces pre-selected text in one stroke.
        field.handle_key_down(
            &key_event("T", Some("T"), Modifiers::shift()),
            || None,
            |_| {},
        );
        assert_eq!(field.text(), "T");
        assert_eq!(field.cursor(), 1);

        // Paste inserts at cursor and strips control characters.
        field.handle_key_down(
            &key_event(
                "v",
                None,
                Modifiers {
                    control: true,
                    ..Modifiers::none()
                },
            ),
            || Some("rip\n1".to_owned()),
            |_| {},
        );
        assert_eq!(field.text(), "Trip1");
    }

    #[test]
    fn text_field_ignores_dialog_control_keys() {
        let mut field = TextFieldState::new("hello");
        for key in ["enter", "escape", "tab"] {
            assert_eq!(
                field.handle_key_down(&key_event(key, None, Modifiers::none()), || None, |_| {}),
                TextFieldKeyOutcome::Ignored
            );
        }
    }
}
