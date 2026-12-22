//! Pure-Rust automatic develop analysis algorithms:
//! - [`auto_tone`]: Perceptual luminance & saturation histogram balancing.
//! - [`auto_straighten`]: Sobel + Hough line-continuity horizon/vertical leveling.
//! - [`auto_crop_borders`]: Edge-connected flood-fill + RANSAC deskew for scanned white borders.

use std::{collections::VecDeque, sync::atomic::AtomicBool};

use image::{DynamicImage, RgbaImage, imageops::FilterType};

use crate::catalog::{Crop, DevelopRecipe};

use super::{check, srgb_to_linear};

const TONE_BINS: usize = 1024;
const AUTO_TONE_MAX_EDGE: u32 = 1024;
const AUTO_STRAIGHTEN_MAX_EDGE: u32 = 768;
const AUTO_CROP_MAX_EDGE: u32 = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AutoToneResult {
    pub exposure_ev: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    pub vibrance: f32,
    pub saturation: f32,
}

impl AutoToneResult {
    /// Applies the computed tone parameters to `recipe`, setting near-zero
    /// values to `None` so the resulting recipe stays tidy.
    pub fn apply_to_recipe(&self, recipe: &mut DevelopRecipe) {
        let non_zero = |v: f32, eps: f32| (v.abs() >= eps).then_some(v);
        recipe.exposure_ev = non_zero(self.exposure_ev, 0.01);
        recipe.contrast = non_zero(self.contrast, 0.5);
        recipe.highlights = non_zero(self.highlights, 0.5);
        recipe.shadows = non_zero(self.shadows, 0.5);
        recipe.whites = non_zero(self.whites, 0.5);
        recipe.blacks = non_zero(self.blacks, 0.5);
        recipe.vibrance = non_zero(self.vibrance, 0.5);
        recipe.saturation = non_zero(self.saturation, 0.5);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoStraightenResult {
    /// Suggested display-space straighten angle in degrees.
    pub angle_degrees: f32,
    /// Confidence ratio of dominant angle peak over background median.
    pub confidence: f32,
    /// Largest inscribed crop box for `angle_degrees` (in stored-buffer
    /// coordinates compatible with `CropAction`) that avoids black corners.
    pub crop: Crop,
}

fn downscale_for_analysis(
    image: &DynamicImage,
    max_edge: u32,
    cancelled: &AtomicBool,
) -> image::ImageResult<RgbaImage> {
    check(cancelled)?;
    let (w, h) = (image.width(), image.height());
    if w == 0 || h == 0 {
        return Ok(RgbaImage::new(0, 0));
    }
    if w.max(h) <= max_edge {
        return Ok(image.to_rgba8());
    }
    let scale = max_edge as f32 / w.max(h) as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    let resized = image.resize_exact(nw, nh, FilterType::Triangle).to_rgba8();
    check(cancelled)?;
    Ok(resized)
}

fn round_step(value: f32, step: f32) -> f32 {
    (value / step).round() * step
}

/// Computes automatic tone adjustments (Exposure, Contrast, Highlights,
/// Shadows, Whites, Blacks, Vibrance, Saturation) from a perceptual luminance
/// and saturation histogram of `image`.
pub fn auto_tone(
    image: &DynamicImage,
    cancelled: &AtomicBool,
) -> image::ImageResult<AutoToneResult> {
    check(cancelled)?;
    let rgba = downscale_for_analysis(image, AUTO_TONE_MAX_EDGE, cancelled)?;
    if rgba.width() == 0 || rgba.height() == 0 {
        return Ok(AutoToneResult::default());
    }

    let mut luma_hist = [0_u32; TONE_BINS];
    let mut sat_hist = [0_u32; 256];
    let mut luma_samples = 0_u64;
    let mut sat_samples = 0_u64;
    let inv_gamma = 1.0_f32 / 2.2;

    for (row_idx, row) in rgba.rows().enumerate() {
        if row_idx % 32 == 0 {
            check(cancelled)?;
        }
        for pixel in row {
            let r = srgb_to_linear(pixel[0]);
            let g = srgb_to_linear(pixel[1]);
            let b = srgb_to_linear(pixel[2]);
            let y_lin = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
            let y_perc = y_lin.powf(inv_gamma);
            let bin = ((y_perc * (TONE_BINS - 1) as f32).round() as usize).min(TONE_BINS - 1);
            luma_hist[bin] += 1;
            luma_samples += 1;

            let max_c = pixel[0].max(pixel[1]).max(pixel[2]);
            let min_c = pixel[0].min(pixel[1]).min(pixel[2]);
            if max_c >= 20 {
                let sat = f32::from(max_c - min_c) / f32::from(max_c);
                let sbin = ((sat * 255.0).round() as usize).min(255);
                sat_hist[sbin] += 1;
                sat_samples += 1;
            }
        }
    }

    if luma_samples == 0 {
        return Ok(AutoToneResult::default());
    }

    let percentile = |hist: &[u32], total: u64, pct: f32| -> f32 {
        let target = ((total as f64) * f64::from(pct.clamp(0.0, 1.0)))
            .ceil()
            .max(1.0) as u64;
        let mut acc = 0_u64;
        for (idx, &count) in hist.iter().enumerate() {
            acc += u64::from(count);
            if acc >= target {
                return idx as f32 / (hist.len() - 1) as f32;
            }
        }
        1.0
    };

    let p005 = percentile(&luma_hist, luma_samples, 0.005);
    let p02 = percentile(&luma_hist, luma_samples, 0.02);
    let p10 = percentile(&luma_hist, luma_samples, 0.10);
    let p25 = percentile(&luma_hist, luma_samples, 0.25);
    let p50 = percentile(&luma_hist, luma_samples, 0.50);
    let p75 = percentile(&luma_hist, luma_samples, 0.75);
    let p85 = percentile(&luma_hist, luma_samples, 0.85);
    let p98 = percentile(&luma_hist, luma_samples, 0.98);
    let p995 = percentile(&luma_hist, luma_samples, 0.995);

    // 1. Exposure: gently nudge median perceptual luminance toward ~0.45.
    let target_mid = 0.45_f32;
    let raw_ev = (target_mid / p50.max(0.04)).powf(2.2).log2();
    let exposure_ev = round_step((raw_ev * 0.72).clamp(-1.5, 1.5), 0.05);
    let ev_gain = 2.0_f32.powf(exposure_ev);

    let shift = |p: f32| -> f32 { (p.powf(2.2) * ev_gain).clamp(0.0, 1.5).powf(inv_gamma) };

    let s005 = shift(p005);
    let s02 = shift(p02);
    let s10 = shift(p10);
    let s25 = shift(p25);
    let s75 = shift(p75);
    let s85 = shift(p85);
    let s98 = shift(p98);
    let s995 = shift(p995);

    // 2. Whites & Blacks: anchor endpoints toward [0.03, 0.97] without clipping.
    let whites = round_step(((0.97 - s995) * 165.0).clamp(-50.0, 60.0), 1.0);
    let blacks = round_step(((0.03 - s005) * 190.0).clamp(-50.0, 40.0), 1.0);

    // 3. Highlights & Shadows: recover bright/dark detail when tails crowd the ends.
    let highlights = if s98 > 0.86 && (s98 - s85) < 0.24 {
        round_step((-(s98 - 0.82) * 280.0).clamp(-65.0, 0.0), 1.0)
    } else {
        0.0
    };
    let shadows = if s10 < 0.24 && (s25 - s02) < 0.28 {
        round_step(((0.25 - s10) * 240.0).clamp(0.0, 60.0), 1.0)
    } else {
        0.0
    };

    // 4. Contrast: expand flat midtone spread or soften harsh contrast.
    let iqr = (s75 - s25).clamp(0.04, 0.88);
    let contrast = round_step(((0.38 - iqr) * 85.0).clamp(-15.0, 25.0), 1.0);

    // 5. Vibrance & Saturation: modest boost on muted color scenes, but never
    // amplify color tint/noise on monochrome/B&W or all-black images.
    let (vibrance, saturation) = if sat_samples == 0 {
        (0.0, 0.0)
    } else {
        let p90_sat = percentile(&sat_hist, sat_samples, 0.90);
        if p90_sat < 0.03 {
            (0.0, 0.0)
        } else {
            let med_sat = percentile(&sat_hist, sat_samples, 0.50);
            (
                round_step(((0.42 - med_sat) * 70.0).clamp(0.0, 25.0), 1.0),
                round_step(((0.34 - med_sat) * 18.0).clamp(0.0, 8.0), 1.0),
            )
        }
    };

    Ok(AutoToneResult {
        exposure_ev,
        contrast,
        highlights,
        shadows,
        whites,
        blacks,
        vibrance,
        saturation,
    })
}

/// Converts a desired rotated crop box `(center_disp, box_w_disp, box_h_disp, angle_disp)`
/// in display-oriented pixel space `[0..disp_w, 0..disp_h]` into the
/// Lightroom/XMP pre-EXIF-orientation normalized [`Crop`] representation used
/// by `CropAction::apply` (`resolve_display_crop_box`).
///
/// Returns `None` if inputs are non-finite/degenerate or the rotated opposite-corner
/// diagonal cannot be represented as a valid `left < right && top < bottom` box.
pub fn display_box_to_stored_crop(
    disp_w: f32,
    disp_h: f32,
    center_disp: (f32, f32),
    box_w_disp: f32,
    box_h_disp: f32,
    angle_disp: f32,
    orientation_applied: Option<u8>,
) -> Option<Crop> {
    if !disp_w.is_finite()
        || !disp_h.is_finite()
        || !center_disp.0.is_finite()
        || !center_disp.1.is_finite()
        || !box_w_disp.is_finite()
        || !box_h_disp.is_finite()
        || !angle_disp.is_finite()
        || disp_w <= 1.0
        || disp_h <= 1.0
        || box_w_disp <= 0.5
        || box_h_disp <= 0.5
    {
        return None;
    }

    let orient = orientation_applied.unwrap_or(1);
    let transposed = matches!(orient, 5..=8);
    let flipped = matches!(orient, 2 | 4 | 5 | 7);

    let (stored_w, stored_h) = if transposed {
        (disp_h, disp_w)
    } else {
        (disp_w, disp_h)
    };
    let (mut w_s, mut h_s) = if transposed {
        (box_h_disp, box_w_disp)
    } else {
        (box_w_disp, box_h_disp)
    };

    let (cx_d, cy_d) = center_disp;
    let (cx_s, cy_s) = match orient {
        2 => (stored_w - cx_d, cy_d),
        3 => (stored_w - cx_d, stored_h - cy_d),
        4 => (cx_d, stored_h - cy_d),
        5 => (cy_d, cx_d),
        6 => (cy_d, stored_h - cx_d),
        7 => (stored_w - cy_d, stored_h - cx_d),
        8 => (stored_w - cy_d, cx_d),
        _ => (cx_d, cy_d),
    };

    let stored_angle = if flipped { -angle_disp } else { angle_disp }.clamp(-45.0, 45.0);
    let (sin, cos) = stored_angle.to_radians().sin_cos();

    // Exact inverse of `w_s = dx*cos + dy*sin`, `h_s = -dx*sin + dy*cos`.
    let dx_s = w_s * cos - h_s * sin;
    let dy_s = w_s * sin + h_s * cos;
    if !(dx_s > 0.5 && dy_s > 0.5) {
        return None;
    }

    // Bound all 4 rotated corners inside [0, stored_w] x [0, stored_h] by
    // scaling (w_s, h_s) uniformly around (cx_s, cy_s) against the full
    // rotated bounding-box extents.
    let bbox_w_s = w_s * cos.abs() + h_s * sin.abs();
    let bbox_h_s = w_s * sin.abs() + h_s * cos.abs();
    let max_half_dx = cx_s.min(stored_w - cx_s);
    let max_half_dy = cy_s.min(stored_h - cy_s);
    if !(max_half_dx > 0.25 && max_half_dy > 0.25 && bbox_w_s > 0.5 && bbox_h_s > 0.5) {
        return None;
    }
    let scale_x = (2.0 * max_half_dx / bbox_w_s).min(1.0);
    let scale_y = (2.0 * max_half_dy / bbox_h_s).min(1.0);
    let shrink = scale_x.min(scale_y);
    if !shrink.is_finite() || shrink <= 0.01 {
        return None;
    }
    w_s *= shrink;
    h_s *= shrink;
    let dx_s = w_s * cos - h_s * sin;
    let dy_s = w_s * sin + h_s * cos;
    if !(w_s > 0.5 && h_s > 0.5 && dx_s > 0.5 && dy_s > 0.5) {
        return None;
    }

    let left = ((cx_s - dx_s * 0.5) / stored_w).clamp(0.0, 1.0);
    let right = ((cx_s + dx_s * 0.5) / stored_w).clamp(0.0, 1.0);
    let top = ((cy_s - dy_s * 0.5) / stored_h).clamp(0.0, 1.0);
    let bottom = ((cy_s + dy_s * 0.5) / stored_h).clamp(0.0, 1.0);
    if !(left < right && top < bottom) {
        return None;
    }

    Some(Crop {
        left,
        top,
        right,
        bottom,
        angle_degrees: stored_angle,
        constrain_aspect: false,
    })
}

/// Computes the largest Lightroom-compatible [`Crop`] box inscribed inside a
/// display-oriented image of dimensions `(disp_w, disp_h)` rotated by
/// `angle_degrees`.
pub fn inscribed_crop_for_angle(
    disp_w: u32,
    disp_h: u32,
    angle_degrees: f32,
    orientation_applied: Option<u8>,
) -> Option<Crop> {
    if disp_w == 0 || disp_h == 0 || !angle_degrees.is_finite() {
        return None;
    }
    if angle_degrees.abs() <= 0.001 {
        return Some(Crop {
            left: 0.0,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
            angle_degrees: 0.0,
            constrain_aspect: false,
        });
    }
    let angle = angle_degrees.clamp(-45.0, 45.0);
    let w = disp_w as f32;
    let h = disp_h as f32;
    let (sin, cos) = angle.to_radians().sin_cos();
    let abs_sin = sin.abs();
    let abs_cos = cos.abs();

    let scale_x = w / (w * abs_cos + h * abs_sin);
    let scale_y = h / (w * abs_sin + h * abs_cos);
    let scale = scale_x.min(scale_y).min(1.0);
    if scale < 0.05 {
        return None;
    }

    display_box_to_stored_crop(
        w,
        h,
        (w * 0.5, h * 0.5),
        w * scale,
        h * scale,
        angle,
        orientation_applied,
    )
}

/// Detects the dominant near-horizontal / near-vertical tilt angle using
/// Sobel gradients + Hough line-continuity scoring.
///
/// Returns `Ok(None)` when no confident straight structure is detected or the
/// image is already level (`|angle| < 0.15°`).
pub fn auto_straighten(
    image: &DynamicImage,
    orientation_applied: Option<u8>,
    cancelled: &AtomicBool,
) -> image::ImageResult<Option<AutoStraightenResult>> {
    check(cancelled)?;
    let rgba = downscale_for_analysis(image, AUTO_STRAIGHTEN_MAX_EDGE, cancelled)?;
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    if w < 16 || h < 16 {
        return Ok(None);
    }

    // 1. Grayscale conversion + 3x3 Gaussian blur
    let mut gray = vec![0.0_f32; w * h];
    for y in 0..h {
        if y % 32 == 0 {
            check(cancelled)?;
        }
        for x in 0..w {
            let p = rgba.get_pixel(x as u32, y as u32);
            gray[y * w + x] =
                (0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2]))
                    / 255.0;
        }
    }
    let mut smooth = vec![0.0_f32; w * h];
    for y in 1..(h - 1) {
        if y % 32 == 0 {
            check(cancelled)?;
        }
        for x in 1..(w - 1) {
            let sum = gray[(y - 1) * w + (x - 1)]
                + 2.0 * gray[(y - 1) * w + x]
                + gray[(y - 1) * w + (x + 1)]
                + 2.0 * gray[y * w + (x - 1)]
                + 4.0 * gray[y * w + x]
                + 2.0 * gray[y * w + (x + 1)]
                + gray[(y + 1) * w + (x - 1)]
                + 2.0 * gray[(y + 1) * w + x]
                + gray[(y + 1) * w + (x + 1)];
            smooth[y * w + x] = sum / 16.0;
        }
    }

