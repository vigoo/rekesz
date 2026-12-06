use std::sync::atomic::AtomicBool;

use image::{Rgba, RgbaImage};

use super::{DevelopAction, log_detail::to_image_error};
use crate::{
    catalog::{DevelopRecipe, WhiteBalance, WhiteBalanceIncrement},
    rendering::develop::{actions, check, linear_to_srgb, luminance, sample_curve, srgb_to_linear},
};

pub(in crate::rendering::develop) struct Global<'a> {
    pub exposure_ev: Option<f32>,
    pub contrast: Option<f32>,
    pub highlights: Option<f32>,
    pub shadows: Option<f32>,
    pub whites: Option<f32>,
    pub blacks: Option<f32>,
    pub white_balance: Option<WhiteBalance>,
    pub white_balance_increment: Option<WhiteBalanceIncrement>,
    pub tone_curve: Option<&'a [[f32; 2]]>,
    pub tone_curve_red: Option<&'a [[f32; 2]]>,
    pub tone_curve_green: Option<&'a [[f32; 2]]>,
    pub tone_curve_blue: Option<&'a [[f32; 2]]>,
}

impl<'a> Global<'a> {
    pub fn from_recipe(recipe: &'a DevelopRecipe) -> Option<Self> {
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

pub(in crate::rendering::develop) struct Color {
    pub saturation: Option<f32>,
    pub vibrance: Option<f32>,
}

impl Color {
    pub fn from_recipe(recipe: &DevelopRecipe) -> Option<Self> {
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
        let exposure = 2.0_f32.powf(
            self.exposure_ev
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
                .clamp(-5.0, 5.0),
        );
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
        let p_hi_scene = if highlights > 0.0 || whites > 0.0 {
            estimate_upper_perceptual(&linear, cancelled)?
        } else {
            0.85
        };
        let hi_scale = 0.45 + 0.55 * (p_hi_scene / 0.85).clamp(0.30, 1.0);

        // Stage A + B1: PV2012 local Shadows & Highlights recovery followed by
        // Blacks endpoint mapping, matching the RAW scene-linear stage.
        if shadows != 0.0 || highlights != 0.0 || blacks != 0.0 {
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
                    ((local_perceptual - 0.20) / 0.80).clamp(0.0, 1.0).powi(2)
                };
                let shadow_gain = if shadows >= 0.0 { 2.25 } else { 1.45 };
                let highlight_gain = if highlights >= 0.0 { 1.50 } else { 1.25 };
                let mut luma = raw_luma
                    * 2.0_f32.powf(
                        shadows * shadow_mask * shadow_gain
                            + highlights * highlight_mask * highlight_gain,
                    );
                if blacks < 0.0 && luma < 1.0 {
                    let p = luma.max(0.0).powf(1.0 / 2.2);
                    let p_out = (p - (-blacks) * 0.10 * (1.0 - p).powi(3)).max(0.0);
                    luma = p_out.powf(2.2);
                } else if blacks > 0.0 {
                    let p = luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
                    luma *= 2.0_f32.powf(blacks * (1.0 - p).powi(3) * 1.15);
                }
                let ratio = luma.max(0.0) / raw_luma;
                for channel in rgb.iter_mut() {
                    *channel *= ratio;
                }
            }
        }

        let p_hi = if whites > 0.0 {
            estimate_upper_perceptual(&linear, cancelled)?.max(p_hi_scene)
        } else {
            0.85
        };
        let headroom = (0.90 - p_hi).max(0.0);
        let white_adapt = (headroom / 0.55).clamp(0.0, 1.0);
        let has_post_tonal = whites != 0.0 || contrast != 0.0;

        for (index, (pixel, mut rgb)) in image.pixels_mut().zip(linear).enumerate() {
            if index % 16_384 == 0 {
                check(cancelled)?;
            }
            let alpha = pixel[3];
            if has_post_tonal {
                let raw_luma = luminance(rgb);
                if raw_luma.is_finite() && raw_luma > 1e-6 {
                    let mut luma = raw_luma;
                    if whites > 0.0 {
                        let p_w = luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
                        let eff_p = (p_w / p_hi).clamp(0.0, 1.15);
                        let white_mask =
                            p_w.powi(2) * (1.0 - white_adapt) + eff_p.powi(3) * white_adapt;
                        let white_gain = 1.25 + 1.50 * headroom;
                        luma *= 2.0_f32.powf(whites * white_mask * white_gain);
                    } else if whites < 0.0 {
                        let p_w = luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
                        luma *= 2.0_f32.powf(whites * p_w.powi(2) * 1.10);
                    }
                    if contrast != 0.0 {
                        let contrast_gamma = 2.0_f32.powf(contrast * 0.50);
                        luma = 0.18 * (luma / 0.18).max(1e-6).powf(contrast_gamma);
                    }
                    let ratio = luma.max(0.0) / raw_luma;
                    for channel in &mut rgb {
                        *channel *= ratio;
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

fn estimate_upper_perceptual(
    linear: &[[f32; 3]],
    cancelled: &AtomicBool,
) -> image::ImageResult<f32> {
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
    let r = 2.0_f32.powf(temperature * 2.75 + tint * 0.22);
    let g = 2.0_f32.powf(-tint * 0.45);
    let b = 2.0_f32.powf(-temperature * 2.75 + tint * 0.22);
    let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(1e-6);
    [r / luma, g / luma, b / luma]
}
