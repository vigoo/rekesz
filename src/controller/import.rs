//! Pure-Rust import & flatbed scanner crop/zoom geometry helpers.

use std::sync::Arc;

use crate::sources;

/// Fixed geometry of the scanner preview box (a portrait platen fits it well).
pub const SCAN_PREVIEW_SIZE: (f64, f64) = (300.0, 408.0);
/// Selection-handle hit size, in preview-box pixels.
pub const SCAN_HANDLE_PX: f64 = 9.0;

#[derive(Clone, Debug)]
pub enum ImportListing {
    Loading,
    Loaded,
    Error(Arc<str>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanRegionFractions {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl ScanRegionFractions {
    pub const FULL: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 1.0,
        y1: 1.0,
    };

    pub fn normalized(mut self) -> Self {
        if self.x0 > self.x1 {
            std::mem::swap(&mut self.x0, &mut self.x1);
        }
        if self.y0 > self.y1 {
            std::mem::swap(&mut self.y0, &mut self.y1);
        }
        self
    }
}

#[derive(Clone, Debug)]
pub enum ScanCapsState {
    Idle,
    Loading,
    Loaded(Arc<sources::scanner::escl::ScannerCapabilities>),
    Error(Arc<str>),
}

/// Which edges of the region a drag resize moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanResizeEdges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// The interaction a drag performs: draw a new rectangle (press outside the
/// region), move it (press inside), or resize it (press a handle).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScanDragKind {
    Draw,
    Move,
    Resize(ScanResizeEdges),
}

/// In-progress drag of the selection rectangle, in preview fractions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanDrag {
    pub kind: ScanDragKind,
    pub anchor: (f64, f64),
    pub current: (f64, f64),
    /// The working region: the region at press, updated live while moving
    /// or resizing. Committed to the panel on release.
    pub region: ScanRegionFractions,
}

/// The preview image's displayed rectangle inside its fixed box
/// (object-fit contain, centered): x, y, width, height in box coordinates.
pub fn fitted_preview_rect(box_size: (f64, f64), image_size: (f64, f64)) -> (f64, f64, f64, f64) {
    let (box_w, box_h) = box_size;
    let (image_w, image_h) = image_size;
    if box_w <= 0.0 || box_h <= 0.0 || image_w <= 0.0 || image_h <= 0.0 {
        return (0.0, 0.0, box_w, box_h);
    }
    let scale = (box_w / image_w).min(box_h / image_h);
    let width = image_w * scale;
    let height = image_h * scale;
    ((box_w - width) / 2.0, (box_h - height) / 2.0, width, height)
}

/// Which edges of `region` the fraction `f` sits on, within `tolerance`
/// (fraction units per axis). Corners combine two flags.
pub fn region_handle_hit(
    f: (f64, f64),
    region: ScanRegionFractions,
    tolerance: (f64, f64),
) -> Option<ScanResizeEdges> {
    let near = |value: f64, edge: f64, tol: f64| (value - edge).abs() <= tol;
    let left = near(f.0, region.x0, tolerance.0);
    let right = near(f.0, region.x1, tolerance.0);
    let top = near(f.1, region.y0, tolerance.1);
    let bottom = near(f.1, region.y1, tolerance.1);
    let x_in = f.0 >= region.x0 - tolerance.0 && f.0 <= region.x1 + tolerance.0;
    let y_in = f.1 >= region.y0 - tolerance.1 && f.1 <= region.y1 + tolerance.1;
    if !((left || right) && y_in) && !((top || bottom) && x_in) {
        return None;
    }
    if !left && !right && !top && !bottom {
        return None;
    }
    Some(ScanResizeEdges {
        left,
        right,
        top,
        bottom,
    })
}

/// Zoom the view by `factor` about the fraction `anchor`, clamped to
/// 1×..8×: the anchor fraction stays under the cursor.
pub fn zoom_view(
    zoom: f64,
    origin: (f64, f64),
    anchor: (f64, f64),
    factor: f64,
) -> (f64, (f64, f64)) {
    let old_zoom = zoom.clamp(1.0, 8.0);
    let new_zoom = (old_zoom * factor).clamp(1.0, 8.0);
    let actual_factor = new_zoom / old_zoom;
    let span = 1.0 / new_zoom;
    let origin_x = (anchor.0 - (anchor.0 - origin.0) / actual_factor).clamp(0.0, 1.0 - span);
    let origin_y = (anchor.1 - (anchor.1 - origin.1) / actual_factor).clamp(0.0, 1.0 - span);
    (new_zoom, (origin_x, origin_y))
}

pub fn sanitize_import_folder_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .collect()
}
