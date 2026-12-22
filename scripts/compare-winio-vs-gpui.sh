#!/usr/bin/env bash
# Headless side-by-side visual comparison generator for winio vs GPUI (master).
#
# 1. Seeds a deterministic scratch library under /tmp/rekesz-winio-shots (or
#    reuses it if already seeded unless --reseed is passed).
# 2. Runs the winio Qt 6 binary under QT_QPA_PLATFORM=offscreen with
#    REKESZ_SHOT_SELF_CAPTURE so every main-window view, panel, and modal
#    dialog is grabbed directly via QWidget::grab() with zero focus stealing.
# 3. Generates design/screenshots/winio-vs-gpui.html pairing GPUI baseline
#    captures (design/screenshots/scratch/ and valid people-* baselines) side
#    by side with the freshly captured winio PNGs.
#
# Usage: scripts/compare-winio-vs-gpui.sh [--reseed] [--release]

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRATCH="/tmp/rekesz-winio-shots"
OUT_DIR="$REPO_ROOT/design/screenshots/winio-scratch"
HTML_OUT="$REPO_ROOT/design/screenshots/winio-vs-gpui.html"
RESEED=0
PROFILE="debug"

for arg in "$@"; do
    case "$arg" in
        --reseed) RESEED=1 ;;
        --release) PROFILE="release" ;;
        *) echo "Unknown argument: $arg" >&2; exit 2 ;;
    esac
done

if [[ $PROFILE == "release" ]]; then
    ( cd "$REPO_ROOT" && cargo build --release --bin rekesz --features screenshot-tour )
    BIN="$REPO_ROOT/target/release/rekesz"
else
    ( cd "$REPO_ROOT" && cargo build --bin rekesz --features screenshot-tour )
    BIN="$REPO_ROOT/target/debug/rekesz"
fi

if [[ $RESEED -eq 1 || ! -f "$SCRATCH/library/Photo-01.jpg" ]]; then
    rm -rf "$SCRATCH"
    python3 "$REPO_ROOT/scripts/seed-shot-library.py" \
        "$SCRATCH/library" \
        "$SCRATCH/import-source" \
        "$SCRATCH/library/Imported"
fi

mkdir -p "$SCRATCH/config/rekesz" "$SCRATCH/cache" "$OUT_DIR"
# Preserve KDE color scheme / Breeze palette if available in user config.
if [[ -f "${HOME}/.config/kdeglobals" && ! -e "$SCRATCH/config/kdeglobals" ]]; then
    ln -sf "${HOME}/.config/kdeglobals" "$SCRATCH/config/kdeglobals"
fi

cat > "$SCRATCH/config/rekesz/settings.json" <<EOF
{
  "root": "$SCRATCH/library",
  "image_cache_size": 128,
  "pair_preference": "jpeg",
  "cache_root": "$SCRATCH/cache",
  "job_parallelism": 4,
  "raw_parallelism": 1,
  "automatic_face_analysis": false,
  "online_map_permission": "disabled",
  "import_recent_sources": ["$SCRATCH/import-source"]
}
EOF

echo "[compare] Capturing 26 winio views & dialogs into $OUT_DIR ..."
if command -v kwin_wayland >/dev/null && command -v dbus-run-session >/dev/null; then
    dbus-run-session -- kwin_wayland --virtual --width 1280 --height 840 --no-lockscreen \
        --socket "rekesz-winio-cap-$$" \
        --exit-with-session "env QT_QPA_PLATFORM=wayland QT_QPA_PLATFORMTHEME=kde XDG_CONFIG_HOME=$SCRATCH/config XDG_CACHE_HOME=$SCRATCH/cache REKESZ_SHOT_SELF_CAPTURE=$OUT_DIR REKESZ_SHOT_EMPTY_DIR='$SCRATCH/library/Empty Album' $BIN $SCRATCH/library"
else
    QT_QPA_PLATFORM=offscreen \
        XDG_CONFIG_HOME="$SCRATCH/config" \
        XDG_CACHE_HOME="$SCRATCH/cache" \
        REKESZ_SHOT_SELF_CAPTURE="$OUT_DIR" \
        REKESZ_SHOT_EMPTY_DIR="$SCRATCH/library/Empty Album" \
        "$BIN" "$SCRATCH/library"
fi

python3 - "$REPO_ROOT/design/screenshots" "$HTML_OUT" <<'PYEOF'
import html, pathlib, sys

shots_dir = pathlib.Path(sys.argv[1])
html_out = pathlib.Path(sys.argv[2])

