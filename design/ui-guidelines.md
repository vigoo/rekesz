# Rekesz UI Guidelines

How UI is built in rekesz. Binding for every new surface and every change to
an existing one — for humans and agents alike. Established 2026-11-15 during
the UI redesign (`ui-redesign-plan.md`); codifies what the screenshot-tour
review found and what user feedback has enforced since 2026-10.

## 1. Design tokens

All colors, type, and spacing come from the shared token module (`src/ui.rs`,
Stage 0 of the redesign plan). Never hard-code a color, font size, or padding
in a render function when a token exists; adding a token is the answer when
none fits.

- **Type scale** — gpui's built-ins are the tokens: `text_xs` (11–12px,
  captions/chips) · `text_sm` (13–14px, body/controls) · 15–17px section
  titles (`text_lg`) · larger dialog/page titles. Two weights only: regular
  + semibold. One accent family; dim text `#8b93a0`, faint `#5c6470`, body
  `#cdd3dc`, emphasized `#eef2f8`.
- **Spacing**: multiples of 4; panel padding 12–16; related controls 8–12
  apart; groups separated by 16–24, never by color alone.
- **Surfaces**: canvas `#0b0d10`–`#101318`, panels `#14171d`–`#171b22`,
  borders `#23262e`/`#2c3340`. Photos always sit on the darkest canvas.
- **Accent** `#4f7cd9` (selection, primary). Success `#3e7d4f`, danger
  `#a04b42`. The photo canvas never tints by accent.

## 2. Control idioms

