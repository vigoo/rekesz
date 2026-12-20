use std::sync::atomic::AtomicBool;

use image::{Rgba, RgbaImage};

use super::{DevelopAction, log_detail::to_image_error};
use crate::{
    catalog::{DevelopRecipe, WhiteBalance, WhiteBalanceIncrement},
    rendering::develop::{actions, check, linear_to_srgb, luminance, sample_curve, srgb_to_linear},
};

pub(crate) struct Global<'a> {
    exposure_ev: Option<f32>,
    contrast: Option<f32>,
    highlights: Option<f32>,
    shadows: Option<f32>,
    whites: Option<f32>,
    blacks: Option<f32>,
    white_balance: Option<WhiteBalance>,
    white_balance_increment: Option<WhiteBalanceIncrement>,
    tone_curve: Option<&'a [[f32; 2]]>,
    tone_curve_red: Option<&'a [[f32; 2]]>,
    tone_curve_green: Option<&'a [[f32; 2]]>,
    tone_curve_blue: Option<&'a [[f32; 2]]>,
}

impl<'a> Global<'a> {
    pub(crate) fn from_recipe(recipe: &'a DevelopRecipe) -> Option<Self> {
        let action = Self {
            exposure_ev: recipe.exposure_ev,
            contrast: recipe.contrast,
            highlights: recipe.highlights,
            shadows: recipe.shadows,
            whites: recipe.whites,
            blacks: recipe.blacks,
            white_balance: recipe.white_balance,
            white_balance_increment: recipe.white_balance_increment,
            tone_curve: recipe.tone_curve.as_deref(),
            tone_curve_red: recipe.tone_curve_red.as_deref(),
            tone_curve_green: recipe.tone_curve_green.as_deref(),
            tone_curve_blue: recipe.tone_curve_blue.as_deref(),
        };
        (action.action_mask() != 0).then_some(action)
    }
}

pub(crate) struct Color {
    saturation: Option<f32>,
    vibrance: Option<f32>,
}

impl Color {
    pub(crate) fn from_recipe(recipe: &DevelopRecipe) -> Option<Self> {
        if recipe.saturation.is_some() || recipe.vibrance.is_some() {
            Some(Self {
                saturation: recipe.saturation,
                vibrance: recipe.vibrance,
            })
        } else {
            None
        }
    }
}

fn finite_slider(value: Option<f32>) -> f32 {
    value
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(-100.0, 100.0)
        / 100.0
}

impl DevelopAction for Color {
    fn action_mask(&self) -> u64 {
        actions::COLOR
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        check(cancelled)?;
        let saturation = finite_slider(self.saturation);
        let vibrance = finite_slider(self.vibrance);
        if saturation == 0.0 && vibrance == 0.0 {
            return Ok(());
        }
        let inv_gamma = 1.0 / 2.2;
        let sat_factor = (1.0 + saturation).max(0.0);
        for (row, pixels) in image.rows_mut().enumerate() {
            if row % 16 == 0 {
                check(cancelled)?;
            }
            for pixel in pixels {
                let alpha = pixel[3];
                let perc = [
                    srgb_to_linear(pixel[0]).max(0.0).powf(inv_gamma),
                    srgb_to_linear(pixel[1]).max(0.0).powf(inv_gamma),
                    srgb_to_linear(pixel[2]).max(0.0).powf(inv_gamma),
                ];
                let p_luma = luminance(perc);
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
                let out = [
                    (p_luma + (perc[0] - p_luma) * adaptive).max(0.0).powf(2.2),
                    (p_luma + (perc[1] - p_luma) * adaptive).max(0.0).powf(2.2),
                    (p_luma + (perc[2] - p_luma) * adaptive).max(0.0).powf(2.2),
                ];
                *pixel = Rgba([
                    linear_to_srgb(out[0]),
                    linear_to_srgb(out[1]),
                    linear_to_srgb(out[2]),
                    alpha,
                ]);
            }
        }
        Ok(())
    }
}

fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl DevelopAction for Global<'_> {
    fn action_mask(&self) -> u64 {
        let mut mask = 0;
        if self.exposure_ev.is_some() {
            mask |= actions::EXPOSURE;
        }
        if self.contrast.is_some()
            || self.highlights.is_some()
            || self.shadows.is_some()
            || self.whites.is_some()
            || self.blacks.is_some()
        {
            mask |= actions::BASIC_TONE;
        }
        if self.white_balance.is_some() || self.white_balance_increment.is_some() {
            mask |= actions::WHITE_BALANCE;
        }
        if self.tone_curve.is_some()
            || self.tone_curve_red.is_some()
            || self.tone_curve_green.is_some()
            || self.tone_curve_blue.is_some()
        {
            mask |= actions::TONE_CURVE;
        }
        mask
    }

    fn fidelity_mask(&self) -> u64 {
        if self.action_mask() & (actions::BASIC_TONE | actions::WHITE_BALANCE) != 0 {
            super::warnings::APPROXIMATED
        } else {
            0
        }
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        check(cancelled)?;
        let exposure_ev = self
            .exposure_ev
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(-5.0, 5.0);
        let exposure = 2.0_f32.powf(exposure_ev);
        let contrast = finite_slider(self.contrast);
        let highlights = finite_slider(self.highlights);
        let shadows = finite_slider(self.shadows);
        let whites = finite_slider(self.whites);
        let blacks = finite_slider(self.blacks);
        let wb = self.white_balance.map(absolute_white_balance);
        let wb_increment = self.white_balance_increment.map(incremental_white_balance);

        let w = image.width() as usize;
        let h = image.height() as usize;
        let pixel_count = w.saturating_mul(h);
        if pixel_count == 0 {
            return Ok(());
        }
        let mut linear = Vec::with_capacity(pixel_count);
        for (index, pixel) in image.pixels().enumerate() {
            if index % 16_384 == 0 {
                check(cancelled)?;
            }
            let mut rgb = [
                srgb_to_linear(pixel[0]),
                srgb_to_linear(pixel[1]),
                srgb_to_linear(pixel[2]),
            ];
            for balance in [wb, wb_increment].into_iter().flatten() {
                for channel in 0..3 {
                    rgb[channel] *= balance[channel];
                }
            }
            for channel in &mut rgb {
                *channel *= exposure;
            }
            linear.push(rgb);
        }

        let need_local = (shadows != 0.0 || highlights != 0.0) && w > 1 && h > 1;
        let base_log = if need_local {
            let mut log_luma = Vec::with_capacity(pixel_count);
            for (index, rgb) in linear.iter().enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                log_luma.push(luminance(*rgb).max(1e-4).log2());
            }
            Some(
                crate::rendering::filters::guided_smooth(&log_luma, w, h, 36.0, 0.35, cancelled)
                    .map_err(to_image_error)?,
            )
        } else {
            None
        };
        let (p_lo_scene, p_hi_scene) = if highlights > 0.0 || blacks < 0.0 {
            estimate_perceptual_percentiles(&linear, cancelled)?
        } else {
            (0.04, 0.85)
        };
        let hi_scale = 0.45 + 0.55 * (p_hi_scene / 0.85).clamp(0.30, 1.0);

        // Stage A: PV2012 local Shadows & Highlights recovery.
        if shadows != 0.0 || highlights != 0.0 {
            for (index, rgb) in linear.iter_mut().enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                let raw_luma = luminance(*rgb);
                if !raw_luma.is_finite() || raw_luma <= 1e-6 {
                    continue;
                }
                let perceptual = raw_luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
                let local_perceptual = if let Some(base) = base_log.as_ref() {
                    let ref_luma =
                        2.0_f32.powf(0.70 * base[index] + 0.30 * raw_luma.max(1e-4).log2());
                    ref_luma.clamp(0.0, 1.0).powf(1.0 / 2.2)
                } else {
                    perceptual
                };
                let shadow_mask = (1.0 - local_perceptual).powi(3)
                    * (0.40 + 0.60 * smoothstep(0.0, 0.12, local_perceptual));
                let highlight_mask = if highlights >= 0.0 {
                    let hi_p = (local_perceptual / hi_scale).clamp(0.0, 1.0);
                    ((hi_p - 0.15) / 0.85).clamp(0.0, 1.0).powi(2)
                } else {
                    ((local_perceptual - 0.28) / 0.72).clamp(0.0, 1.0).powi(2)
                };
                let shadow_gain = if shadows >= 0.0 { 2.25 } else { 1.45 };
                let highlight_gain = if highlights >= 0.0 { 1.50 } else { 0.88 };
                let gain = 2.0_f32.powf(
                    shadows * shadow_mask * shadow_gain
                        + highlights * highlight_mask * highlight_gain,
                );
                for channel in rgb.iter_mut() {
                    *channel *= gain;
                }
            }
        }

        // Stage B1: PV2012 Blacks endpoint mapping (adaptive + RGB-coupled).
        if blacks != 0.0 {
            let p_lo = if blacks < 0.0 {
                if shadows != 0.0 || highlights != 0.0 {
                    estimate_perceptual_percentiles(&linear, cancelled)?
                        .0
                        .min(p_lo_scene)
                } else {
                    p_lo_scene
                }
            } else {
                0.04
            };
            let floor_excess = (p_lo - 0.085).max(0.0);
            let base_scale = (-blacks) * 0.115;
            let haze_scale = (-blacks) * (1.75 * floor_excess);
            for (index, rgb) in linear.iter_mut().enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                let raw_luma = luminance(*rgb);
                if !raw_luma.is_finite() || raw_luma <= 1e-6 {
                    continue;
                }
                if blacks < 0.0 {
                    let luma_out =
                        shift_black_point_display_linear(raw_luma, base_scale, haze_scale);
                    let ratio = luma_out / raw_luma;
                    for channel in rgb.iter_mut() {
                        let per_ch =
                            shift_black_point_display_linear(*channel, base_scale, haze_scale);
                        let luma_scaled = (*channel * ratio).max(0.0);
                        *channel = (0.75 * per_ch + 0.25 * luma_scaled).max(0.0);
                    }
                } else {
                    let p = raw_luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
                    let gain = 2.0_f32.powf(blacks * (1.0 - p).powi(4) * 0.75);
                    for channel in rgb.iter_mut() {
                        *channel *= gain;
                    }
                }
            }
        }

        // Stage B2: luminance-invariant RGB-coupled Contrast before Whites so
        // Whites sees the true post-Contrast highlight ceiling, with monotonic
        // endpoint tapering for negative Contrast.
        if contrast != 0.0 {
            let pos_contrast_gamma = 2.0_f32.powf(contrast * 0.50);
            const PIVOT: f32 = 0.18;
            const PIVOT_P: f32 = 0.458_66; // 0.18^(1 / 2.2)
            for (index, rgb) in linear.iter_mut().enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                let luma_in = luminance(*rgb);
                if !luma_in.is_finite() || luma_in <= 1e-6 {
                    continue;
                }
                let contrast_gamma = if contrast > 0.0 {
                    pos_contrast_gamma
                } else {
                    let p_c = luma_in.clamp(0.0, 1.0).powf(1.0 / 2.2);
                    let dist = ((p_c - PIVOT_P).abs() / (1.0 - PIVOT_P)).clamp(0.0, 1.0);
                    let taper = (1.0 - dist * dist).powi(2).clamp(0.15, 1.0);
                    2.0_f32.powf(contrast * 0.38 * taper)
                };
                let luma_target = PIVOT * (luma_in / PIVOT).max(1e-6).powf(contrast_gamma);
                if luma_target.is_finite() {
                    let ratio = luma_target / luma_in;
                    let mut blended = [0.0_f32; 3];
                    for c in 0..3 {
                        let per_ch = if rgb[c] > 1e-6 {
                            PIVOT * (rgb[c] / PIVOT).powf(contrast_gamma)
                        } else {
                            0.0
                        };
                        let luma_scaled = (rgb[c] * ratio).max(0.0);
                        blended[c] = (0.85 * per_ch + 0.15 * luma_scaled).max(0.0);
                    }
                    let blended_luma = luminance(blended);
                    if blended_luma > 1e-6 {
                        let norm = luma_target / blended_luma;
                        for c in 0..3 {
                            rgb[c] = blended[c] * norm;
                        }
                    } else {
                        *rgb = [0.0; 3];
                    }
                }
            }
        }

        let p_hi = if whites > 0.0 {
            estimate_perceptual_percentiles(&linear, cancelled)?
                .1
                .max(0.25)
        } else {
            0.85
        };
        let headroom = (0.90 - p_hi).max(0.0);
        let white_adapt = (headroom / 0.55).clamp(0.0, 1.0);
        // Display-linear JPEGs/HEICs lack a filmic tone mapper; when positive
        // Exposure, Highlights, or Whites push highlights toward 1.0, apply a
        // smooth C1 highlight roll-off shoulder like Lightroom PV2012 instead
        // of hard-clipping bright skin, walls, and skies.
        let highlight_push =
            (exposure_ev.max(0.0) + whites.max(0.0) * 0.55 + highlights.max(0.0) * 0.45)
                .clamp(0.0, 1.5);
        let shoulder = if highlight_push > 0.01 {
            Some((0.94 - 0.34 * highlight_push.clamp(0.0, 1.0)).clamp(0.58, 0.94))
        } else {
            None
        };

        for (index, (pixel, mut rgb)) in image.pixels_mut().zip(linear).enumerate() {
            if index % 16_384 == 0 {
                check(cancelled)?;
            }
            let alpha = pixel[3];
            if whites != 0.0 {
                let raw_luma = luminance(rgb);
                if raw_luma.is_finite() && raw_luma > 1e-6 {
                    if whites > 0.0 {
                        let p_w = raw_luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
                        let eff_p = (p_w / p_hi).clamp(0.0, 1.15);
                        let white_mask =
                            p_w.powf(1.65) * (1.0 - white_adapt) + eff_p.powi(2) * white_adapt;
                        let white_gain = 1.35 + 1.65 * headroom;
                        let gain = 2.0_f32.powf(whites * white_mask * white_gain);
                        for channel in &mut rgb {
                            *channel *= gain;
                        }
                    } else {
                        let p_w = raw_luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
                        let gain = 2.0_f32.powf(whites * p_w.powi(2) * 0.90);
                        for channel in &mut rgb {
                            *channel *= gain;
                        }
                    }
                }
            }
            if let Some(curve) = self.tone_curve {
                let before = luminance(rgb).max(0.0);
                if before > 1e-6 {
                    let after = eval_srgb_curve_linear(curve, before);
                    let ratio = after.max(0.0) / before;
                    for channel in &mut rgb {
                        *channel *= ratio;
                    }
                } else {
                    let after = eval_srgb_curve_linear(curve, 0.0);
                    rgb = [after, after, after];
                }
            }
            for (channel, curve) in [
                self.tone_curve_red,
                self.tone_curve_green,
                self.tone_curve_blue,
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(curve) = curve {
                    rgb[channel] = eval_srgb_curve_linear(curve, rgb[channel]);
                }
            }
            if let Some(shoulder) = shoulder {
                rgb = soft_highlight_shoulder(rgb, shoulder);
            }
            *pixel = Rgba([
                linear_to_srgb(rgb[0]),
                linear_to_srgb(rgb[1]),
                linear_to_srgb(rgb[2]),
                alpha,
            ]);
        }
        Ok(())
    }
}

