# Rekesz UX Review & Redesign Proposals

*Generated from an automated screenshot tour (2026-11-15). 43 captures: 31 real-library
surfaces in [`screenshots/real/`](screenshots/real/manifest.tsv), 12 scratch-library
transient states in [`screenshots/scratch/`](screenshots/scratch/manifest.tsv).
Rendered redesign mockups live in [`mockups/`](mockups/) and are embedded below.*

The app is functionally deep; the issues below are almost all about **visual hierarchy,
consistency, density, and platform fit** rather than missing functionality.

---

## 1. Cross-cutting findings

These repeat on nearly every capture and are the highest-leverage fixes:

| # | Finding | Evidence |
|---|---------|----------|
| C1 | **No typographic scale.** Almost all text is the same ~14px gray; headers, captions, metadata, and button labels are visually equal, so nothing leads the eye. | [grid-demo](screenshots/real/grid-demo.png), [people-overview](screenshots/real/people-overview.png) |
| C2 | **Panel/section chrome is inconsistent.** The directory tree, sources rail, options rail, job queue, and develop inspector each use different background tints, paddings, and separators. Panels don't read as one system. | [import-sources](screenshots/real/import-sources.png) vs [job-queue-panel](screenshots/real/job-queue-panel.png) vs [scanner-panel](screenshots/real/scanner-panel.png) |
| C3 | **Stale-context banners bleed across modes.** The grid's "Capture times are available…" banner stays visible in Map, People, and Import modes where capture-time ordering is meaningless. | [map-view](screenshots/real/map-view.png), [people-overview](screenshots/real/people-overview.png), [scanner-panel](screenshots/real/scanner-panel.png) |
| C4 | **Right panels overlap the header.** The Job Queue panel's own header ("Job queue · N analyzed…") renders at the same height as the app header, colliding with the mode switcher ("Peopl" truncated). The develop inspector's title overlaps its filename line. | [job-queue-panel](screenshots/real/job-queue-panel.png), [develop-inspector](screenshots/real/develop-inspector.png) |
| C5 | **Path-as-title.** The header shows a full filesystem path ("/mnt/pictures/Pictures/2026/Ázsia 2026/2026-02-01 — 4 selected"), costing ~700px of the most valuable row for information the tree already shows. | [grid-demo](screenshots/real/grid-demo.png) |
| C6 | **Huge, low-information tiles.** Grid/import tiles are ~300px with a filename caption only; 2 columns + ~800px of dead space at 1440px width. Import tiles add size ("2.2 MiB") but no capture time or duplicates state. | [import-listing](screenshots/real/import-listing.png) |
| C7 | **Primary actions aren't visually ranked.** "Baseline (no adjustments)", "Quick +", "Apply capture-time order", "Resume analysis" all share one button style; destructive/primary/secondary are hard to tell apart at a glance. | [grid-demo](screenshots/real/grid-demo.png), [people-overview](screenshots/real/people-overview.png) |
| C8 | **Dense telemetry shown to end users.** People header shows "Schema 7 · detector yunet-2023mar+sface-2021dec · policy v1 active (718eb9adee17) · 108132 indexed assets…" — truncated at the window edge. Face tiles repeat "Suggested: bofii · RekeszDetected · rekesz · 87%" on every card. | [people-overview](screenshots/real/people-overview.png), [people-detail](screenshots/real/people-detail.png) |

---

## 2. Area-by-area critique

### 2.1 Window frame, menu bar, mode switcher
![grid-demo](screenshots/real/grid-demo.png)

- Linux-only in-window menu bar (File/View) with 7 items total; fine, but it visually merges with the header below it (same background, no separator).
- Mode switcher (Grid/Map/People) sits far right next to "Quick +" and "Baseline (no adjustments)" — three unrelated groups of controls in one row, no grouping separators.
- The floating switcher variant ([switcher-floating](screenshots/scratch/switcher-floating.png)) is a reasonable mobile-style pattern but overlaps content with no scrim and lacks keyboard hints.

### 2.2 Directory tree sidebar
- Rows are comfortable but the selected row uses the same blue as tiles/switcher, and hover/selected/expanded states are only subtly different.
- The special "Hidden" pseudo-node and the `!`/`…`/`▸` text glyphs are functional but look unpolished next to the rest (text-as-icon).
- No scroll shadow/edge when the tree overflows; the custom scrollbar is thin and easy to miss.