- **Buttons** (`ui::button` → `gpui_kit::component::button::Button`) have four
  variants: `primary` (one per view — the action you'd reach for first),
  `default` (outlined), `subtle` (ghost/borderless), `danger`. If two actions
  compete for `primary`, the design is wrong — pick the one that advances the
  task.
- **Chips** (small rounded rect, 11–12px) carry *state*, not actions:
  counts, filters, scopes (`person filter ✕` is a chip with a dismiss
  affordance — a chip that does something on click is a button).
- **Toggles are checkboxes (`ui::checkbox` → `gpui_kit::component::checkbox::Checkbox`)
  or segmented pairs (`ui::segmented_track` + `ui::segmented_option`)**, never
  cycling pill buttons. Pickers are floating `gpui-kit` `Select` dropdowns
  (`ui::select_field` + `SelectState<SearchableVec<ui::SelectOption<T>>>`),
  never inline-reflowing lists. Continuous numeric values (e.g. JPEG quality)
  use `gpui_kit::component::slider::{Slider, SliderState}`.
- **Switcher buttons group by function**: browsing modes (Grid/Map/People)
  form one segmented group; unrelated toggles (Developed) sit apart. After
  any header change, re-check every adjacent grouping visually — this was
  flagged twice.
- **Banners are scoped chips**: contextual offers (capture-time ordering,
  "N unreviewed suggestions — open triage") render as a single inline chip
  row belonging to the surface that understands them — never above panels
  that can't act on them.
- **Dialogs are self-contained**: all controls inside the frame, one button
  pair, visible draggable `gpui-kit` `Scrollbar` when content overflows
  (wheel-only scrolling is a defect). Always build modal dialogs with the
  shared `gpui-kit`-backed primitives in `src/ui.rs` (`ui::dialog_backdrop`
  with `Role::Dialog` and `.occlude()`, `ui::dialog_card`, `ui::dialog_title`
  / `DialogTitle`, `ui::dialog_subtitle` / `DialogDescription`,
  `ui::dialog_footer` / `DialogFooter`, `ui::inline_error`, `ui::button`, and
  `FocusTrapElement::focus_trap`) — never hand-roll a raw `div()` modal.
- **Context and popup menus** always use `gpui_kit::component::menu::PopupMenu`
  with `ui::popup_menu_item` anchored via `deferred(anchored().snap_to_window_with_margin(...))`
  so every menu shares identical surface, border, elevation shadow, occlusion,
  keyboard navigation, pointer cursor, and text contrast.
- **Application menus** are declared once via `build_workspace_menus()` and
  installed via `install_app_menus(cx)`: macOS uses the native system menu bar
  (`cx.set_menus`) while Linux and Windows render `gpui_kit::component::menu::AppMenuBar`.
- **Text inputs** always use `gpui_kit::component::input::{Input, InputState}`
  via `ui::new_input_state`, `ui::input_field`, and `ui::input_field_cleanable`
  (never a hand-rolled `div()` with `push_str`/`pop`). Do **not** call
  `cx.stop_propagation()` unconditionally on ancestor `on_key_down` handlers
  above a `gpui-kit` `Input`, or printable/IME input (`EntityInputHandler`)
  will be blocked; handle Escape via `gpui_kit::component::input::Escape`.
- **Progress bars & scrollbars & splitters**: progress bars use
  `ui::progress_bar` / `ui::progress_bar_indeterminate` (`gpui_kit::component::progress::Progress`)
  or `gpui_kit::base::{Progress, ProgressTrack, ProgressIndicator}` when an
  exact non-animated fill width selector is needed. Every scrollable container
  renders a `gpui-kit` `Scrollbar` (or `.overflow_y_scrollbar()`). Resizable
  workspace panes use `gpui_kit::component::{h_resizable, resizable_panel, ResizableState}`.
- **Root window & theme**: Windows open through `gpui_kit::open_window` (which
  wraps the view in `gpui_kit::base::Root`), sync OS dark/light appearance via
  `Theme::sync_system_appearance` + `window.observe_window_appearance`, and
  explicitly keep the photo canvas dark (`#0b0d10` / `ui::CANVAS_DEEP`). Never
  rely on GPUI's default text color, and never hard-code raw hex colors in
  render functions when a `ui::` token or `cx.theme()` token exists.
- **Tooltips** use `ui::tooltip_view` (`gpui_kit::component::tooltip::Tooltip`)
  for text tooltips and `cx.theme().popover` / `border` / `popover_foreground`
  for custom rich preview tooltips (dimensions, capture time, format, flags).

## 3. Layout rules

- **Header spans the full window width**; right panels live entirely in the
  workspace row below it. A panel that renders its own header beside the app
  header (or clips it) is a bug (C4).
- **Overlays must not occlude interactive elements.** In-flow layout beats
  floating bars; when an overlay is unavoidable (status dock, drawer), it
  anchors to an edge and never covers the primary action.
- **Footers are in-flow and span their container**; progress bars measure
  the whole task set (`N / M` of everything visible), with per-file names as
  a subtitle — per-file slices were explicit feedback.
- **Full-window modes hide library chrome deliberately** (Import hides the
  tree) and always carry an explicit exit control (`← Back to library` /
  `← Cancel import` while a job runs).
- **Modes own their banners**: a banner shown in a mode that cannot act on
  it (capture-time order in Map/People/Import) is a defect (C3).

## 4. Status text and text-in-tight-spaces

- **Status labels are precise, never optimistic.** Name the actual work,
  stage, and remaining queue; fallback text must never imply completion
  ("Importing… 7/12 files · Scan-008.jpg", not "Finishing…").
- **Dense telemetry belongs behind an affordance** (ⓘ popover, drawer
  footer), not in a header line end users read (C8). Users who want
  diagnostics can open the activity drawer — precision is preserved there,
  in full.
- **Every line in a fixed-height row truncates**: titles use light `#e1e5ec`
  + `truncate()`, status lines use muted `#9da7b6` + `truncate()`. Status
  lines that embed paths or errors are never safe untruncated.
- **Queue rows name their items** (file path), not opaque ids + folder name.

## 5. Keyboard and focus

- Plain-letter bindings (`d`, `y`, `n`, `e`, `space`) go through the **root
  key listener**; text inputs must `stop_propagation` (gpui dispatches
  keybindings before key listeners and consumes keys even for no-op
  actions).
- Every review/triage surface states its keys on screen (`Y accept · N
  reject · E not a face · ⌘Z undo`) — keyboard-first UI must be
  discoverable.
- `Esc` always means "back/out of the current sub-state"; destructive
  confirmations never bind to a single keypress.

## 6. Selectors and testability

- Every interactive element gets a `debug_selector` with a stable kebab-case
  name (`#import-start`, `#thumbnail-{index}`, `#people-face-tile-{f}-{p}`).
  Tests, the screenshot tour, and future automation all key off these.
- New surfaces: state transitions, keyboard behavior, and (for geometry)
  recorded-bounds assertions are part of the definition of done — see
  `ui-redesign-plan.md` § "UI testing strategy" for the per-area matrix.
  Geometry-dependent layouts get bounds tests, not eyeball checks.
- **`debug_bounds(..)` reflects the current painted frame** in `gpui-kit`
  (`gpui-pre` 0.3.14+): unmounted elements return `None` after a redraw, so
  both presence and absence assertions are reliable. When testing that a
  removed control also stops receiving pointer input, record its bounds
  *before* hiding it, assert `debug_bounds(...).is_none()` *after* hiding it,
  and click the saved coordinates.
- **Test harness**: headless GPUI tests open windows through
  `open_test_browser` / `open_test_browser_with`, which initialize `gpui-kit`
  and wrap `PictureBrowser` in `gpui_kit::base::Root`. Note that
  `gpui_kit::component::button::Button` activates keyboard `Enter`/`Space` on
  `KeyUpEvent` (matching real OS behavior); tests exercising keyboard
  activation of focused `Button`s dispatch both `KeyDownEvent` and
  `KeyUpEvent`.
- Status-quo risk: if a test asserts on visible text that the redesign
  rewords, update the test in the same stage — never delete an assertion to
  make a restyle pass.

## 7. Platform conventions

- The photo canvas is dark everywhere; chrome tokens may follow the system
  theme later, behind tokens only.
- Menus: macOS gets the real menu bar (the `set_menus` data), Linux keeps
  the in-window bar, Windows uses native menus; accelerators use Cmd/Ctrl
  per platform.
- Native file pickers everywhere, with one exception: pickers that must
  stay inside the catalog (the "Move to…" album destination) are in-app
  cards, so they cannot reach outside the library and are fully testable;
  dialogs stay centered cards on Windows/Linux, sheet-style is optional on
  macOS.
- Fonts resolve per platform (SF Pro / Segoe UI / system sans on Linux);
  never ship a bundled font as the default.

## 8. Process for UI changes

1. Check this doc + the relevant mockup (`design/mockups/`) before writing
   code.
2. Implement with tokens + selectors.
3. Land the UI tests required by the plan's testing matrix.
4. Re-run the screenshot tour for affected steps
   (`scripts/screenshot-tour.sh real|scratch`) and compare against the
   mockup — the tour is the pixel-level smoke test.
5. Two review sub-agents per stage (advisory-review process); all findings
   addressed before moving on.
