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
    let recipe_exposure = recipe
        .and_then(|recipe| recipe.exposure_ev)
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
        .clamp(-5.0, 5.0);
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
        apply_tonal_controls(pixels, width, height, recipe, cancelled)?;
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
    apply_color_controls(pixels, recipe, cancelled)?;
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

fn finite_slider(value: Option<f32>) -> f32 {
    value
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(-100.0, 100.0)
        / 100.0
}

fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn estimate_upper_perceptual(pixels: &[[f32; 3]], cancelled: &AtomicBool) -> Result<f32, String> {
    const BINS: usize = 1024;
    let mut hist = [0_u32; BINS];
    let mut total = 0_u64;
    for (index, pixel) in pixels.iter().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let luma = (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).max(0.0);
        if !luma.is_finite() {
            continue;
        }
        let perc = (luma / (1.0 + luma)).powf(1.0 / 2.2).clamp(0.0, 1.0);
        let bin = ((perc * (BINS - 1) as f32).round() as usize).min(BINS - 1);
        hist[bin] += 1;
        total += 1;
    }
    if total == 0 {
        return Ok(0.85);
    }
    let target = (total as f64 * 0.99).ceil() as u64;
    let mut acc = 0_u64;
    for (bin, &count) in hist.iter().enumerate() {
        acc += count as u64;
        if acc >= target {
            return Ok((bin as f32 / (BINS - 1) as f32).clamp(0.28, 0.90));
        }
    }
    Ok(0.90)
}