    // 2. Sobel gradients inside interior margin (exclude 2% border)
    let margin_x = (w / 50).max(2);
    let margin_y = (h / 50).max(2);
    if w <= 2 * margin_x + 4 || h <= 2 * margin_y + 4 {
        return Ok(None);
    }

    let mut candidates: Vec<(f32, f32, f32, bool)> = Vec::new();
    let mut mag_hist = [0_u32; 256];
    let mut total_interior = 0_u64;

    for y in margin_y..(h - margin_y) {
        if y % 32 == 0 {
            check(cancelled)?;
        }
        for x in margin_x..(w - margin_x) {
            let tl = smooth[(y - 1) * w + (x - 1)];
            let tc = smooth[(y - 1) * w + x];
            let tr = smooth[(y - 1) * w + (x + 1)];
            let ml = smooth[y * w + (x - 1)];
            let mr = smooth[y * w + (x + 1)];
            let bl = smooth[(y + 1) * w + (x - 1)];
            let bc = smooth[(y + 1) * w + x];
            let br = smooth[(y + 1) * w + (x + 1)];

            let gx = -tl + tr - 2.0 * ml + 2.0 * mr - bl + br;
            let gy = -tl - 2.0 * tc - tr + bl + 2.0 * bc + br;
            let mag = gx.hypot(gy);
            total_interior += 1;
            let bin = ((mag * 127.0).round() as usize).min(255);
            mag_hist[bin] += 1;
            if mag >= 0.06 {
                if gy.abs() > 1.5 * gx.abs() {
                    candidates.push((x as f32, y as f32, mag, true));
                } else if gx.abs() > 1.5 * gy.abs() {
                    candidates.push((x as f32, y as f32, mag, false));
                }
            }
        }
    }

