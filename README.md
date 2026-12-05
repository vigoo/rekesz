# Rekesz

A fast, offline-first, cross-platform desktop photo browser and library manager written in Rust with native OS UI (`winio`: Win32 + Direct2D on Windows, Qt 6 on Linux, AppKit on macOS).

```sh
cargo run --release -- --image-cache-size 8 /path/to/pictures
```

When no path is given, `rekesz` opens the configured library root (or the current directory).

---

## Features

### Album Tree & Library Organization
- **Native directory tree** with lazy folder loading and incremental updates — directory symlinks are intentionally not traversed.
- **Tree toolbar** directly above the album tree:
  - **Compact folder filter** (`Filter…`): case-insensitive multi-word path search backed by a lazy background folder index so deeply nested unloaded folders appear immediately.
  - **Scroll to selected**: re-expands collapsed ancestors (clearing a hiding filter if needed) and scrolls back to the currently open album.
  - **Collapse all**: collapses all folders under the library root in place.
  - **Import**: jumps directly into full-window Import mode.
- **Album management**: drag-and-drop album moves across the tree (preserving tree expansion and updating catalog metadata/recipes), **Rename Album**, **Move To…**, and **Hide / Unhide** subtrees.
- **Keyboard navigation**: drag the splitter divider to resize; in the tree use `Up`/`Down` to navigate, `Left`/`Right` to collapse/expand, and `Enter` to activate.

### Thumbnail Grid & Image Viewer
- **Virtualized thumbnail grid** with capture-time ordering (offering an inline `"Order by capture time"` banner when EXIF/XMP capture timestamps differ from on-disk order) and recursive subfolder browsing from empty/parent folders.
- **Multi-selection**: click to select, `Ctrl`-click (`Cmd`-click on macOS) to toggle, `Shift`-click for range selection; double-click or press `Enter` to open in the viewer; `Esc` or `← Back` returns to the grid.
- **Single-image viewer**: opens fitted to the viewport (using a display-scaled RAW preview cache); double-click or toggle `Zoom 1:1` to inspect at 1:1 pixels and drag to pan.
- **Supported formats**: AVIF, BMP, DDS, EXR, Farbfeld, GIF, HDR, ICO, JPEG, PNG, PNM, QOI, TGA, TIFF, WebP, plus Nikon **NEF**, Canon **CR3**, and iPhone **HEIC/HEIF**. Matching `name.CR3` + `name.JPG` pairs collapse into a single item (CR3 by default; override with `--cr3-jpeg-preference jpeg`).

### RAW Development & Lightroom Catalog Import
- **Scene-linear RAW pipeline**: camera-independent RAW normalization, white balance, lens correction, histogram auto-exposure (for baseline renders), filmic tone mapping, and an exact LUT-backed sRGB encoder.
- **Non-destructive develop recipes**: import existing Lightroom Classic catalogs (`File → Import Lightroom Catalog…`), toggle **Developed** vs baseline rendering, and inspect active develop parameters in the **Develop Inspector** (`I`).

### Persistent Selections
- Curate named subsets per album (`+` for named, `Quick +` for instant `"Selection N"`), stored in `<library>/.rekesz/catalog.sqlite3`.
- View a selection from its chip above the grid (overflow lives behind `Manage ▾`), toggle membership in Edit mode (click corner badge or press `Space`), and view same-named selections as a union in recursive directory mode.

### Offline Map View
- Switch between **Grid**, **Map**, and **People** in the header bar.
- Reads GPS coordinates (read-only) from XMP sidecars and embedded EXIF metadata across standard, HEIF, and RAW images.
- Ships with a bundled offline world map and interactive cluster thumbnail popovers. Optional higher-zoom vector tiles from OpenFreeMap require explicit opt-in consent, send only tile coordinates (never photo paths or metadata), and are cached locally with a configurable budget. Map attribution and licenses are in [assets/map/LICENSE.md](assets/map/LICENSE.md).

### Offline People & Face Recognition
- Fully local, offline face detection (YuNet) and recognition (SFace) with person overview, triage queue, rename/merge/delete, and interactive face overlays / manual face boxes (`F`) in the image viewer.
- Face crops remain memory-only by default (opt-in local disk caching in Settings).
- Privacy guarantees, model integrity, persistence, and release validation are documented in [docs/people-operations.md](docs/people-operations.md) and [docs/people-release-validation.md](docs/people-release-validation.md).

### Import, Scanner & Export
- **Full-window Import mode**: import from folders, removable media, MTP/PTP cameras, or **eSCL network photo/document scanners** (with an interactive platen crop box, DPI/color selection, and batch scanning), with duplicate detection and date-based destination layout presets.
- **Export**: export selected photos or whole albums with configurable format, quality, and sizing.

---

## Scheduling, Caching & Diagnostics

- **Unified resource scheduling**: rendering, directory discovery, metadata enrichment, map tiles, and face analysis share a priority-aware `ResourceBroker` and keyed `RenderScheduler`.
  - `--job-parallelism N` (`--render-parallelism N` compatibility alias): application-wide admission limit with foreground priority reservation.
  - `--image-cache-size N`: bounded LRU decoded-image cache size (default `8`).
  - `--cache-root /path/to/cache`: override the persistent render cache directory (`~/.cache/rekesz` on Linux, `%LOCALAPPDATA%\rekesz\cache` on Windows).
- **Persistent render cache**: thumbnails (PNG) and fit-window previews (QOI) plus JSON transformation metadata are written atomically by a background writer and managed by an in-memory LRU index persisted atomically to `_lru_index.v1` under a 10 GiB budget.
- **Activity drawer**: click **Activity** in the footer to monitor live resource pools and active tasks, pause background maintenance, or cancel running jobs.
- **Diagnostics & crash logging**:
  - Set `REKESZ_DIAGNOSTICS=1` to print scheduling latency and cache stats on shutdown.
  - Pass `--log-file <path>` (or inspect `<cache-root>/crash.log` on unexpected panics/crashes, especially useful for Windows GUI launches).

---

## Building from Source

### Prerequisites

- **Rust** (stable toolchain with `rustfmt` and `clippy`).
- **Linux (Ubuntu 24.04 / Qt 6)**:
  ```sh
  sudo apt-get install -y \
    qt6-base-dev qt6-base-dev-tools libgl1-mesa-dev \
    libmtp-dev libgphoto2-dev \
    libde265-dev libx265-dev libnuma-dev libaom-dev libdav1d-dev \
    pkg-config
  ```
- **macOS (Homebrew)**:
  ```sh
  brew install libmtp libgphoto2 pkg-config libde265 x265 aom dav1d
  ```
- **Windows (MSVC + vcpkg)**:
  ```pwsh
  vcpkg install "libheif[aom]:x64-windows-static-md"
  # Ensure VCPKG_ROOT points to your vcpkg installation before building.
  ```

### Quality Gates & Tests

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --no-default-features --bin rekesz   # Headless winio UI stub tests
cargo test --locked --lib                                # Core library & integration tests
cargo build --release --locked --bin rekesz
```