fn estimate_perceptual_percentiles(
    linear: &[[f32; 3]],
    cancelled: &AtomicBool,
) -> image::ImageResult<(f32, f32)> {
    const BINS: usize = 1024;
    let mut hist = [0_u32; BINS];
    let mut total = 0_u64;
    for (index, rgb) in linear.iter().enumerate() {
        if index % 16_384 == 0 {
            check(cancelled)?;
        }
        let luma = luminance(*rgb).max(0.0);
        if !luma.is_finite() {
            continue;
        }
        let perc = luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
        let bin = ((perc * (BINS - 1) as f32).round() as usize).min(BINS - 1);
        hist[bin] += 1;
        total += 1;
    }
    if total == 0 {
        return Ok((0.04, 0.85));
    }
    let lo_target = (total as f64 * 0.01).ceil() as u64;
    let hi_target = (total as f64 * 0.99).ceil() as u64;
    let mut acc = 0_u64;
    let mut p_lo = 0.04_f32;
    let mut found_lo = false;
    let mut p_hi = 0.90_f32;
    for (bin, &count) in hist.iter().enumerate() {
        acc += count as u64;
        if !found_lo && acc >= lo_target {
            p_lo = (bin as f32 / (BINS - 1) as f32).clamp(0.02, 0.40);
            found_lo = true;
        }
        if acc >= hi_target {
            p_hi = (bin as f32 / (BINS - 1) as f32).clamp(0.28, 0.90);
            break;
        }
    }
    Ok((p_lo, p_hi))
}