    if candidates.len() < 32 {
        return Ok(None);
    }

    let target_88 = ((total_interior as f64) * 0.88) as u64;
    let mut acc = 0_u64;
    let mut mag_threshold = 0.08_f32;
    for (bin, &count) in mag_hist.iter().enumerate() {
        acc += u64::from(count);
        if acc >= target_88 {
            mag_threshold = (bin as f32 / 127.0).max(0.08);
            break;
        }
    }

    let strong: Vec<(f32, f32, f32, bool)> = candidates
        .into_iter()
        .filter(|&(_, _, mag, _)| mag >= mag_threshold)
        .collect();
    if strong.len() < 24 {
        return Ok(None);
    }

    let stride = (strong.len() / 6000).max(1);

    // 3. Hough line accumulator over [-15°, +15°] at 0.25° resolution
    const HALF_RANGE_DEG: f32 = 15.0;
    const STEP_DEG: f32 = 0.25;
    const ANGLE_BINS: usize = 121;
    const RHO_BINS: usize = 256;

    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let max_rho = cx.hypot(cy).max(1.0);

    let mut sin_cos_lut = [(0.0_f32, 1.0_f32); ANGLE_BINS];
    for (abin, entry) in sin_cos_lut.iter_mut().enumerate() {
        let deg = -HALF_RANGE_DEG + abin as f32 * STEP_DEG;
        *entry = deg.to_radians().sin_cos();
    }