fn apply_tonal_controls(
    pixels: &mut [[f32; 3]],
    width: u32,
    height: u32,
    recipe: &DevelopRecipe,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    if recipe.contrast.is_none()
        && recipe.highlights.is_none()
        && recipe.shadows.is_none()
        && recipe.whites.is_none()
        && recipe.blacks.is_none()
        && recipe.tone_curve.is_none()
        && recipe.tone_curve_red.is_none()
        && recipe.tone_curve_green.is_none()
        && recipe.tone_curve_blue.is_none()
    {
        return Ok(());
    }
    let contrast = finite_slider(recipe.contrast);
    let highlights = finite_slider(recipe.highlights);
    let shadows = finite_slider(recipe.shadows);
    let whites = finite_slider(recipe.whites);
    let blacks = finite_slider(recipe.blacks);

    // PV2012 edge-aware local base layer for Highlights and Shadows: evaluating
    // shadow/highlight recovery against a broad guided-filtered luminance base
    // lifts shaded subjects as a whole without flattening local facial contrast
    // or causing halos against bright backgrounds.
    let w = width as usize;
    let h = height as usize;
    let base_log = if (shadows != 0.0 || highlights != 0.0)
        && w > 1
        && h > 1
        && pixels.len() == w.saturating_mul(h)
    {
        let mut log_luma = Vec::with_capacity(pixels.len());
        for (index, pixel) in pixels.iter().enumerate() {
            if index % 16_384 == 0 {
                check_cancelled(cancelled)?;
            }
            let luma = (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).max(1e-4);
            log_luma.push(luma.log2());
        }
        Some(crate::rendering::filters::guided_smooth(
            &log_luma, w, h, 36.0, 0.35, cancelled,
        )?)
    } else {
        None
    };
    let p_hi_scene = if highlights > 0.0 || whites > 0.0 {
        estimate_upper_perceptual(pixels, cancelled)?
    } else {
        0.85
    };
    let hi_scale = 0.45 + 0.55 * (p_hi_scene / 0.85).clamp(0.30, 1.0);

    // Stage A + B1: PV2012 local Shadows & Highlights recovery followed by
    // Blacks endpoint mapping. Running these before measuring the post-stage
    // upper percentile ensures `Whites > 0` adapts cleanly to genuinely low-key
    // scenes without double-boosting shadow-lifted midtones or undoing negative
    // Highlights recovery on bright daylight photos.
    if shadows != 0.0 || highlights != 0.0 || blacks != 0.0 {
        for (index, pixel) in pixels.iter_mut().enumerate() {
            if index % 4096 == 0 {
                check_cancelled(cancelled)?;
            }
            let raw_luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            if !raw_luma.is_finite() || raw_luma <= 1e-6 {
                continue;
            }
            let normalized = raw_luma / (1.0 + raw_luma);
            let perceptual = normalized.powf(1.0 / 2.2);
            let local_perceptual = if let Some(base) = base_log.as_ref() {
                let ref_luma = 2.0_f32.powf(0.70 * base[index] + 0.30 * raw_luma.max(1e-4).log2());
                (ref_luma / (1.0 + ref_luma)).powf(1.0 / 2.2)
            } else {
                perceptual
            };
            // Cubic `(1 - p)^3` shadow falloff concentrates Shadows lift on
            // genuine shaded subjects without washing out midtones.
            let shadow_mask = (1.0 - local_perceptual).powi(3)
                * (0.40 + 0.60 * smoothstep(0.0, 0.12, local_perceptual));
            let highlight_mask = if highlights >= 0.0 {
                let hi_p = (local_perceptual / hi_scale).clamp(0.0, 1.0);
                ((hi_p - 0.15) / 0.85).clamp(0.0, 1.0).powi(2)
            } else {
                ((local_perceptual - 0.20) / 0.80).clamp(0.0, 1.0).powi(2)
            };
            let shadow_gain = if shadows >= 0.0 { 2.65 } else { 1.45 };
            let highlight_gain = if highlights >= 0.0 { 2.10 } else { 1.25 };
            let mut luma = raw_luma
                * 2.0_f32.powf(
                    shadows * shadow_mask * shadow_gain
                        + highlights * highlight_mask * highlight_gain,
                );
            if blacks < 0.0 {
                let p = (luma / (1.0 + luma)).powf(1.0 / 2.2);
                if p < 0.95 {
                    let p_out = (p - (-blacks) * 0.10 * (1.0 - p).powi(3)).max(0.0);
                    if p_out <= 1e-5 {
                        luma = 0.0;
                    } else {
                        let n_out = p_out.powf(2.2);
                        luma = n_out / (1.0 - n_out).max(1e-5);
                    }
                }
            } else if blacks > 0.0 {
                let p = (luma / (1.0 + luma)).powf(1.0 / 2.2);
                luma *= 2.0_f32.powf(blacks * (1.0 - p).powi(3) * 1.15);
            }
            let ratio = luma.max(0.0) / raw_luma;
            for channel in pixel.iter_mut() {
                *channel *= ratio;
            }
        }
    }

    let p_hi = if whites > 0.0 {
        estimate_upper_perceptual(pixels, cancelled)?.max(p_hi_scene)
    } else {
        0.85
    };
    let headroom = (0.90 - p_hi).max(0.0);
    let white_adapt = (headroom / 0.55).clamp(0.0, 1.0);

    // Stage B2 + C + Tone curves: image-adaptive Whites endpoint stretch,
    // Contrast around L*=50 pre-image (0.135), and RGB/master Tone Curves.
    let has_post_tonal = whites != 0.0 || contrast != 0.0;
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 4096 == 0 {
            check_cancelled(cancelled)?;
        }
        if has_post_tonal {
            let raw_luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            if raw_luma.is_finite() && raw_luma > 1e-6 {
                let mut luma = raw_luma;
                if whites > 0.0 {
                    let p_w = (luma / (1.0 + luma)).powf(1.0 / 2.2);
                    let eff_p = (p_w / p_hi).clamp(0.0, 1.15);
                    let white_mask =
                        p_w.powi(2) * (1.0 - white_adapt) + eff_p.powi(3) * white_adapt;
                    let white_gain = 1.65 + 2.00 * headroom;
                    luma *= 2.0_f32.powf(whites * white_mask * white_gain);
                } else if whites < 0.0 {
                    let p_w = (luma / (1.0 + luma)).powf(1.0 / 2.2);
                    luma *= 2.0_f32.powf(whites * p_w.powi(2) * 1.10);
                }
                if contrast != 0.0 {
                    let contrast_gamma = 2.0_f32.powf(contrast * 0.50);
                    luma = 0.135 * (luma / 0.135).max(1e-6).powf(contrast_gamma);
                }
                let ratio = luma.max(0.0) / raw_luma;
                for channel in pixel.iter_mut() {
                    *channel *= ratio;
                }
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

/// Applies Saturation and Vibrance in perceptual gamma space *after* Presence
/// (Dehaze/Texture/Clarity) so negative Saturation/Vibrance is never undone by
/// Dehaze and desaturation matches Lightroom's perceptual chroma scale.
fn apply_color_controls(
    pixels: &mut [[f32; 3]],
    recipe: &DevelopRecipe,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let saturation = finite_slider(recipe.saturation);
    let vibrance = finite_slider(recipe.vibrance);
    if saturation == 0.0 && vibrance == 0.0 {
        return Ok(());
    }
    let inv_gamma = 1.0 / 2.2;
    let sat_factor = (1.0 + saturation).max(0.0);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 4096 == 0 {
            check_cancelled(cancelled)?;
        }
        let perc = [
            pixel[0].max(0.0).powf(inv_gamma),
            pixel[1].max(0.0).powf(inv_gamma),
            pixel[2].max(0.0).powf(inv_gamma),
        ];
        let p_luma = 0.2126 * perc[0] + 0.7152 * perc[1] + 0.0722 * perc[2];
        let max_p = perc[0].max(perc[1]).max(perc[2]);
        let min_p = perc[0].min(perc[1]).min(perc[2]);
        let sat_ratio = if max_p > 1e-6 {
            ((max_p - min_p) / max_p).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let vib_factor = if vibrance >= 0.0 {
            1.0 + vibrance * 0.65 * (1.0 - sat_ratio)
        } else {
            (1.0 + vibrance * 0.85 * (1.0 - 0.5 * sat_ratio)).max(0.15)
        };
        let adaptive = sat_factor * vib_factor;
        for channel in 0..3 {
            let p_out = (p_luma + (perc[channel] - p_luma) * adaptive).max(0.0);
            pixel[channel] = p_out.powf(2.2);
        }
    }
    Ok(())
}

/// Evaluates an sRGB-encoded Lightroom `ToneCurvePV2012` curve on a
/// scene-linear value by mapping `[0, 1]` through perceptual gamma (`1/2.2` →
/// curve → `2.2`) while preserving highlight headroom above `1.0` smoothly.
fn eval_srgb_curve_linear(curve: &[[f32; 2]], linear: f32) -> f32 {
    let value = if linear.is_finite() {
        linear.max(0.0)
    } else {
        0.0
    };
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