#[inline]
fn shift_black_point_display_linear(value: f32, base_scale: f32, haze_scale: f32) -> f32 {
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    if value >= 1.0 {
        return value;
    }
    let p = value.powf(1.0 / 2.2);
    let one_minus_p = 1.0 - p;
    let shift = base_scale * one_minus_p.powi(4) + haze_scale * one_minus_p.powi(2);
    (p - shift).max(0.0).powf(2.2)
}

#[inline]
fn soft_highlight_shoulder(rgb: [f32; 3], shoulder: f32) -> [f32; 3] {
    let peak = rgb[0].max(rgb[1]).max(rgb[2]);
    if !peak.is_finite() || peak <= shoulder {
        return rgb;
    }
    let span = (1.0 - shoulder).max(0.05);
    let compress = |v: f32| {
        if !v.is_finite() || v <= shoulder {
            v
        } else {
            let d = v - shoulder;
            shoulder + span * (d / (d + span))
        }
    };
    let peak_out = compress(peak);
    let ratio = peak_out / peak;
    [
        0.65 * (rgb[0] * ratio) + 0.35 * compress(rgb[0]),
        0.65 * (rgb[1] * ratio) + 0.35 * compress(rgb[1]),
        0.65 * (rgb[2] * ratio) + 0.35 * compress(rgb[2]),
    ]
}

