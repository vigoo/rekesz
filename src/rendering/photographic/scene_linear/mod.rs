use std::sync::atomic::AtomicBool;

use crate::catalog::DevelopRecipe;

use super::{PhotographicSettings, check_cancelled, exposure::exposure_multiplier};

pub(super) fn apply_recipe_scene_linear(
    pixels: &mut [[f32; 3]],
    width: u32,
    height: u32,
    settings: &PhotographicSettings,
    recipe: Option<&DevelopRecipe>,
    developed_baseline_stops: f32,
    cancelled: &AtomicBool,
) -> Result<f32, String> {
    // A catalog recipe represents an intentional developed rendering. Keep the
    // mandatory RAW development stages, but do not stack Rekesz's aesthetic auto
    // exposure on top of those authored controls.
    let automatic = if recipe.is_some() {
        1.0
    } else {
        exposure_multiplier(pixels, settings.auto_exposure, cancelled)?
    };
    let recipe_exposure = recipe.and_then(|recipe| recipe.exposure_ev).unwrap_or(0.0);
    let exposure = 2.0_f32.powf(recipe_exposure + developed_baseline_stops);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 4096 == 0 {
            check_cancelled(cancelled)?;
        }
        for channel in pixel.iter_mut() {
            *channel *= exposure;
        }
    }
    if let Some(recipe) = recipe {
        apply_tonal_controls(pixels, recipe, cancelled)?;
        apply_detail_controls(pixels, width, height, recipe, cancelled)?;
    }
    Ok(automatic)
}

fn apply_detail_controls(
    pixels: &mut [[f32; 3]],
    width: u32,
    height: u32,
    recipe: &DevelopRecipe,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    if let Some(detail) = recipe.detail {
        let radius = detail
            .sharpen_radius
            .round()
            .max(1.0 + detail.color_smoothness / 100.0)
            .clamp(1.0, 3.0) as u32;
        let low = blur(pixels, width, height, radius, cancelled)?;
        let luma_mix =
            detail.luminance_noise_reduction / 100.0 * (1.0 - detail.luminance_detail / 200.0);
        let color_mix =
            detail.color_noise_reduction / 100.0 * (0.5 + detail.color_smoothness / 200.0);
        let sharpen = detail.sharpening / 100.0 * (0.5 + detail.sharpen_detail / 100.0);
        let threshold = detail.edge_masking / 100.0 * 0.1;
        for (index, (pixel, low)) in pixels.iter_mut().zip(low).enumerate() {
            if index % 4096 == 0 {
                check_cancelled(cancelled)?;
            }
            let luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            let low_luma = 0.2126 * low[0] + 0.7152 * low[1] + 0.0722 * low[2];
            let output_luma = luma * (1.0 - luma_mix)
                + low_luma * luma_mix
                + (luma - low_luma) * detail.luminance_contrast / 100.0;
            let edge = (luma - low_luma).abs();
            let edge_mask = ((edge - threshold) / 0.1).clamp(0.0, 1.0);
            for channel in 0..3 {
                let chroma = pixel[channel] - luma;
                let low_chroma = low[channel] - low_luma;
                let output_chroma = chroma * (1.0 - color_mix)
                    + low_chroma * color_mix
                    + (chroma - low_chroma) * detail.color_detail / 400.0;
                pixel[channel] = output_luma
                    + output_chroma
                    + (pixel[channel] - low[channel]) * sharpen * edge_mask;
            }
        }
    }
    if recipe.texture.is_some() || recipe.dehaze.is_some() || recipe.clarity.is_some() {
        let scene_tone = |luma: f32| {
            let positive = luma.max(0.0);
            positive / (1.0 + positive)
        };
        if let Some(dehaze) = recipe.dehaze {
            crate::rendering::presence::apply_dehaze(
                pixels,
                width as usize,
                height as usize,
                dehaze,
                cancelled,
            )?;
        }
        if let Some(texture) = recipe.texture {
            crate::rendering::presence::apply_texture(
                pixels,
                width as usize,
                height as usize,
                texture,
                scene_tone,
                cancelled,
            )?;
        }
        if let Some(clarity) = recipe.clarity {
            crate::rendering::presence::apply_clarity(
                pixels,
                width as usize,
                height as usize,
                clarity,
                scene_tone,
                cancelled,
            )?;
        }
    }
    if let Some(monochrome) = recipe.monochrome {
        for (index, pixel) in pixels.iter_mut().enumerate() {
            if index % 4096 == 0 {
                check_cancelled(cancelled)?;
            }
            let r = pixel[0].max(0.0);
            let g = pixel[1].max(0.0);
            let b = pixel[2].max(0.0);
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let delta = max - min;
            let hue = if delta <= 1e-6 {
                0.0
            } else if max == r {
                60.0 * ((g - b) / delta).rem_euclid(6.0)
            } else if max == g {
                60.0 * ((b - r) / delta + 2.0)
            } else {
                60.0 * ((r - g) / delta + 4.0)
            };
            let sector = hue / 45.0;
            let left = sector.floor() as usize % 8;
            let blend = sector.fract();
            let mixer =
                monochrome.mixer[left] * (1.0 - blend) + monochrome.mixer[(left + 1) % 8] * blend;
            let gray =
                (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]) * (1.0 + mixer / 100.0);
            *pixel = [gray; 3];
        }
    }
    if let Some(controls) = recipe.parametric_curve {
        for (index, pixel) in pixels.iter_mut().enumerate() {
            if index % 4096 == 0 {
                check_cancelled(cancelled)?;
            }
            let luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            let normalized = luma / (1.0 + luma.max(0.0));
            let centers = [0.875_f32, 0.625, 0.375, 0.125];
            let weights =
                centers.map(|center| (-0.5 * ((normalized - center) / 0.25).powi(2)).exp());
            let total = weights.iter().sum::<f32>().max(1e-6);
            let stops = controls
                .iter()
                .zip(weights)
                .map(|(value, weight)| value / 100.0 * weight)
                .sum::<f32>()
                / total;
            let gain = 2.0_f32.powf(stops);
            for channel in pixel.iter_mut() {
                *channel *= gain;
            }
        }
    }
    Ok(())
}

