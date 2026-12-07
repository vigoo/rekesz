use std::sync::{Arc, atomic::AtomicBool};

use image::DynamicImage;
use rayon::prelude::*;

use super::{
    AppliedPhotographicTransform, OutputEncoding, PhotographicSettings, check_cancelled,
    colour::{ColourToneOptions, render_linear_rgb_with_exposure},
    lens, rawler_stage,
    scene_linear::apply_recipe_scene_linear,
    white_balance,
};
use crate::{catalog::DevelopRecipe, rendering::decoded::DecodedRaw};

/// Coordinates the decoded RAW source, Rawler's compound stage, and Rekesz-owned
/// scene-linear, exposure, colour, tone, and orientation stages.
#[cfg(test)]
pub(crate) fn render_raw(
    decoded: &DecodedRaw,
    settings: &PhotographicSettings,
    recipe: Option<&DevelopRecipe>,
    lens_correction: bool,
    cancelled: &Arc<AtomicBool>,
) -> Result<(DynamicImage, AppliedPhotographicTransform), String> {
    render_raw_bounded(decoded, settings, recipe, lens_correction, None, cancelled)
}

/// Renders a decoded RAW image, optionally downsampling the scene-linear RGB
/// buffer to `max_dimension` right after demosaic/lens-correction to bound
/// working-set RAM and CPU time for baseline thumbnails and face analysis.
pub(crate) fn render_raw_bounded(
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
        overridden = decoded.raw().clone();
        overridden.wb_coeffs = white_balance::normalized_coefficients(decoded.raw(), recipe);
        &overridden
    } else {
        decoded.raw()
    };
    let mut linear = rawler_stage::develop_linear(raw, cancelled)?;
    // Lens correction runs first, in sensor space: before any metering and
    // before derivative downscaling. Geometry first — the vignette LUT
    // radii were calibrated on the corrected frame, so the gain must index
    // the warped geometry.
    if lens_correction
        && let Some(entry) =
            super::embedded_lens_entry(raw.clean_model.as_str(), decoded.focal_length())
    {
        let width = linear.width();
        let height = linear.height();
        lens::apply_geometry(linear.pixels_mut(), width, height, &entry);
        lens::apply_vignette(linear.pixels_mut(), width, height, &entry.vignette);
    }
    // DNG 1.6 ProfileGainTableMap (0xCD2D) operates on scene-linear RGB right
    // after BaselineExposure and before any develop-recipe or auto-exposure
    // pass, bringing HDR camera DNGs (Apple ProRAW, Pixel RAW, etc.) into
    // standard display-ready dynamic range.
    let dng = decoded.dng();
    let pre_applied_dng_baseline = if let Some(gain_map) = dng.gain_table_map() {
        let baseline_ev = dng.baseline_exposure().unwrap_or(0.0);
        let pre_exposure = 2.0_f32.powf(baseline_ev);
        let width = linear.width();
        let height = linear.height();
        gain_map.apply_with_exposure(
            linear.pixels_mut(),
            width,
            height,
            pre_exposure,
            cancelled,
        )?;
        Some(baseline_ev)
    } else {
        None
    };
    // When ProfileGainTableMap already brought an unedited DNG into display
    // dynamic range, keep automatic exposure at identity (1.0) instead of
    // stacking Rekesz's aesthetic auto-exposure on top of the camera's tone map.
    let mut precomputed_automatic = if recipe.is_none() && pre_applied_dng_baseline.is_some() {
        Some(1.0)
    } else {
        None
    };
    if let Some(limit) = max_dimension
        && limit > 0
        && linear.width().max(linear.height()) > limit
    {
        // Meter auto-exposure on the full-resolution linear frame before box
        // downsampling so baseline thumbnails match full-resolution Preview and
        // Full exposure stops even on noisy or letterboxed frames.
        if recipe.is_none() && precomputed_automatic.is_none() {
            precomputed_automatic = Some(super::exposure::exposure_multiplier(
                linear.pixels(),
                settings.auto_exposure,
                cancelled,
            )?);
        }
        linear = downsample_linear(linear, limit, cancelled)?;
    }
    let options = LinearRenderOptions {
        dng_baseline_exposure: dng.baseline_exposure(),
        pre_applied_dng_baseline,
        dng_profile_tone_curve: dng.profile_tone_curve(),
        precomputed_automatic,
    };
    render_linear_with_exposure(
        linear,
        decoded.orientation(),
        settings,
        recipe,
        &options,
        cancelled,
    )
}

