use std::sync::atomic::AtomicBool;

use image::{RgbaImage, imageops};

use super::DevelopAction;
use crate::{
    catalog::Crop,
    rendering::develop::{actions, bilinear_sample, check, decode_error},
};

pub(crate) struct CropAction {
    parameters: Crop,
    orientation_applied: Option<u8>,
}

impl CropAction {
    pub(crate) fn new(parameters: Crop, orientation_applied: Option<u8>) -> Self {
        Self {
            parameters,
            orientation_applied,
        }
    }
}

/// Resolved crop rectangle in display-oriented pixel space (`[0..disp_w, 0..disp_h]`).
///
/// Lightroom / Adobe XMP stores `(CropLeft, CropTop)` and `(CropRight, CropBottom)`
/// as two opposite corners of the rotated crop box in **pre-EXIF-orientation**
/// (stored pixel buffer) normalized coordinates, with `CropAngle` giving the
/// clockwise angle of the crop box's top edge in degrees.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DisplayCropBox {
    /// Center of the crop box in display pixel coordinates.
    center: (f32, f32),
    /// Output width in pixels along `axis_u`.
    width: f32,
    /// Output height in pixels along `axis_v`.
    height: f32,
    /// Unit vector in display pixels along the output +X (top-left -> top-right) edge.
    axis_u: (f32, f32),
    /// Unit vector in display pixels along the output +Y (top-left -> bottom-left) edge.
    axis_v: (f32, f32),
}

impl DisplayCropBox {
    pub(crate) fn center(self) -> (f32, f32) {
        self.center
    }

    pub(crate) fn width(self) -> f32 {
        self.width
    }

    pub(crate) fn height(self) -> f32 {
        self.height
    }

    pub(crate) fn axis_u(self) -> (f32, f32) {
        self.axis_u
    }

    pub(crate) fn axis_v(self) -> (f32, f32) {
        self.axis_v
    }
}

pub(crate) fn resolve_display_crop_box(
    crop: Crop,
    disp_w: u32,
    disp_h: u32,
    orientation_applied: Option<u8>,
) -> Option<DisplayCropBox> {
    if disp_w == 0 || disp_h == 0 {
        return None;
    }
    let orient = orientation_applied.unwrap_or(1);
    let transposed = matches!(orient, 5..=8);
    let (stored_w, stored_h) = if transposed {
        (disp_h as f32, disp_w as f32)
    } else {
        (disp_w as f32, disp_h as f32)
    };

    let left = crop.left.clamp(0.0, 1.0);
    let top = crop.top.clamp(0.0, 1.0);
    let right = crop.right.clamp(0.0, 1.0);
    let bottom = crop.bottom.clamp(0.0, 1.0);
    if right <= left || bottom <= top {
        return None;
    }

    // Center and opposite-corner diagonal in stored (pre-orientation) pixels.
    let cx_s = 0.5 * (left + right) * stored_w;
    let cy_s = 0.5 * (top + bottom) * stored_h;
    let dx_s = (right - left) * stored_w;
    let dy_s = (bottom - top) * stored_h;

    if !crop.angle_degrees.is_finite() {
        return None;
    }
    let (sin, cos) = crop.angle_degrees.to_radians().sin_cos();
    let w_s = dx_s * cos + dy_s * sin;
    let h_s = -dx_s * sin + dy_s * cos;
    if !(w_s > 0.5 && h_s > 0.5) {
        return None;
    }

    // Map center from stored-buffer coordinates to display-oriented pixel coordinates.
    let center = match orient {
        2 => (stored_w - cx_s, cy_s),
        3 => (stored_w - cx_s, stored_h - cy_s),
        4 => (cx_s, stored_h - cy_s),
        5 => (cy_s, cx_s),
        6 => (stored_h - cy_s, cx_s),
        7 => (stored_h - cy_s, stored_w - cx_s),
        8 => (cy_s, stored_w - cx_s),
        _ => (cx_s, cy_s),
    };

    let (width, height) = if transposed { (h_s, w_s) } else { (w_s, h_s) };

    // Pure rotations (1, 3, 6, 8) preserve the signed angle; reflections
    // (2, 4, 5, 7) mirror the angle.
    let flipped = matches!(orient, 2 | 4 | 5 | 7);
    let (axis_u, axis_v) = if flipped {
        ((cos, -sin), (sin, cos))
    } else {
        ((cos, sin), (-sin, cos))
    };

    Some(DisplayCropBox {
        center,
        width,
        height,
        axis_u,
        axis_v,
    })
}

impl DevelopAction for CropAction {
    fn action_mask(&self) -> u64 {
        actions::CROP
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        let disp_w = image.width();
        let disp_h = image.height();
        let Some(crop_box) =
            resolve_display_crop_box(self.parameters, disp_w, disp_h, self.orientation_applied)
        else {
            return Err(decode_error("invalid crop bounds"));
        };

        // Fast exact slice when there is no straighten rotation.
        if self.parameters.angle_degrees.abs() <= 0.001 {
            let left = (crop_box.center.0 - crop_box.width * 0.5)
                .floor()
                .clamp(0.0, (disp_w - 1) as f32) as u32;
            let top = (crop_box.center.1 - crop_box.height * 0.5)
                .floor()
                .clamp(0.0, (disp_h - 1) as f32) as u32;
            let right = (crop_box.center.0 + crop_box.width * 0.5)
                .ceil()
                .clamp(1.0, disp_w as f32) as u32;
            let bottom = (crop_box.center.1 + crop_box.height * 0.5)
                .ceil()
                .clamp(1.0, disp_h as f32) as u32;
            if right <= left || bottom <= top {
                return Err(decode_error("invalid crop bounds"));
            }
            *image = imageops::crop_imm(image, left, top, right - left, bottom - top).to_image();
            return Ok(());
        }

        let out_w = (crop_box.width.round() as u32).max(1);
        let out_h = (crop_box.height.round() as u32).max(1);
        let mut output = RgbaImage::new(out_w, out_h);
        let half_w = out_w as f32 * 0.5;
        let half_h = out_h as f32 * 0.5;
        let max_x = (disp_w - 1) as f32;
        let max_y = (disp_h - 1) as f32;

        for py in 0..out_h {
            if py % 16 == 0 {
                check(cancelled)?;
            }
            let dy = py as f32 + 0.5 - half_h;
            let base_x = crop_box.center.0 + dy * crop_box.axis_v.0 - 0.5;
            let base_y = crop_box.center.1 + dy * crop_box.axis_v.1 - 0.5;
            for px in 0..out_w {
                let dx = px as f32 + 0.5 - half_w;
                let sx = (base_x + dx * crop_box.axis_u.0).clamp(0.0, max_x);
                let sy = (base_y + dx * crop_box.axis_u.1).clamp(0.0, max_y);
                output.put_pixel(px, py, bilinear_sample(image, sx, sy));
            }
        }
        *image = output;
        Ok(())
    }
}