fn blur(
    pixels: &[[f32; 3]],
    width: u32,
    height: u32,
    radius: u32,
    cancelled: &AtomicBool,
) -> Result<Vec<[f32; 3]>, String> {
    let w = width as usize;
    let h = height as usize;
    let r = radius as usize;
    if w == 0 || h == 0 || pixels.len() != w.saturating_mul(h) {
        return Ok(pixels.to_vec());
    }
    let mut output = vec![[0.0; 3]; pixels.len()];
    for channel in 0..3 {
        let plane: Vec<f32> = pixels.iter().map(|pixel| pixel[channel]).collect();
        let blurred = crate::rendering::filters::box_blur(&plane, w, h, r, cancelled)?;
        for (dst, value) in output.iter_mut().zip(blurred) {
            dst[channel] = value;
        }
    }
    Ok(output)
}

fn apply_tonal_controls(
    pixels: &mut [[f32; 3]],
    recipe: &DevelopRecipe,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    if recipe.contrast.is_none()
        && recipe.highlights.is_none()
        && recipe.shadows.is_none()
        && recipe.whites.is_none()
        && recipe.blacks.is_none()
        && recipe.saturation.is_none()
        && recipe.vibrance.is_none()
        && recipe.tone_curve.is_none()
        && recipe.tone_curve_red.is_none()
        && recipe.tone_curve_green.is_none()
        && recipe.tone_curve_blue.is_none()
    {
        return Ok(());
    }
    let contrast = recipe.contrast.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0;
    let highlights = recipe.highlights.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0;
    let shadows = recipe.shadows.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0;
    let whites = recipe.whites.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0;
    let blacks = recipe.blacks.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0;
    let saturation = recipe.saturation.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0;
    let vibrance = recipe.vibrance.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0;
    let has_tonal =
        contrast != 0.0 || highlights != 0.0 || shadows != 0.0 || whites != 0.0 || blacks != 0.0;
    let has_color = saturation != 0.0 || vibrance != 0.0;
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 4096 == 0 {
            check_cancelled(cancelled)?;
        }
        if has_tonal {
            let raw_luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            if raw_luma > 1e-6 {
                let normalized = raw_luma / (1.0 + raw_luma);
                let perceptual = normalized.powf(1.0 / 2.2);
                let shadow_mask = (1.0 - perceptual).powi(2);
                let highlight_mask = ((perceptual - 0.20) / 0.80).clamp(0.0, 1.0).powi(2);
                let black_mask = (1.0 - perceptual).powi(3);
                let white_mask = perceptual.powi(2);
                let mut luma = raw_luma
                    * 2.0_f32.powf(
                        shadows * shadow_mask * 1.45
                            + highlights * highlight_mask * 1.25
                            + blacks * black_mask * 1.10
                            + whites * white_mask * 1.10,
                    );
                let contrast_gamma = 2.0_f32.powf(contrast * 0.50);
                luma = 0.18 * (luma / 0.18).max(1e-6).powf(contrast_gamma);
                let ratio = luma.max(0.0) / raw_luma;
                for channel in pixel.iter_mut() {
                    *channel *= ratio;
                }
            }
        }
        if has_color {
            let luma = (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).max(0.0);
            let max_c = pixel[0].max(pixel[1]).max(pixel[2]).max(0.0);
            let min_c = pixel[0].min(pixel[1]).min(pixel[2]).max(0.0);
            let sat_ratio = if max_c > 1e-6 {
                ((max_c - min_c) / max_c).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let vib_factor = (1.0 + vibrance * 0.60 * (1.0 - sat_ratio)).max(0.20);
            let sat_factor = (1.0 + saturation).max(0.0);
            let adaptive = sat_factor * vib_factor;
            for channel in pixel.iter_mut() {
                *channel = (luma + (*channel - luma) * adaptive).max(0.0);
            }
        }
        if let Some(curve) = &recipe.tone_curve {
            let before = (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).max(0.0);
            if before > 1e-6 {
                let after = eval_srgb_curve_linear(curve, before);
                let ratio = after.max(0.0) / before;
                for channel in pixel.iter_mut() {
                    *channel *= ratio;
                }
            } else {
                let after = eval_srgb_curve_linear(curve, 0.0);
                *pixel = [after, after, after];
            }
        }
        for (channel, curve) in [
            recipe.tone_curve_red.as_ref(),
            recipe.tone_curve_green.as_ref(),
            recipe.tone_curve_blue.as_ref(),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(curve) = curve {
                pixel[channel] = eval_srgb_curve_linear(curve, pixel[channel]);
            }
        }
    }
    Ok(())
}

/// Evaluates an sRGB-encoded Lightroom `ToneCurvePV2012` curve on a
/// scene-linear value by mapping `[0, 1]` through perceptual gamma (`1/2.2` →
/// curve → `2.2`) while preserving highlight headroom above `1.0` smoothly.
fn eval_srgb_curve_linear(curve: &[[f32; 2]], linear: f32) -> f32 {
    let value = linear.max(0.0);
    if value <= 1.0 {
        let perceptual = value.powf(1.0 / 2.2);
        crate::rendering::develop::sample_curve(curve, perceptual)
            .clamp(0.0, 1.0)
            .powf(2.2)
    } else {
        let top = crate::rendering::develop::sample_curve(curve, 1.0)
            .clamp(0.0, 1.0)
            .powf(2.2);
        top + (value - 1.0)
    }
}

#[cfg(test)]
mod tests;