### 2.3 Library grid + banners
![grid-selection](screenshots/real/grid-selection.png)

- C5/C6 dominate: path title + oversized tiles + filename-only captions.
- Selection highlight (blue tile bg + border) is good; the "N selected" count is buried mid-title.
- Four different banners (capture-time, recursive, editor, viewer) can stack with the header — on [people-overview](screenshots/real/people-overview.png) two of them are visible simultaneously in a People view where neither applies (C3).
- Tooltip ([grid-tooltip](screenshots/real/grid-tooltip.png)) is informative (resolution, capture time, format, developed) — the best-designed micro-surface in the app; its density should become the norm, not the exception.

### 2.4 Image viewer + develop inspector
![viewer-fit](screenshots/real/viewer-fit.png)
![develop-inspector](screenshots/real/develop-inspector.png)

- The viewer itself is clean (image-first, dark surround). "← Back" is the only affordance; zoom state ("Fit"/"1:1") is invisible.
- Develop inspector (C4): title overlaps filename; rows are label-over-value in a cramped 320px column with no section grouping (Lightroom groups: Light/Color/Effects/Detail); numeric-only values ("-62.00") without units or slider context.
- "Developed" / "Baseline (no adjustments)" toggle sits in the header, far from the inspector it controls.

### 2.5 Import module
![import-listing](screenshots/real/import-listing.png)

- Strong 3-pane structure (sources / listing / options) — the app's best layout bones.
- Sources rail mixes System volumes, scanner, and folders with identical rows; free-space text ("140.66 GiB free of 1863.02 GiB") on every row is noise.
- Options rail: "No destination picked" is the only state carrying urgency (red) — good — but the Import button's disabled variants ("Import 0 photos", "Pick a destination folder") are gray-on-gray.
- The whole-directory thumbnail footer's progress bar is ~40px wide inside a 1900px footer ([import-listing](screenshots/real/import-listing.png) bottom) — reads as a glitch.
- Import progress footer (scratch: [import-progress](screenshots/scratch/import-progress.png)) is well-structured (N/M, bytes, current file, Cancel).
- The report dialog ([import-report](screenshots/scratch/import-report.png)) is a small centered card; success/error share the same visual weight and the dialog lacks the imported-photos summary grid.

### 2.6 Scanner panel
![scanner-panel](screenshots/real/scanner-panel.png)

- The preview box + draggable region with handles is a genuinely good custom control.
- "Select all / Select new / None" header buttons render in scanner mode where they do nothing; "Ready · 300 dpi · Color", "region 147×199 mm", "Full area", both comboboxes, "Preview/Scan", "Batch: 0 scans" form an unstructured button pile (7 controls, 5 styles).
- The capture-time banner (C3) sits above all of this.

### 2.7 People
![people-overview](screenshots/real/people-overview.png)
![people-detail](screenshots/real/people-detail.png)

- Overview: special cards (Review queue / Unnamed faces) look identical to person cards but behave differently; skeleton "Loading..." cards have fixed height that doesn't match loaded cards; the diagnostics line (C8) truncates.
- Detail: every tile repeats the full suggestion provenance (C8); Accept/Reject buttons per tile are the right idea but low-contrast; keyboard review flow (this feature exists!) is invisible — no key hints.
- Page controls ("Previous · Page 1 · Next") share a row with Rename/Merge/Undo — two different navigation layers merged.

### 2.8 Map
![map-view](screenshots/real/map-view.png)

- Clean canvas; markers are readable; the status chip ("Located 103 of 517 images · Bundled map · online detail disabled") is honest but jargon-y ("online detail").
- Bundled-map land color (olive) clashes with the app's blue-gray palette.
- Permission overlay ([map-permission-overlay](screenshots/real/map-permission-overlay.png)) is a centered card over an empty map — fine, but its two buttons are same-weight.

### 2.9 Dialogs
![dialog-settings](screenshots/real/dialog-settings.png)