    let mut accum_h = vec![0.0_f32; ANGLE_BINS * RHO_BINS];
    let mut accum_v = vec![0.0_f32; ANGLE_BINS * RHO_BINS];

    for (idx, &(x, y, mag, is_horiz)) in strong.iter().step_by(stride).enumerate() {
        if idx % 256 == 0 {
            check(cancelled)?;
        }
        let rx = x - cx;
        let ry = y - cy;
        if is_horiz {
            for (abin, &(sin, cos)) in sin_cos_lut.iter().enumerate() {
                let rho_h = -rx * sin + ry * cos;
                let rbin = (((rho_h / max_rho) * 0.5 + 0.5) * (RHO_BINS - 1) as f32)
                    .round()
                    .clamp(0.0, (RHO_BINS - 1) as f32) as usize;
                accum_h[abin * RHO_BINS + rbin] += mag;
            }
        } else {
            for (abin, &(sin, cos)) in sin_cos_lut.iter().enumerate() {
                let rho_v = rx * cos + ry * sin;
                let rbin = (((rho_v / max_rho) * 0.5 + 0.5) * (RHO_BINS - 1) as f32)
                    .round()
                    .clamp(0.0, (RHO_BINS - 1) as f32) as usize;
                accum_v[abin * RHO_BINS + rbin] += mag;
            }
        }
    }

    let mut raw_scores = [0.0_f32; ANGLE_BINS];
    for (abin, score) in raw_scores.iter_mut().enumerate() {
        let base = abin * RHO_BINS;
        let mut energy = 0.0_f32;
        for r in 0..RHO_BINS {
            let vh = accum_h[base + r];
            let vv = accum_v[base + r];
            energy += vh * vh + vv * vv;
        }
        *score = energy;
    }

    let mut scores = [0.0_f32; ANGLE_BINS];
    for i in 0..ANGLE_BINS {
        let prev = if i > 0 {
            raw_scores[i - 1]
        } else {
            raw_scores[i]
        };
        let next = if i + 1 < ANGLE_BINS {
            raw_scores[i + 1]
        } else {
            raw_scores[i]
        };
        scores[i] = 0.25 * prev + 0.5 * raw_scores[i] + 0.25 * next;
    }

    let (best_idx, &best_score) = scores
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap();

    let mut sorted = scores.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median_score = sorted[sorted.len() / 2].max(1e-6);
    let confidence = best_score / median_score;
    if confidence < 2.0 {
        return Ok(None);
    }

