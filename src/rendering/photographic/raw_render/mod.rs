use std::sync::{Arc, atomic::AtomicBool};

use image::DynamicImage;

use super::{
    AppliedPhotographicTransform, OutputEncoding, PhotographicSettings,
    colour::render_linear_rgb_with_exposure, lens, rawler_stage,
    scene_linear::apply_recipe_scene_linear, white_balance,
};
use crate::{catalog::DevelopRecipe, rendering::decoded::DecodedRaw};

/// Coordinates the decoded RAW source, Rawler's compound stage, and Rekesz-owned
/// scene-linear, exposure, colour, tone, and orientation stages.
#[cfg(test)]
pub(in crate::rendering) fn render_raw(
    decoded: &DecodedRaw,
    settings: &PhotographicSettings,
    recipe: Option<&DevelopRecipe>,
    lens_correction: bool,
    cancelled: &Arc<AtomicBool>,
) -> Result<(DynamicImage, AppliedPhotographicTransform), String> {
    render_raw_bounded(decoded, settings, recipe, lens_correction, None, cancelled)
}

/// Renders a decoded RAW image, optionally downsampling the scene-linear RGB
/// buffer to `max_dimension` right after demosaic to bound working-set RAM and
/// CPU time during face analysis.
pub(in crate::rendering) fn render_raw_bounded(
    decoded: &DecodedRaw,
    settings: &PhotographicSettings,
    recipe: Option<&DevelopRecipe>,
    lens_correction: bool,
    max_dimension: Option<u32>,
    cancelled: &Arc<AtomicBool>,
) -> Result<(DynamicImage, AppliedPhotographicTransform), String> {
    let mut overridden;
    let raw = if let Some(recipe) = recipe
        && (recipe.white_balance.is_some() || recipe.white_balance_increment.is_some())
    {
        overridden = decoded.raw.clone();
        overridden.wb_coeffs = white_balance::normalized_coefficients(&decoded.raw, recipe);
        &overridden
    } else {
        &decoded.raw
    };
    let mut linear = rawler_stage::develop_linear(raw, cancelled)?;
    // Lens correction runs first, in sensor space: before any metering and
    // before derivative downscaling. Geometry first — the vignette LUT
    // radii were calibrated on the corrected frame, so the gain must index
    // the warped geometry.
    if lens_correction
        && let Some(entry) =
            super::embedded_lens_entry(raw.clean_model.as_str(), decoded.focal_length)
    {
        lens::apply_geometry(&mut linear.pixels, linear.width, linear.height, &entry);
        lens::apply_vignette(
            &mut linear.pixels,
            linear.width,
            linear.height,
            &entry.vignette,
        );
    }
    if let Some(limit) = max_dimension
        && limit > 0
        && linear.width.max(linear.height) > limit
    {
        linear = downsample_linear(linear, limit);
    }
    render_linear(linear, decoded.orientation, settings, recipe, cancelled)
}

fn downsample_linear(
    linear: rawler_stage::LinearRgb,
    max_dimension: u32,
) -> rawler_stage::LinearRgb {
    let src_w = linear.width as usize;
    let src_h = linear.height as usize;
    if src_w == 0 || src_h == 0 {
        return linear;
    }
    let scale = max_dimension as f64 / src_w.max(src_h) as f64;
    let dst_w = ((src_w as f64 * scale).round() as usize).max(1);
    let dst_h = ((src_h as f64 * scale).round() as usize).max(1);
    let mut out = vec![[0.0_f32; 3]; dst_w * dst_h];
    for dy in 0..dst_h {
        let y0 = dy * src_h / dst_h;
        let y1 = ((dy + 1) * src_h / dst_h).max(y0 + 1).min(src_h);
        for dx in 0..dst_w {
            let x0 = dx * src_w / dst_w;
            let x1 = ((dx + 1) * src_w / dst_w).max(x0 + 1).min(src_w);
            let mut sum = [0.0_f32; 3];
            let mut count = 0_u32;
            for sy in y0..y1 {
                let row = sy * src_w;
                for sx in x0..x1 {
                    let px = linear.pixels[row + sx];
                    sum[0] += px[0];
                    sum[1] += px[1];
                    sum[2] += px[2];
                    count += 1;
                }
            }
            let inv = 1.0 / count.max(1) as f32;
            out[dy * dst_w + dx] = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        }
    }
    rawler_stage::LinearRgb {
        width: dst_w as u32,
        height: dst_h as u32,
        pixels: out,
    }
}

fn render_linear(
    mut linear: rawler_stage::LinearRgb,
    orientation: Option<image::metadata::Orientation>,
    settings: &PhotographicSettings,
    recipe: Option<&DevelopRecipe>,
    cancelled: &Arc<AtomicBool>,
) -> Result<(DynamicImage, AppliedPhotographicTransform), String> {
    let recipe_exposure = recipe.and_then(|recipe| recipe.exposure_ev).unwrap_or(0.0);
    let developed_baseline = if recipe.is_some() { 0.75 } else { 0.0 };
    let automatic = apply_recipe_scene_linear(
        &mut linear.pixels,
        linear.width,
        linear.height,
        settings,
        recipe,
        developed_baseline,
        cancelled,
    )?;
    let mut adjusted = *settings;
    let (image, automatic_exposure_stops) = render_linear_rgb_with_exposure(
        linear.width,
        linear.height,
        linear.pixels,
        &adjusted,
        automatic,
        cancelled,
    )?;
    let mut image = DynamicImage::ImageRgb8(image);
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    adjusted.exposure_compensation_stops += recipe_exposure;
    adjusted.exposure_compensation_stops += developed_baseline;
    Ok((
        image,
        AppliedPhotographicTransform {
            settings: adjusted,
            automatic_exposure_stops,
            total_exposure_stops: automatic_exposure_stops
                + settings.exposure_compensation_stops
                + recipe_exposure
                + developed_baseline,
            output_encoding: OutputEncoding::Srgb,
            orientation_applied: orientation.map(|value| value.to_exif()),
        },
    ))
}

#[cfg(test)]
mod tests;
