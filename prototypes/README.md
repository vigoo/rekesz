# UI Framework Prototypes (Throw-Away Comparison)

Six standalone, self-contained Rust crates implementing the same mini-Rekesz
layout so you can run them side-by-side on **Linux (KDE)**, **macOS**, and
**Windows**, and compare both native feel and code ergonomics.

Delete this entire folder anytime with `rm -rf prototypes/` — none of these
crates are part of the root `Cargo.toml`.

## What each prototype includes

- **Menu bar** (native OS menu bar on macOS; native or in-window bar on Linux/Windows)
- **Header bar** (breadcrumb, photo & selection counters, Grid/Map toggle, Developed toggle, Export button)
- **Left album tree sidebar**
- **Photo grid** (60 synthetic photo tiles, multi-selection, right-click menus where supported) + **Map** placeholder view
- **Modal Export dialog** (destination path, filename prefix, format selector, JPEG quality, develop/resize checkboxes)
- **Bottom status bar** with simulated background export progress + activity details view

---

## Prototypes & Run Commands

| # | Folder | Stack | Run command |
|---|--------|-------|-------------|
| 1 | `01-pure-gpui` | Pure `gpui 0.2.2` (Rekesz today) | `cargo run --manifest-path prototypes/01-pure-gpui/Cargo.toml` |
| 2 | `02-gpui-kit` | `gpui-kit 0.11` (`gpui-component` fork on `gpui 0.3`) | `cargo run --manifest-path prototypes/02-gpui-kit/Cargo.toml` |
| 3 | `03-slint` | `slint 1.19` (`native` style; Skia on macOS, FemtoVG on Linux) | `cargo run --manifest-path prototypes/03-slint/Cargo.toml` |
| 4 | `04-qt6` | `cxx-qt 0.10` + Qt 6 Quick / QML | `cargo run --manifest-path prototypes/04-qt6/Cargo.toml` |
| 5 | `05-qtbridge` | Official **Qt Bridge for Rust** (`qtbridge 0.4.1`) + Qt 6 Quick / QML | `cargo run --manifest-path prototypes/05-qtbridge/Cargo.toml` |
| 6 | `06-qtrs` | **`qtrs 0.5.9`** (Pure Rust fluent builder API over Qt 6 Widgets) | `cargo run --manifest-path prototypes/06-qtrs/Cargo.toml` |

---

## Platform Notes & Fixes Applied

### `01-pure-gpui` & `02-gpui-kit`
- **macOS menu items enabled**: Both apps now track a root `FocusHandle` focused on startup (and restored on dialog close) so AppKit validates `NSMenuItem` actions cleanly instead of greying them out.
- **macOS Application menu**: Prepends an explicit Application menu (`Services` + `Quit`) before `File` and `View` on macOS so `File` is no longer swallowed into the app menu.
- **Quit on last window close**: Registers `cx.on_window_closed(...).detach()` to call `cx.quit()` when the last window closes, plus an app-level `Quit` action handler.
- **`02-gpui-kit` dark mode & Linux menu bar**: Syncs `Theme::sync_system_appearance` + `observe_window_appearance` and populates `GlobalState::set_app_menus` for `AppMenuBar`.

### `03-slint`
- **macOS native font & rendering**: Enables `renderer-skia` on macOS (`[target.'cfg(target_os = "macos")'.dependencies]`) so Slint renders SF Pro via CoreText + Metal instead of FemtoVG's fallback font shaping, and explicitly compiles with `.with_style("native")` in `build.rs`.
  - *Note*: The first macOS build downloads prebuilt Skia binaries automatically.

### `04-qt6` (`cxx-qt`)
- **Native modal Export dialog**: Replaced the in-window `QtQuick.Controls.Dialog` (`Overlay.overlay`) with a real OS modal `Window { flags: Qt.Dialog; modality: Qt.WindowModal; transientParent: root; ... }` so macOS, Windows, and KDE render native dialog chrome.
- **Prerequisites**: Qt 6 (`qt6-base`, `qt6-declarative` / Homebrew `qt`), `qmake` on `PATH`, C++ compiler.

### `05-qtbridge` (Official Qt Bridge for Rust)
- Same QML UI + native modal OS Export dialog as `04-qt6`, but **zero `build.rs`**, **zero `cxx-qt` bridge boilerplate**, and plain Rust `String`/`i32`/`bool`/`&mut self` exposed via `#[qobject(Singleton)]`, `qproperty!`, `#[qslot]`, and `#[qsignal]`.
- **Prerequisites**: **Qt 6.10+** with `qmake` on `PATH` and a C++ toolchain. On macOS, ensure Qt 6.10+ (`brew install qt` or Qt Installer) is on `PATH` (upstream notes macOS `arm64` support in `qtbridge 0.4` is experimental).

### `06-qtrs` (Qt 6 Widgets in Pure Rust)
- **Zero QML, zero `.ui`, zero app `build.rs`**: Entire UI is built in Rust with real Qt 6 Widgets (`QMainWindow`, `QMenuBar`, `QToolBar`, `QSplitter`, `QTreeWidget`, `QScrollArea`, `QDialog`, `QFormLayout`, `QLineEdit`, `QComboBox`, `QSlider`, `QCheckBox`, `QStatusBar`, `QProgressBar`, `QTimer`).
- **Prerequisites**: Qt 6 (Core, Gui, Widgets) with `qmake` on `PATH` and a C++ toolchain.