# (title, gpui_rel_path_or_None, winio_rel_path)
PAIRS = [
    ("Grid — Initial Library", "gpui-fresh/grid-initial.png", "winio-scratch/grid-initial.png"),
    ("Grid — Selection", "gpui-fresh/grid-selection.png", "winio-scratch/grid-selection.png"),
    ("Grid — Empty Folder (Subfolders Banner)", "gpui-fresh/grid-empty-folders.png", "winio-scratch/grid-empty-folders.png"),
    ("Viewer — Fit", "gpui-fresh/viewer-fit.png", "winio-scratch/viewer-fit.png"),
    ("Viewer — 1:1 Actual Size", "gpui-fresh/viewer-1to1.png", "winio-scratch/viewer-1to1.png"),
    ("Viewer — Develop Inspector (C4)", "gpui-fresh/develop-inspector.png", "winio-scratch/develop-inspector.png"),
    ("Activity / Job Queue Drawer", "gpui-fresh/job-queue-panel.png", "winio-scratch/job-queue-panel.png"),
    ("Import — Open Sources", "gpui-fresh/import-sources.png", "winio-scratch/import-open.png"),
    ("Import — Photo Listing", "gpui-fresh/import-listing.png", "winio-scratch/import-listing.png"),
    ("Import — Scanner Platen", "gpui-fresh/scanner-panel.png", "winio-scratch/scanner-panel.png"),
    ("Import — Destination Picker Dialog", "gpui-fresh/import-destination-picker.png", "winio-scratch/import-destination-picker.png"),
    ("Import — Report Dialog", "gpui-fresh/import-report.png", "winio-scratch/import-report.png"),
    ("Map View", "gpui-fresh/map-view.png", "winio-scratch/map-view.png"),
    ("Map — Online Consent Dialog", "gpui-fresh/map-permission-overlay.png", "winio-scratch/map-permission-overlay.png"),
    ("People — Overview", "gpui-fresh/people-triage-queue.png", "winio-scratch/people-overview.png"),
    ("People — Rename Dialog", "real/people-rename-dialog.png", "winio-scratch/people-rename-dialog.png"),
    ("People — Merge Dialog", None, "winio-scratch/people-merge-dialog.png"),
    ("Dialog — Export", "gpui-fresh/dialog-export.png", "winio-scratch/dialog-export.png"),
    ("Dialog — Settings (Library)", "gpui-fresh/dialog-settings.png", "winio-scratch/dialog-settings.png"),
    ("Dialog — Settings (Performance)", None, "winio-scratch/dialog-settings-performance.png"),
    ("Dialog — Settings (Faces)", None, "winio-scratch/dialog-settings-faces.png"),
    ("Dialog — Cache Statistics", "gpui-fresh/dialog-cache-statistics.png", "winio-scratch/dialog-cache-statistics.png"),
    ("Dialog — Lightroom Import", "gpui-fresh/dialog-lightroom-import.png", "winio-scratch/dialog-lightroom-import.png"),
    ("Dialog — Create Selection", "gpui-fresh/dialog-selection-create.png", "winio-scratch/dialog-selection-create.png"),
    ("Dialog — Album Move Confirm", "gpui-fresh/dialog-album-move-confirm.png", "winio-scratch/dialog-album-move-confirm.png"),
    ("Dialog — Album Move Picker", "gpui-fresh/dialog-album-move-picker.png", "winio-scratch/dialog-album-move-picker.png"),
    ("Dialog — Album Rename", "gpui-fresh/dialog-album-rename.png", "winio-scratch/dialog-album-rename.png"),
]

cards = []
for title, gpui_rel, winio_rel in PAIRS:
    winio_exists = (shots_dir / winio_rel).is_file()
    gpui_exists = gpui_rel is not None and (shots_dir / gpui_rel).is_file()
    left = (
        f'<figure><figcaption>GPUI (master)</figcaption>'
        f'<a href="{html.escape(gpui_rel)}" target="_blank">'
        f'<img src="{html.escape(gpui_rel)}" loading="lazy"></a></figure>'
        if gpui_exists
        else '<figure class="missing"><figcaption>GPUI (master)</figcaption><div class="placeholder">No clean baseline in design/screenshots</div></figure>'
    )
    right = (
        f'<figure><figcaption>winio (Qt 6)</figcaption>'
        f'<a href="{html.escape(winio_rel)}" target="_blank">'
        f'<img src="{html.escape(winio_rel)}" loading="lazy"></a></figure>'
        if winio_exists
        else '<figure class="missing"><figcaption>winio (Qt 6)</figcaption><div class="placeholder">Not captured</div></figure>'
    )
    cards.append(
        f'<section class="pair"><h2>{html.escape(title)}</h2>'
        f'<div class="grid">{left}{right}</div></section>'
    )

doc = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Rekesz Visual Comparison: GPUI (master) vs winio (Qt 6)</title>
<style>
  body {{ font-family: system-ui, sans-serif; background: #14171d; color: #e6eaf2; margin: 0; padding: 24px; }}
  h1 {{ margin: 0 0 8px; font-size: 22px; }}
  p.sub {{ margin: 0 0 24px; color: #9aa3b2; }}
  section.pair {{ margin-bottom: 32px; padding: 16px; background: #1b2029; border: 1px solid #2b3240; border-radius: 10px; }}
  section.pair h2 {{ margin: 0 0 12px; font-size: 16px; font-weight: 600; }}
  .grid {{ display: grid; grid-template-columns: 1fr 1fr; gap: 16px; align-items: start; }}
  figure {{ margin: 0; background: #0f1217; border: 1px solid #252b36; border-radius: 8px; padding: 10px; }}
  figcaption {{ font-size: 12px; color: #9aa3b2; margin-bottom: 8px; text-transform: uppercase; letter-spacing: 0.05em; }}
  img {{ max-width: 100%; height: auto; display: block; border-radius: 4px; background: #000; }}
  .placeholder {{ height: 220px; display: flex; align-items: center; justify-content: center; color: #677080; font-size: 13px; border: 1px dashed #2e3645; border-radius: 4px; }}
</style>
</head>
<body>
<h1>Rekesz Visual Comparison: GPUI (master) vs winio (Qt 6)</h1>
<p class="sub">Click any image to open full-size. Regenerate with <code>scripts/compare-winio-vs-gpui.sh</code>.</p>
{''.join(cards)}
</body>
</html>
"""
html_out.write_text(doc)
print(f"[compare] Wrote {html_out}")
PYEOF