- Settings is one flat 14-row list mixing library, workers, faces, map, pairs — no grouping, no search; the two "Browse…" rows look like buttons but act on text paths beside them.
- Cache statistics ([dialog-cache-statistics](screenshots/real/dialog-cache-statistics.png)) is a wall of label:value rows with one bar; numbers without trends or context.
- Lightroom import ([dialog-lightroom-import](screenshots/real/dialog-lightroom-import.png)) and selection dialogs are minimal — acceptable, but the selection dialog's hand-rolled caret renders as a text glyph.

### 2.10 Job queue panel
![job-queue-panel](screenshots/real/job-queue-panel.png)

- C4 overlap aside, rows are informative (rank, activity, cancel). The durable face summary line is C8-grade telemetry. The panel is a debug surface wearing a production costume.

---

## 3. Platform conventions audit (the "native" ask)

| Concern | Today | Linux (KDE/GNOME) | macOS | Windows |
|---------|-------|-------------------|-------|---------|
| Menu bar | In-window on Linux only; native `set_menus` data exists | OK-ish; GNOME users expect app menu in the shell, KDE in-window — current is fine | **Should use the real macOS menu bar** (gpui supports it); in-window bar reads as non-native | Native `set_menus` already wires Win32 menus — keep |
| Window chrome | Server-side decorations | Good | Good | Good; consider `window_min_size` |
| Dialogs | All hand-rolled centered cards | Acceptable | macOS users expect sheet-style modals sliding from the titlebar; centered floating cards read Windows-y | Centered dialogs are the Windows norm — current is right |
| File pickers | Native (`prompt_for_paths`) | ✓ | ✓ | ✓ |
| Scrollbars | Custom thin overlays | Acceptable (web-style) | macOS expects overlay auto-hiding scrollbars — current is close | Windows users expect always-visible compact scrollbars; consider wider thumb |
| Fonts | GPUI default stack | ✓ | Should confirm SF Pro via system font resolution | Segoe UI via font stack — verify |
| Theme | Fixed dark palette | Fine for photo apps (Lightroom-style) | Should follow system dark/light at least for chrome; photo canvas stays dark | Same |
| Keybindings | Arrow/Enter/Space/Esc/Ctrl-Shift-J | Fine | Cmd-based equivalents needed (Cmd-, for settings etc.) | Ctrl-based — matches current |
| Tricky items | Hand-rolled comboboxes, context menus, tooltips | OK | Context menus should use NSMenu look (already similar); comboboxes should look like NSPopUpButton on macOS | Combobox should look like a Windows combo (affordance arrow already present) |

**Bottom line:** the widget set is hand-drawn, so it looks *identical* on all three platforms —
which is cross-platform consistent but native nowhere. The pragmatic native-feel strategy is:
(a) real per-platform menus (already half-done), (b) platform-default fonts + a design-token
system so palette/spacing can adapt per OS, (c) keep the dark photo canvas everywhere,
(d) light chrome surfaces follow the platform theme.

---

## 4. Design-direction alternatives (rendered mockups)

Each area has two alternatives; the intent is a *direction pick per area*, not a final design.
All mockups are hand-built HTML at 1440×900 (2× PNG) in [`mockups/`](mockups/).

### A. Header + library grid
| | Current | Alternative A — "Pro ledger" | Alternative B — "Photo-first" |
|---|---------|------------------------------|-------------------------------|
| Mockup | [grid-demo](screenshots/real/grid-demo.png) | [mockups/grid-a.png](mockups/grid-a.png) | [mockups/grid-b.png](mockups/grid-b.png) |
| Idea | — | Compact 24px breadcrumb header (folder name + count, path in tooltip), 200px adaptive tiles with capture-time captions, banner collapsed into a single inline chip, strict 4px spacing grid, two-tone type scale | Chrome-free canvas: header auto-hides on scroll, tiles edge-to-edge with captions only on hover, filmstrip-style selection counter overlay, softer neutral background so photos dominate. **The persistent tree is deliberately dropped** — navigation moves to clickable breadcrumbs plus an *on-demand translucent folder drawer* (shown open in the mockup, opened from the "▤ Folders" button); trade-off: you lose the always-visible tree, free-space info, and the Hidden-node workflow |