fn eval_srgb_curve_linear(curve: &[[f32; 2]], linear: f32) -> f32 {
    let value = if linear.is_finite() {
        linear.max(0.0)
    } else {
        0.0
    };
    if value <= 1.0 {
        let perceptual = value.powf(1.0 / 2.2);
        sample_curve(curve, perceptual).clamp(0.0, 1.0).powf(2.2)
    } else {
        let top = sample_curve(curve, 1.0).clamp(0.0, 1.0).powf(2.2);
        top + (value - 1.0)
    }
}

fn absolute_white_balance(wb: WhiteBalance) -> [f32; 3] {
    if !wb.temperature.is_finite() || !wb.tint.is_finite() {
        return [1.0, 1.0, 1.0];
    }
    let temperature =
        ((wb.temperature.clamp(2_000.0, 50_000.0) - 6_500.0) / 43_500.0).clamp(-1.0, 1.0);
    let tint = (wb.tint.clamp(-150.0, 150.0) / 150.0).clamp(-1.0, 1.0);
    [
        1.0 + temperature * 0.45 + tint * 0.08,
        1.0 - tint * 0.12,
        1.0 - temperature * 0.45 + tint * 0.08,
    ]
}

fn incremental_white_balance(wb: WhiteBalanceIncrement) -> [f32; 3] {
    if !wb.temperature.is_finite() || !wb.tint.is_finite() {
        return [1.0, 1.0, 1.0];
    }
    let temperature = (wb.temperature / 100.0).clamp(-1.0, 1.0);
    let tint = (wb.tint / 100.0).clamp(-1.0, 1.0);
    let r = 2.0_f32.powf(temperature * 2.20 + tint * 0.45);
    let g = 2.0_f32.powf(-tint * 0.95);
    let b = 2.0_f32.powf(-temperature * 2.20 + tint * 0.45);
    let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(1e-6);
    [r / luma, g / luma, b / luma]
}
