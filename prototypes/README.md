# Rekesz UI Framework Prototypes

Four standalone, throw-away Rust crates implementing the same mini-Rekesz layout
(menu bar, header toolbar, album tree, 60-photo virtualized thumbnail grid with
multi-select & right-click context menus, map tab, modal Export dialog, and
bottom status bar with simulated background export) so you can compare visual
polish, native feel, and code structure side by side.

## Running each prototype

```bash
# 1. Pure GPUI 0.2.2 (current Rekesz stack)
cargo run --manifest-path prototypes/01-pure-gpui/Cargo.toml

# 2. GPUI Kit / gpui-component 0.11
cargo run --manifest-path prototypes/02-gpui-kit/Cargo.toml

# 3. Slint 1.19 (uses native Qt QStyle on Linux/KDE, Fluent on Windows, Cupertino on macOS)
cargo run --manifest-path prototypes/03-slint/Cargo.toml

# 4. Qt 6 + QML via cxx-qt 0.10 (requires Qt 6 dev libraries + C++ compiler)
cargo run --manifest-path prototypes/04-qt6/Cargo.toml
```

## What to compare interactively

1. **Open the Export dialog** (right-click a tile, right-click empty grid
   background, or click **Export…** in the header / File menu):
   - Double-click and triple-click inside the text fields
   - Drag-select text, press `Ctrl+A` / `Ctrl+C` / `Ctrl+V`, type accented keys
   - Press `Tab` / `Shift+Tab` across controls
   - Open the Format dropdown and drag the JPEG Quality slider
2. **Grid interaction**:
   - Click, `Shift+Click`, `Ctrl+Click` to multi-select, then right-click a
     selected tile (preserves multi-selection) vs an unselected tile vs empty
     grid background
   - Scroll through the 60 thumbnails and resize the window
3. **Desktop integration**:
   - Menu bar, window decorations, system theme / dark-light feel on KDE Plasma,
     macOS, and Windows

## Cleanup

None of these crates are part of the root `Cargo.toml`. Delete all four anytime
with:

```bash
rm -rf prototypes/
```