### B. Import module
| | Current | Alternative A — "Structured console" | Alternative B — "Guided flow" |
|---|---------|--------------------------------------|-------------------------------|
| Mockup | [import-listing](screenshots/real/import-listing.png) | [mockups/import-a.png](mockups/import-a.png) | [mockups/import-b.png](mockups/import-b.png) |
| Idea | — | One 48px module toolbar (Back · source breadcrumb · selection tools · Import N), source rail with type icons and space bars instead of GiB text, options rail with grouped sections and a real destination card, sticky bottom action bar with progress | Wizard stages (1 Choose source → 2 Review → 3 Destination → 4 Done) with the grid as stage 2; fewer simultaneous controls, big Import CTA, progress becomes a full stage |

### C. People review
| | Current | Alternative A — "Calm review" | Alternative B — "Keyboard triage" |
|---|---------|-------------------------------|-----------------------------------|
| Mockup | [people-detail](screenshots/real/people-detail.png) | [mockups/people-a.png](mockups/people-a.png) | [mockups/people-b.png](mockups/people-b.png) |
| Idea | — | Strip provenance to "87% · IMG_3226.JPG", one hover action bar per card, person header with avatar + counts + segmented page control, diagnostics moved into an ⓘ popover | Full-bleed one-face-at-a-time triage view with Y/N/E keys and progress rail, grid only as an overview; designed for the 58k-suggestion backlog |

### D. Settings dialog
| | Current | Alternative A — "Grouped pages" | Alternative B — "Single scroll, sections" |
|---|---------|---------------------------------|-------------------------------------------|
| Mockup | [dialog-settings](screenshots/real/dialog-settings.png) | [mockups/settings-a.png](mockups/settings-a.png) | [mockups/settings-b.png](mockups/settings-b.png) |
| Idea | — | Sidebar categories (Library · Performance · Faces · Map · Import) with search, restart-required badges inline | Same flat list but with section headers, descriptions, and aligned control column |

### E. Job queue / background strip
| | Current | Alternative A — "Status dock" | Alternative B — "Activity drawer" |
|---|---------|-------------------------------|-----------------------------------|
| Mockup | [job-queue-panel](screenshots/real/job-queue-panel.png) | [mockups/queue-a.png](mockups/queue-a.png) | [mockups/queue-b.png](mockups/queue-b.png) |
| Idea | — | Replace the bottom strip + panel with a single bottom dock: one-line summary, expandable drawer with grouped rows, header overlap fixed by construction | Keep the right panel but give it a proper header row, section tabs (Render / Faces / Map), and a sparkline |

### F. Develop inspector
| | Current | Alternative A — "Sectioned edits" | Alternative B — "Compare sheet" |
|---|---------|-----------------------------------|---------------------------------|
| Mockup | [develop-inspector](screenshots/real/develop-inspector.png) | [mockups/develop-a.png](mockups/develop-a.png) | [mockups/develop-b.png](mockups/develop-b.png) |
| Idea | — | Lightroom-style grouped sections with mini-histogram bars per value, header fused with the Developed toggle, monospace values right-aligned | Two-column compare (RAW baseline vs developed render) with the edit list as annotations between them |

---

## 5. Recommended priority (if you pick one alternative per area)

1. C1+C7 (type scale + button ranking) — touches every surface, cheapest via a shared token/style module.
2. C3 (banner scoping) — small code change, large calm gain.
3. C4 (panel/header overlap) — actual layout bug.
4. Area A (grid/header) — the surface every session starts in.
5. Area C (people review) — the surface with the most pending work (58k suggestions).
6. Area B (import), D (settings), E (queue), F (develop) — follow.

## 6. Method notes

- Harness: `scripts/screenshot-tour.sh [real|scratch]` + `src/main/screenshot_tour.rs`
  (env-gated: `REKESZ_SHOT_TOUR=1`). The real suite redirects the catalog via
  `REKESZ_CATALOG_DIR` to a scratch copy, refuses import/folder-creation actions, and
  sha256-verifies the real catalog before/after — it never touched the real library.
- The `import-progress` scratch capture uses a seeded progress state (a real 46 MiB copy
  finishes in <1s, faster than any screenshot); everything else is live app state.
- Skipped on the real run: `people-merge-dialog` (merge preview did not settle within the
  step budget), `selection-context-menu` (the demo album has no saved selections).