    let sub_offset = if best_idx > 0 && best_idx + 1 < ANGLE_BINS {
        let y0 = scores[best_idx - 1];
        let y1 = scores[best_idx];
        let y2 = scores[best_idx + 1];
        let denom = y0 - 2.0 * y1 + y2;
        if denom.abs() > 1e-6 {
            (0.5 * (y0 - y2) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        }
    } else {
        0.0
    };

    let detected_deg = -HALF_RANGE_DEG + (best_idx as f32 + sub_offset) * STEP_DEG;
    let angle_degrees = round_step(detected_deg, 0.05);
    if angle_degrees.abs() < 0.15 {
        return Ok(None);
    }

    let Some(crop) = inscribed_crop_for_angle(
        image.width(),
        image.height(),
        angle_degrees,
        orientation_applied,
    ) else {
        return Ok(None);
    };
    Ok(Some(AutoStraightenResult {
        angle_degrees,
        confidence,
        crop,
    }))
}

/// Fits a robust line `dep = slope * indep + intercept` to `points` using
/// deterministic RANSAC + least-squares refit on inliers.
fn fit_line_ransac(points: &[(f32, f32)], inlier_tol: f32) -> Option<(f32, f32, usize)> {
    let n = points.len();
    if n < 8 {
        return None;
    }
    let step = (n / 24).max(1);
    let mut best_inliers = 0_usize;
    let mut best_model = (0.0_f32, 0.0_f32);

    for i in (0..n).step_by(step) {
        for j in ((i + step)..n).step_by(step) {
            let (x0, y0) = points[i];
            let (x1, y1) = points[j];
            let dx = x1 - x0;
            if dx.abs() < 4.0 {
                continue;
            }
            let slope = (y1 - y0) / dx;
            if slope.abs() > 0.30 {
                continue;
            }
            let intercept = y0 - slope * x0;
            let inliers = points
                .iter()
                .filter(|&&(x, y)| (y - (slope * x + intercept)).abs() <= inlier_tol)
                .count();
            if inliers > best_inliers {
                best_inliers = inliers;
                best_model = (slope, intercept);
            }
        }
    }

    if best_inliers < (n / 3).max(6) {
        return None;
    }

    let (mut sx, mut sy, mut sxx, mut sxy, mut count) =
        (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64, 0_usize);
    for &(x, y) in points {
        if (y - (best_model.0 * x + best_model.1)).abs() <= inlier_tol {
            let xf = f64::from(x);
            let yf = f64::from(y);
            sx += xf;
            sy += yf;
            sxx += xf * xf;
            sxy += xf * yf;
            count += 1;
        }
    }
    if count < 6 {
        return None;
    }
    let cf = count as f64;
    let denom = cf * sxx - sx * sx;
    if denom.abs() < 1e-6 {
        return None;
    }
    let slope = ((cf * sxy - sx * sy) / denom) as f32;
    let intercept = ((sy - f64::from(slope) * sx) / cf) as f32;
    Some((slope, intercept, count))
}

fn strip_white_border_color(samples: &[[u8; 3]], border_tol: f32) -> Option<[f32; 3]> {
    if samples.is_empty() {
        return None;
    }
    let mut rs: Vec<u8> = samples.iter().map(|p| p[0]).collect();
    let mut gs: Vec<u8> = samples.iter().map(|p| p[1]).collect();
    let mut bs: Vec<u8> = samples.iter().map(|p| p[2]).collect();
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let med = [
        f32::from(rs[rs.len() / 2]),
        f32::from(gs[gs.len() / 2]),
        f32::from(bs[bs.len() / 2]),
    ];
    let luma = 0.2126 * med[0] + 0.7152 * med[1] + 0.0722 * med[2];
    if luma < 190.0 {
        return None;
    }
    let matches = samples
        .iter()
        .filter(|p| {
            let dr = f32::from(p[0]) - med[0];
            let dg = f32::from(p[1]) - med[1];
            let db = f32::from(p[2]) - med[2];
            (dr * dr + dg * dg + db * db).sqrt() <= border_tol
        })
        .count();
    if matches * 100 >= samples.len() * 60 {
        Some(med)
    } else {
        None
    }
}

/// Automatically detects and crops white/off-white scanner borders around a
/// scanned photo (including corner-aligned 1–2 border scans and slightly skewed
/// flatbed scans) using edge-connected flood-fill and RANSAC 4-edge deskewing.
///
/// Returns `Ok(None)` if no scanner border is detected or the image needs no
/// meaningful crop.
pub fn auto_crop_borders(
    image: &DynamicImage,
    orientation_applied: Option<u8>,
    cancelled: &AtomicBool,
) -> image::ImageResult<Option<Crop>> {
    check(cancelled)?;
    let rgba = downscale_for_analysis(image, AUTO_CROP_MAX_EDGE, cancelled)?;
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    if w < 32 || h < 32 {
        return Ok(None);
    }

    // 1. Sample each of the 4 outer rim strips independently (no full-image scan)
    let rim = (w.min(h) / 80).clamp(2, 8);
    let border_tol = 42.0_f32;
    let mut top_strip = Vec::with_capacity(w * rim);
    let mut bot_strip = Vec::with_capacity(w * rim);
    let mut left_strip = Vec::with_capacity(h * rim);
    let mut right_strip = Vec::with_capacity(h * rim);

    for y in 0..rim {
        for x in 0..w {
            let p = rgba.get_pixel(x as u32, y as u32).0;
            top_strip.push([p[0], p[1], p[2]]);
            let pb = rgba.get_pixel(x as u32, (h - 1 - y) as u32).0;
            bot_strip.push([pb[0], pb[1], pb[2]]);
        }
    }
    check(cancelled)?;
    for y in 0..h {
        for x in 0..rim {
            let p = rgba.get_pixel(x as u32, y as u32).0;
            left_strip.push([p[0], p[1], p[2]]);
            let pr = rgba.get_pixel((w - 1 - x) as u32, y as u32).0;
            right_strip.push([pr[0], pr[1], pr[2]]);
        }
    }
    check(cancelled)?;

    let side_colors = [
        strip_white_border_color(&top_strip, border_tol),
        strip_white_border_color(&bot_strip, border_tol),
        strip_white_border_color(&left_strip, border_tol),
        strip_white_border_color(&right_strip, border_tol),
    ];
    let detected_colors: Vec<[f32; 3]> = side_colors.into_iter().flatten().collect();
    if detected_colors.is_empty() {
        return Ok(None);
    }

    // Consensus platen color from the detected white-border sides only.
    let mut bg = [0.0_f32; 3];
    for c in &detected_colors {
        bg[0] += c[0];
        bg[1] += c[1];
        bg[2] += c[2];
    }
    let inv_n = 1.0 / detected_colors.len() as f32;
    bg = [bg[0] * inv_n, bg[1] * inv_n, bg[2] * inv_n];

    let color_dist = |p: &[u8; 4]| -> f32 {
        let dr = f32::from(p[0]) - bg[0];
        let dg = f32::from(p[1]) - bg[1];
        let db = f32::from(p[2]) - bg[2];
        (dr * dr + dg * dg + db * db).sqrt()
    };

    // 2. Quick grayscale gradient magnitude so flood-fill stops cleanly at photo edges
    let mut gray = vec![0.0_f32; w * h];
    for y in 0..h {
        if y % 32 == 0 {
            check(cancelled)?;
        }
        for x in 0..w {
            let p = rgba.get_pixel(x as u32, y as u32).0;
            gray[y * w + x] =
                0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2]);
        }
    }
    let grad_at = |x: usize, y: usize| -> f32 {
        let xm = x.saturating_sub(1);
        let xp = (x + 1).min(w - 1);
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(h - 1);
        let gx = gray[y * w + xp] - gray[y * w + xm];
        let gy = gray[yp * w + x] - gray[ym * w + x];
        gx.hypot(gy)
    };

    // 3. Edge-connected BFS flood fill from all 4 outer borders
    let mut is_border = vec![false; w * h];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let grad_tol = 28.0_f32;

    let try_seed =
        |x: usize, y: usize, is_border: &mut [bool], queue: &mut VecDeque<(usize, usize)>| {
            let idx = y * w + x;
            if !is_border[idx] && color_dist(&rgba.get_pixel(x as u32, y as u32).0) <= border_tol {
                is_border[idx] = true;
                queue.push_back((x, y));
            }
        };
    for x in 0..w {
        try_seed(x, 0, &mut is_border, &mut queue);
        try_seed(x, h - 1, &mut is_border, &mut queue);
    }
    for y in 0..h {
        try_seed(0, y, &mut is_border, &mut queue);
        try_seed(w - 1, y, &mut is_border, &mut queue);
    }

    let mut popped = 0_usize;
    while let Some((x, y)) = queue.pop_front() {
        popped += 1;
        if popped.is_multiple_of(4096) {
            check(cancelled)?;
        }
        let neighbors = [
            (x.wrapping_sub(1), y),
            (x + 1, y),
            (x, y.wrapping_sub(1)),
            (x, y + 1),
        ];
        for (nx, ny) in neighbors {
            if nx >= w || ny >= h {
                continue;
            }
            let nidx = ny * w + nx;
            if is_border[nidx] {
                continue;
            }
            if color_dist(&rgba.get_pixel(nx as u32, ny as u32).0) <= border_tol
                && grad_at(nx, ny) <= grad_tol
            {
                is_border[nidx] = true;
                queue.push_back((nx, ny));
            }
        }
    }

    // 4. Collect boundary transition points along all 4 sides
    let mut top_pts = Vec::new();
    let mut bottom_pts = Vec::new();
    let mut left_pts = Vec::new();
    let mut right_pts = Vec::new();

    let x_step = (w / 200).max(1);
    for x in (w / 10..(w * 9 / 10)).step_by(x_step) {
        if let Some(y) = (0..h).find(|&y| !is_border[y * w + x]) {
            top_pts.push((x as f32, y as f32));
        }
        if let Some(y) = (0..h).rev().find(|&y| !is_border[y * w + x]) {
            bottom_pts.push((x as f32, y as f32));
        }
    }
    let y_step = (h / 200).max(1);
    for y in (h / 10..(h * 9 / 10)).step_by(y_step) {
        if let Some(x) = (0..w).find(|&x| !is_border[y * w + x]) {
            left_pts.push((y as f32, x as f32));
        }
        if let Some(x) = (0..w).rev().find(|&x| !is_border[y * w + x]) {
            right_pts.push((y as f32, x as f32));
        }
    }

    if top_pts.len() < 8 || bottom_pts.len() < 8 || left_pts.len() < 8 || right_pts.len() < 8 {
        return Ok(None);
    }

    // 5. RANSAC line fit only on sides that actually have a white border margin
    // (flush sides against the scanner bezel stay at 0° and must not bias skew).
    let median_dep = |pts: &[(f32, f32)]| -> f32 {
        let mut vals: Vec<f32> = pts.iter().map(|p| p.1).collect();
        vals.sort_by(|a, b| a.total_cmp(b));
        vals[vals.len() / 2]
    };
    let min_margin = 3.0_f32;
    let top_has_border = median_dep(&top_pts) >= min_margin;
    let bot_has_border = (h as f32 - 1.0 - median_dep(&bottom_pts)) >= min_margin;
    let left_has_border = median_dep(&left_pts) >= min_margin;
    let right_has_border = (w as f32 - 1.0 - median_dep(&right_pts)) >= min_margin;

    let inlier_tol = (w.min(h) as f32 * 0.008).max(2.5);
    let mut angle_votes = Vec::new();
    if top_has_border && let Some((slope, _, _)) = fit_line_ransac(&top_pts, inlier_tol) {
        angle_votes.push(slope.atan().to_degrees());
    }
    if bot_has_border && let Some((slope, _, _)) = fit_line_ransac(&bottom_pts, inlier_tol) {
        angle_votes.push(slope.atan().to_degrees());
    }
    if left_has_border && let Some((slope, _, _)) = fit_line_ransac(&left_pts, inlier_tol) {
        angle_votes.push(-slope.atan().to_degrees());
    }
    if right_has_border && let Some((slope, _, _)) = fit_line_ransac(&right_pts, inlier_tol) {
        angle_votes.push(-slope.atan().to_degrees());
    }

    let mut angle_degrees = if angle_votes.is_empty() {
        0.0
    } else {
        angle_votes.sort_by(|a, b| a.total_cmp(b));
        let mid = angle_votes.len() / 2;
        let median = if angle_votes.len() % 2 == 0 {
            0.5 * (angle_votes[mid - 1] + angle_votes[mid])
        } else {
            angle_votes[mid]
        };
        median.clamp(-15.0, 15.0)
    };
    if angle_degrees.abs() < 0.25 {
        angle_degrees = 0.0;
    } else {
        angle_degrees = round_step(angle_degrees, 0.05);
    }

    // 6. Project boundary points into the deskewed (u, v) frame centered on image
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let (sin, cos) = angle_degrees.to_radians().sin_cos();
    let to_uv = |x: f32, y: f32| -> (f32, f32) {
        let rx = x - cx;
        let ry = y - cy;
        (rx * cos + ry * sin, -rx * sin + ry * cos)
    };

    let mut top_v: Vec<f32> = top_pts.iter().map(|&(x, y)| to_uv(x, y).1).collect();
    let mut bot_v: Vec<f32> = bottom_pts.iter().map(|&(x, y)| to_uv(x, y).1).collect();
    let mut left_u: Vec<f32> = left_pts.iter().map(|&(y, x)| to_uv(x, y).0).collect();
    let mut right_u: Vec<f32> = right_pts.iter().map(|&(y, x)| to_uv(x, y).0).collect();

    top_v.sort_by(|a, b| a.total_cmp(b));
    bot_v.sort_by(|a, b| a.total_cmp(b));
    left_u.sort_by(|a, b| a.total_cmp(b));
    right_u.sort_by(|a, b| a.total_cmp(b));

    // Use robust inner percentiles (75th on top/left, 25th on bottom/right) so
    // the crop stays cleanly inside the photo even near tiny corner notches.
    let pct_val = |v: &[f32], p: f32| -> f32 {
        let idx = ((v.len() - 1) as f32 * p).round() as usize;
        v[idx.min(v.len() - 1)]
    };

    let mut u_min = pct_val(&left_u, 0.75);
    let mut u_max = pct_val(&right_u, 0.25);
    let mut v_min = pct_val(&top_v, 0.75);
    let mut v_max = pct_val(&bot_v, 0.25);

    // Small inward safety margin (0.4%) on bordered sides to trim scanner edge shadows.
    let inset_u = (u_max - u_min) * 0.004;
    let inset_v = (v_max - v_min) * 0.004;
    if left_has_border {
        u_min += inset_u;
    }
    if right_has_border {
        u_max -= inset_u;
    }
    if top_has_border {
        v_min += inset_v;
    }
    if bot_has_border {
        v_max -= inset_v;
    }

    // If a flush bezel side + non-zero skew puts any of the 4 rotated corners
    // outside [0, w] x [0, h], pull only the offending side inward in (u, v)
    // space so bordered sides aren't over-cropped.
    if angle_degrees.abs() > 0.001 {
        let wf = w as f32;
        let hf = h as f32;
        for _ in 0..8 {
            let corners = [
                (u_min, v_min),
                (u_max, v_min),
                (u_min, v_max),
                (u_max, v_max),
            ];
            let mut adjusted = false;
            for (u, v) in corners {
                let x = cx + u * cos - v * sin;
                let y = cy + u * sin + v * cos;
                if x < 0.0 {
                    u_min += (-x) / cos.abs().max(0.5);
                    adjusted = true;
                } else if x > wf {
                    u_max -= (x - wf) / cos.abs().max(0.5);
                    adjusted = true;
                }
                if y < 0.0 {
                    v_min += (-y) / cos.abs().max(0.5);
                    adjusted = true;
                } else if y > hf {
                    v_max -= (y - hf) / cos.abs().max(0.5);
                    adjusted = true;
                }
            }
            if !adjusted || u_min >= u_max || v_min >= v_max {
                break;
            }
        }
    }

    let box_w = u_max - u_min;
    let box_h = v_max - v_min;
    if box_w < w as f32 * 0.20 || box_h < h as f32 * 0.20 {
        return Ok(None);
    }

    let cu = 0.5 * (u_min + u_max);
    let cv = 0.5 * (v_min + v_max);
    let center_x = cx + cu * cos - cv * sin;
    let center_y = cy + cu * sin + cv * cos;

    let Some(crop) = display_box_to_stored_crop(
        w as f32,
        h as f32,
        (center_x, center_y),
        box_w,
        box_h,
        angle_degrees,
        orientation_applied,
    ) else {
        return Ok(None);
    };

    let trimmed = crop.left > 0.008
        || crop.top > 0.008
        || crop.right < 0.992
        || crop.bottom < 0.992
        || crop.angle_degrees.abs() >= 0.25;
    if !trimmed {
        return Ok(None);
    }

    Ok(Some(crop))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rendering::develop::resolve_display_crop_box;
    use image::Rgba;
    use test_r::test;

    #[test]
    fn auto_tone_brightens_dark_darkens_bright_and_leaves_bw_uncolored() {
        let cancel = AtomicBool::new(false);

        let dark =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(128, 96, Rgba([40, 42, 45, 255])));
        let dark_res = auto_tone(&dark, &cancel).unwrap();
        assert!(dark_res.exposure_ev > 0.5);

        let bright =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(128, 96, Rgba([225, 222, 220, 255])));
        let bright_res = auto_tone(&bright, &cancel).unwrap();
        assert!(bright_res.exposure_ev < -0.5);

        // Pure grayscale / B&W image must not receive artificial vibrance/saturation
        let bw =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(128, 96, Rgba([120, 120, 120, 255])));
        let bw_res = auto_tone(&bw, &cancel).unwrap();
        assert_eq!(bw_res.vibrance, 0.0);
        assert_eq!(bw_res.saturation, 0.0);
    }

    #[test]
    fn display_box_round_trips_across_all_exif_orientations_and_signs() {
        let (disp_w, disp_h) = (400_u32, 300_u32);
        for orient in 1_u8..=8 {
            for angle in [-6.5_f32, 0.0, 5.25] {
                let center = (210.0_f32, 145.0_f32);
                let box_w = 240.0_f32;
                let box_h = 180.0_f32;
                let crop = display_box_to_stored_crop(
                    disp_w as f32,
                    disp_h as f32,
                    center,
                    box_w,
                    box_h,
                    angle,
                    Some(orient),
                )
                .expect("valid crop");
                let resolved = resolve_display_crop_box(crop, disp_w, disp_h, Some(orient))
                    .expect("resolved box");
                assert!(
                    (resolved.center().0 - center.0).abs() < 0.05
                        && (resolved.center().1 - center.1).abs() < 0.05,
                    "orient={orient} angle={angle}: center mismatch {:?} vs {:?}",
                    resolved.center(),
                    center
                );
                assert!(
                    (resolved.width() - box_w).abs() < 0.05
                        && (resolved.height() - box_h).abs() < 0.05,
                    "orient={orient} angle={angle}: size mismatch ({}, {}) vs ({}, {})",
                    resolved.width(),
                    resolved.height(),
                    box_w,
                    box_h
                );
                let (sin, cos) = angle.to_radians().sin_cos();
                assert!(
                    (resolved.axis_u().0 - cos).abs() < 1e-3
                        && (resolved.axis_u().1 - sin).abs() < 1e-3,
                    "orient={orient} angle={angle}: axis_u mismatch {:?} vs ({cos}, {sin})",
                    resolved.axis_u()
                );
            }
        }
    }

    #[test]
    fn auto_straighten_detects_positive_and_negative_tilted_horizons() {
        let cancel = AtomicBool::new(false);
        let (w, h) = (400_u32, 300_u32);
        for true_tilt_deg in [4.0_f32, -3.5_f32] {
            let slope = true_tilt_deg.to_radians().tan();
            let mut img = RgbaImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let horizon_y = 150.0 + (x as f32 - 200.0) * slope;
                    let color = if (y as f32) < horizon_y {
                        Rgba([160, 195, 235, 255])
                    } else {
                        Rgba([45, 70, 50, 255])
                    };
                    img.put_pixel(x, y, color);
                }
            }
            let result = auto_straighten(&DynamicImage::ImageRgba8(img), Some(6), &cancel)
                .unwrap()
                .expect("should detect tilted horizon");
            assert!(
                (result.angle_degrees - true_tilt_deg).abs() < 0.6,
                "expected angle near {true_tilt_deg}°, got {:.2}°",
                result.angle_degrees
            );
            // Verify stored crop resolves cleanly under orientation 6
            let resolved = resolve_display_crop_box(result.crop, w, h, Some(6)).unwrap();
            assert!(resolved.width() > 250.0 && resolved.height() > 180.0);
        }
    }

    #[test]
    fn auto_crop_borders_handles_skewed_and_corner_aligned_scans() {
        let cancel = AtomicBool::new(false);
        let (w, h) = (400_u32, 300_u32);

        // Case 1: All 4 sides white border with 3° skew and interior white cloud
        let mut img = RgbaImage::from_pixel(w, h, Rgba([248, 247, 245, 255]));
        let tilt_deg = 3.0_f32;
        let (sin, cos) = tilt_deg.to_radians().sin_cos();
        let (cx, cy) = (200.0_f32, 150.0_f32);
        for y in 0..h {
            for x in 0..w {
                let rx = x as f32 - cx;
                let ry = y as f32 - cy;
                let u = rx * cos + ry * sin;
                let v = -rx * sin + ry * cos;
                if u.abs() <= 140.0 && v.abs() <= 100.0 {
                    let pixel = if (u - 10.0).hypot(v + 20.0) < 25.0 {
                        Rgba([250, 250, 250, 255])
                    } else {
                        Rgba([60, 110, 85, 255])
                    };
                    img.put_pixel(x, y, pixel);
                }
            }
        }
        let crop = auto_crop_borders(&DynamicImage::ImageRgba8(img), None, &cancel)
            .unwrap()
            .expect("should detect white scan borders");
        assert!((crop.angle_degrees - tilt_deg).abs() < 0.8);
        assert!(crop.left > 0.10 && crop.right < 0.90 && crop.top > 0.10 && crop.bottom < 0.90);

        // Case 2: Corner-aligned flatbed scan (flush top-left, white border only on right & bottom)
        let mut corner = RgbaImage::from_pixel(w, h, Rgba([250, 250, 248, 255]));
        for y in 0..220 {
            for x in 0..310 {
                corner.put_pixel(x, y, Rgba([70, 95, 120, 255]));
            }
        }
        let corner_crop = auto_crop_borders(&DynamicImage::ImageRgba8(corner), None, &cancel)
            .unwrap()
            .expect("should detect 2-sided corner-aligned white borders");
        assert!(corner_crop.left < 0.02 && corner_crop.top < 0.02);
        assert!(corner_crop.right < 0.82 && corner_crop.bottom < 0.78);
    }
}