fn downsample_linear(
    linear: rawler_stage::LinearRgb,
    max_dimension: u32,
    cancelled: &AtomicBool,
) -> Result<rawler_stage::LinearRgb, String> {
    let src_w = linear.width() as usize;
    let src_h = linear.height() as usize;
    if src_w == 0 || src_h == 0 {
        return Ok(linear);
    }
    let scale = max_dimension as f64 / src_w.max(src_h) as f64;
    let dst_w = ((src_w as f64 * scale).round() as usize).max(1);
    let dst_h = ((src_h as f64 * scale).round() as usize).max(1);
    let src = linear.pixels();
    let mut out = vec![[0.0_f32; 3]; dst_w * dst_h];

    let process_row = |(dy, out_row): (usize, &mut [[f32; 3]])| -> Result<(), String> {
        if dy % 16 == 0 {
            check_cancelled(cancelled)?;
        }
        let y0 = dy * src_h / dst_h;
        let y1 = ((dy + 1) * src_h / dst_h).max(y0 + 1).min(src_h);
        for (dx, dst_px) in out_row.iter_mut().enumerate() {
            let x0 = dx * src_w / dst_w;
            let x1 = ((dx + 1) * src_w / dst_w).max(x0 + 1).min(src_w);
            let mut sum = [0.0_f32; 3];
            let mut count = 0_u32;
            for sy in y0..y1 {
                let row = sy * src_w;
                for sx in x0..x1 {
                    let px = src[row + sx];
                    sum[0] += px[0];
                    sum[1] += px[1];
                    sum[2] += px[2];
                    count += 1;
                }
            }
            let inv = 1.0 / count.max(1) as f32;
            *dst_px = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        }
        Ok(())
    };

    if src_w.saturating_mul(src_h) >= 65_536 {
        out.par_chunks_exact_mut(dst_w)
            .enumerate()
            .try_for_each(process_row)?;
    } else {
        out.chunks_exact_mut(dst_w)
            .enumerate()
            .try_for_each(process_row)?;
    }
    Ok(rawler_stage::LinearRgb::new(
        dst_w as u32,
        dst_h as u32,
        out,
    ))
}

#[derive(Default)]
struct LinearRenderOptions<'a> {
    dng_baseline_exposure: Option<f32>,
    /// Baseline EV already applied prior to `ProfileGainTableMap`, so it is
    /// reported in `AppliedPhotographicTransform` without being applied twice.
    pre_applied_dng_baseline: Option<f32>,
    dng_profile_tone_curve: Option<&'a crate::rendering::decoded::DngToneCurve>,
    precomputed_automatic: Option<f32>,
}

#[cfg(test)]
fn render_linear(
    linear: rawler_stage::LinearRgb,
    orientation: Option<image::metadata::Orientation>,
    settings: &PhotographicSettings,
    recipe: Option<&DevelopRecipe>,
    cancelled: &Arc<AtomicBool>,
) -> Result<(DynamicImage, AppliedPhotographicTransform), String> {
    render_linear_with_exposure(
        linear,
        orientation,
        settings,
        recipe,
        &LinearRenderOptions::default(),
        cancelled,
    )
}

fn render_linear_with_exposure(
    mut linear: rawler_stage::LinearRgb,
    orientation: Option<image::metadata::Orientation>,
    settings: &PhotographicSettings,
    recipe: Option<&DevelopRecipe>,
    options: &LinearRenderOptions<'_>,
    cancelled: &Arc<AtomicBool>,
) -> Result<(DynamicImage, AppliedPhotographicTransform), String> {
    let recipe_exposure = recipe.and_then(|recipe| recipe.exposure_ev).unwrap_or(0.0);
    let scene_baseline = if options.pre_applied_dng_baseline.is_some() {
        0.0
    } else if recipe.is_some() {
        options.dng_baseline_exposure.unwrap_or(0.75)
    } else {
        0.0
    };
    let reported_baseline = options.pre_applied_dng_baseline.unwrap_or(scene_baseline);
    let automatic = match (recipe, options.precomputed_automatic) {
        (None, Some(automatic)) => automatic,
        _ => {
            let width = linear.width();
            let height = linear.height();
            apply_recipe_scene_linear(
                linear.pixels_mut(),
                width,
                height,
                settings,
                recipe,
                scene_baseline,
                cancelled,
            )?
        }
    };
    let (width, height, pixels) = linear.into_parts();
    let mut adjusted = *settings;
    let tone = ColourToneOptions::default()
        .with_dng_profile_tone_curve(options.dng_profile_tone_curve)
        .with_parametric_curve(recipe.and_then(|recipe| recipe.parametric_curve));
    let (image, automatic_exposure_stops) = render_linear_rgb_with_exposure(
        width, height, pixels, &adjusted, automatic, tone, cancelled,
    )?;
    let mut image = DynamicImage::ImageRgb8(image);
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    adjusted.exposure_compensation_stops += recipe_exposure;
    adjusted.exposure_compensation_stops += reported_baseline;
    Ok((
        image,
        AppliedPhotographicTransform {
            settings: adjusted,
            automatic_exposure_stops,
            total_exposure_stops: automatic_exposure_stops
                + settings.exposure_compensation_stops
                + recipe_exposure
                + reported_baseline,
            output_encoding: OutputEncoding::Srgb,
            orientation_applied: orientation.map(|value| value.to_exif()),
        },
    ))
}

#[cfg(test)]
mod tests;
