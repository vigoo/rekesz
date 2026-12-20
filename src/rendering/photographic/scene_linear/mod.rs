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
    // Lightroom Classic strips unmodified default RAW detail settings
    // (Sharpness=25/40, Radius=1.0, Detail=25) to `detail: None` on import so
    // untouched photos remain `recipe.is_empty()`. Deliberate `Sharpness=0`
    // survives as `Some(DetailRecipe { sharpening: 0.0, .. })`. Apply gentle
    // LRC-equivalent default RAW capture sharpening when `detail` is omitted.
    let detail = recipe
        .detail
        .unwrap_or_else(|| crate::catalog::DetailRecipe {
            sharpening: 30.0,
            sharpen_radius: 1.0,
            sharpen_detail: 25.0,
            ..crate::catalog::DetailRecipe::default()
        });
    {
        let w = width as usize;
        let h = height as usize;
        if w > 1 && h > 1 && pixels.len() == w.saturating_mul(h) {
            let nr = crate::rendering::develop::DetailNoiseParams::from_recipe(detail);
            let has_color = nr.has_color_nr();

            // Edge-preserving guided-filter denoising in perceptual tone space:
            // operating on `(v / (1 + v))^(1/2.2)` denoises dark high-ISO shadow
            // grain uniformly with midtones while preserving crisp edges.
            if nr.has_noise_reduction() {
                let inv_gamma = 1.0 / 2.2;
                let mut p_luma = Vec::with_capacity(pixels.len());
                let mut p_r = if has_color {
                    Vec::with_capacity(pixels.len())
                } else {
                    Vec::new()
                };
                let mut p_g = if has_color {
                    Vec::with_capacity(pixels.len())
                } else {
                    Vec::new()
                };
                let mut p_b = if has_color {
                    Vec::with_capacity(pixels.len())
                } else {
                    Vec::new()
                };
                for (index, pixel) in pixels.iter().enumerate() {
                    if index % 16_384 == 0 {
                        check_cancelled(cancelled)?;
                    }
                    let r = if pixel[0].is_finite() {
                        pixel[0].clamp(0.0, 8.0)
                    } else {
                        0.0
                    };
                    let g = if pixel[1].is_finite() {
                        pixel[1].clamp(0.0, 8.0)
                    } else {
                        0.0
                    };
                    let b = if pixel[2].is_finite() {
                        pixel[2].clamp(0.0, 8.0)
                    } else {
                        0.0
                    };
                    let lum = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(0.0);
                    let pl = (lum / (1.0 + lum)).powf(inv_gamma);
                    p_luma.push(pl);
                    if has_color {
                        p_r.push((r / (1.0 + r)).powf(inv_gamma) - pl);
                        p_g.push((g / (1.0 + g)).powf(inv_gamma) - pl);
                        p_b.push((b / (1.0 + b)).powf(inv_gamma) - pl);
                    }
                }

                // Blend each guided-filter plane in-place and immediately drop
                // the temporary smoothed buffer to bound peak scratch memory.
                if let Some(spec) = nr.luma_spec() {
                    let smooth = crate::rendering::filters::guided_smooth(
                        &p_luma,
                        w,
                        h,
                        spec.radius(),
                        spec.eps(),
                        cancelled,
                    )?;
                    let mix = spec.mix();
                    for (index, (pl, sl)) in p_luma.iter_mut().zip(smooth).enumerate() {
                        if index % 16_384 == 0 {
                            check_cancelled(cancelled)?;
                        }
                        *pl = (*pl * (1.0 - mix) + sl * mix).clamp(0.0, 0.95);
                    }
                }

                if let Some(spec) = nr.color_spec() {
                    let mix = spec.mix();
                    for plane in [&mut p_r, &mut p_g, &mut p_b] {
                        let smooth = crate::rendering::filters::guided_smooth(
                            plane,
                            w,
                            h,
                            spec.radius(),
                            spec.eps(),
                            cancelled,
                        )?;
                        for (index, (ch, sc)) in plane.iter_mut().zip(smooth).enumerate() {
                            if index % 16_384 == 0 {
                                check_cancelled(cancelled)?;
                            }
                            *ch = *ch * (1.0 - mix) + sc * mix;
                        }
                    }
                }

                for (index, pixel) in pixels.iter_mut().enumerate() {
                    if index % 16_384 == 0 {
                        check_cancelled(cancelled)?;
                    }
                    if !pixel[0].is_finite() || !pixel[1].is_finite() || !pixel[2].is_finite() {
                        continue;
                    }
                    let peak = pixel[0].max(pixel[1]).max(pixel[2]).max(0.0);
                    // Smooth pixel-level fade across HDR highlights [2.0, 4.0]
                    // avoids per-channel discontinuities and prevents the
                    // `n / (1 - n)` inverse from blowing up near bright speculars.
                    let hdr_fade = 1.0 - smoothstep(2.0, 4.0, peak);
                    if hdr_fade <= 1e-5 {
                        continue;
                    }
                    let pl_out = p_luma[index];
                    let max_rec = (peak * 1.5).clamp(0.5, 6.0);
                    if has_color {
                        for (channel, delta) in
                            pixel.iter_mut().zip([p_r[index], p_g[index], p_b[index]])
                        {
                            let orig = channel.max(0.0);
                            let pc = (pl_out + delta).clamp(0.0, 0.94);
                            let nc = pc.powf(2.2);
                            let rec = (nc / (1.0 - nc).max(1e-4)).min(max_rec);
                            *channel = (orig * (1.0 - hdr_fade) + rec * hdr_fade).max(0.0);
                        }
                    } else if nr.luma_nr() > 0.0 {
                        let lum_in =
                            (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).max(0.0);
                        let n_out = pl_out.clamp(0.0, 0.94).powf(2.2);
                        let lum_out = (n_out / (1.0 - n_out).max(1e-4)).min(max_rec);
                        if lum_in > 1e-6 {
                            let ratio = (lum_out / lum_in).clamp(0.0, 4.0);
                            for channel in pixel.iter_mut() {
                                let orig = channel.max(0.0);
                                let rec = (orig * ratio).min(max_rec);
                                *channel = (orig * (1.0 - hdr_fade) + rec * hdr_fade).max(0.0);
                            }
                        } else if lum_out > 1e-6 {
                            let fill = lum_out * hdr_fade;
                            *pixel = [fill, fill, fill];
                        }
                    }
                }
            }

            // Resolution-scaled perceptual luminance sharpening after denoising,
            // attenuated under heavy luminance NR and faded smoothly across HDR
            // highlights [2.0, 4.0] so speculars never halo or explode.
            let sharpening = if detail.sharpening.is_finite() {
                detail.sharpening.clamp(0.0, 150.0)
            } else {
                0.0
            };
            if sharpening > 0.0 {
                let base_radius = if detail.sharpen_radius.is_finite() {
                    detail.sharpen_radius.clamp(0.5, 3.0)
                } else {
                    1.0
                };
                let sharpen_detail = if detail.sharpen_detail.is_finite() {
                    detail.sharpen_detail.clamp(0.0, 100.0)
                } else {
                    25.0
                };
                let edge_masking = if detail.edge_masking.is_finite() {
                    detail.edge_masking.clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let radius = crate::rendering::filters::scaled_radius(base_radius, w, h)
                    .max(base_radius.round().clamp(1.0, 3.0) as usize);
                let inv_gamma = 1.0 / 2.2;
                let mut p_luma_plane = Vec::with_capacity(pixels.len());
                for (index, p) in pixels.iter().enumerate() {
                    if index % 16_384 == 0 {
                        check_cancelled(cancelled)?;
                    }
                    let lum = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                    let safe_lum = if lum.is_finite() {
                        lum.clamp(0.0, 8.0)
                    } else {
                        0.0
                    };
                    p_luma_plane.push((safe_lum / (1.0 + safe_lum)).powf(inv_gamma));
                }
                let low_p =
                    crate::rendering::filters::box_blur(&p_luma_plane, w, h, radius, cancelled)?;
                let nr_damp = 1.0 - 0.40 * nr.luma_nr();
                let sharpen =
                    (sharpening / 100.0) * (0.55 + sharpen_detail / 200.0) * nr_damp * 0.90;
                let threshold = (edge_masking / 100.0) * 0.12;
                for (index, ((pixel, &p_in), low)) in
                    pixels.iter_mut().zip(&p_luma_plane).zip(low_p).enumerate()
                {
                    if index % 16_384 == 0 {
                        check_cancelled(cancelled)?;
                    }
                    if !pixel[0].is_finite() || !pixel[1].is_finite() || !pixel[2].is_finite() {
                        continue;
                    }
                    let luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
                    if luma <= 1e-6 || !low.is_finite() {
                        continue;
                    }
                    let peak = pixel[0].max(pixel[1]).max(pixel[2]).max(0.0);
                    let hdr_fade = 1.0 - smoothstep(2.0, 4.0, peak);
                    if hdr_fade <= 1e-5 {
                        continue;
                    }
                    let diff = p_in - low;
                    let abs_diff = diff.abs();
                    let edge_mask = if edge_masking > 0.0 {
                        ((abs_diff - threshold) / 0.04).clamp(0.0, 1.0)
                    } else {
                        // Tiny noise gate so flat skies do not amplify sensor grain.
                        smoothstep(0.002, 0.008, abs_diff)
                    };
                    let delta_p = (diff * sharpen * edge_mask * hdr_fade).clamp(-0.18, 0.18);
                    if delta_p.abs() <= 1e-6 {
                        continue;
                    }
                    let p_out = (p_in + delta_p).clamp(0.0, 0.95);
                    let n_out = p_out.powf(2.2);
                    let luma_out = n_out / (1.0 - n_out).max(1e-4);
                    let ratio = (luma_out / luma).clamp(0.35, 2.5);
                    for channel in pixel.iter_mut() {
                        *channel *= ratio;
                    }
                }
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
    Ok(())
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

fn estimate_perceptual_percentiles(
    pixels: &[[f32; 3]],
    cancelled: &AtomicBool,
) -> Result<(f32, f32), String> {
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
fn shift_black_point_scene_linear(value: f32, base_scale: f32, haze_scale: f32) -> f32 {
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    let p = (value / (1.0 + value)).powf(1.0 / 2.2);
    if p >= 0.95 {
        return value;
    }
    let one_minus_p = 1.0 - p;
    let shift = base_scale * one_minus_p.powi(3) + haze_scale * one_minus_p.powi(2);
    let p_out = (p - shift).max(0.0);
    if p_out <= 1e-5 {
        0.0
    } else {
        let n_out = p_out.powf(2.2);
        n_out / (1.0 - n_out).max(1e-5)
    }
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
    let (p_lo_scene, p_hi_scene) = if highlights > 0.0 || blacks < 0.0 {
        estimate_perceptual_percentiles(pixels, cancelled)?
    } else {
        (0.04, 0.85)
    };
    let hi_scale = 0.45 + 0.55 * (p_hi_scene / 0.85).clamp(0.30, 1.0);

    // Stage A: PV2012 local Shadows & Highlights recovery.
    if shadows != 0.0 || highlights != 0.0 {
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
                let base_val = if base[index].is_finite() {
                    base[index].clamp(-16.0, 32.0)
                } else {
                    raw_luma.max(1e-4).log2()
                };
                let ref_luma = 2.0_f32.powf(0.70 * base_val + 0.30 * raw_luma.max(1e-4).log2());
                if ref_luma.is_finite() {
                    (ref_luma / (1.0 + ref_luma)).powf(1.0 / 2.2)
                } else {
                    1.0
                }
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
            let gain = 2.0_f32.powf(
                shadows * shadow_mask * shadow_gain + highlights * highlight_mask * highlight_gain,
            );
            for channel in pixel.iter_mut() {
                *channel *= gain;
            }
        }
    }

    // Stage B1: PV2012 Blacks endpoint mapping. Negative Blacks adapts gently
    // to elevated hazy black floors (`p_lo`) and couples 75% per-channel RGB
    // black subtraction with 25% luminance scaling so yellows/golds/reds deepen
    // naturally under negative Blacks just like Lightroom Classic.
    if blacks != 0.0 {
        let p_lo = if blacks < 0.0 {
            if shadows != 0.0 || highlights != 0.0 {
                estimate_perceptual_percentiles(pixels, cancelled)?
                    .0
                    .min(p_lo_scene)
            } else {
                p_lo_scene
            }
        } else {
            0.04
        };
        let floor_excess = (p_lo - 0.085).max(0.0);
        let base_scale = (-blacks) * 0.125;
        let haze_scale = (-blacks) * (0.90 * floor_excess);
        for (index, pixel) in pixels.iter_mut().enumerate() {
            if index % 4096 == 0 {
                check_cancelled(cancelled)?;
            }
            let raw_luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            if !raw_luma.is_finite() || raw_luma <= 1e-6 {
                continue;
            }
            if blacks < 0.0 {
                let luma_out = shift_black_point_scene_linear(raw_luma, base_scale, haze_scale);
                let ratio = luma_out / raw_luma;
                for channel in pixel.iter_mut() {
                    let per_ch = shift_black_point_scene_linear(*channel, base_scale, haze_scale);
                    let luma_scaled = (*channel * ratio).max(0.0);
                    *channel = (0.75 * per_ch + 0.25 * luma_scaled).max(0.0);
                }
            } else {
                let p = (raw_luma / (1.0 + raw_luma)).powf(1.0 / 2.2);
                let gain = 2.0_f32.powf(blacks * (1.0 - p).powi(4) * 0.75);
                for channel in pixel.iter_mut() {
                    *channel *= gain;
                }
            }
        }
    }

    // Stage B2: luminance-invariant RGB-coupled Contrast around L*=50 pre-image
    // (0.135). Runs before Whites so Whites > 0 stretches the true post-Contrast
    // ceiling instead of being undone by negative Contrast. Negative Contrast
    // tapers smoothly toward black and white like Lightroom's endpoint-pinned
    // reverse S-curve (monotonic everywhere because gamma'(x) * ln(x/0.135) >= 0).
    if contrast != 0.0 {
        let pos_contrast_gamma = 2.0_f32.powf(contrast * 0.50);
        const PIVOT: f32 = 0.135;
        const PIVOT_P: f32 = 0.380_17; // (0.135 / 1.135)^(1 / 2.2)
        for (index, pixel) in pixels.iter_mut().enumerate() {
            if index % 4096 == 0 {
                check_cancelled(cancelled)?;
            }
            let luma_in = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            if !luma_in.is_finite() || luma_in <= 1e-6 {
                continue;
            }
            let contrast_gamma = if contrast > 0.0 {
                pos_contrast_gamma
            } else {
                let p_c = (luma_in / (1.0 + luma_in)).powf(1.0 / 2.2);
                let dist = ((p_c - PIVOT_P).abs() / (1.0 - PIVOT_P)).clamp(0.0, 1.0);
                let taper = (1.0 - dist * dist).powi(2).clamp(0.15, 1.0);
                2.0_f32.powf(contrast * 0.38 * taper)
            };
            let luma_target = PIVOT * (luma_in / PIVOT).max(1e-6).powf(contrast_gamma);
            if luma_target.is_finite() {
                let ratio = luma_target / luma_in;
                // Blend 85% per-channel RGB power curve with 15% luminance-scaled
                // contrast, renormalized to `luma_target` so saturation deepens
                // naturally under positive Contrast (Lightroom CurveRefineSaturation)
                // with zero luminance drift.
                let mut blended = [0.0_f32; 3];
                for c in 0..3 {
                    let per_ch = if pixel[c].is_finite() && pixel[c] > 1e-6 {
                        PIVOT * (pixel[c] / PIVOT).powf(contrast_gamma)
                    } else {
                        0.0
                    };
                    let luma_scaled = if pixel[c].is_finite() {
                        (pixel[c] * ratio).max(0.0)
                    } else {
                        0.0
                    };
                    blended[c] = if per_ch.is_finite() {
                        (0.85 * per_ch + 0.15 * luma_scaled).max(0.0)
                    } else {
                        luma_scaled
                    };
                }
                let blended_luma = 0.2126 * blended[0] + 0.7152 * blended[1] + 0.0722 * blended[2];
                if blended_luma.is_finite() && blended_luma > 1e-6 {
                    let norm = luma_target / blended_luma;
                    for c in 0..3 {
                        pixel[c] = blended[c] * norm;
                    }
                } else {
                    *pixel = [0.0; 3];
                }
            }
        }
    }

    // Measure post-Highlights / post-Contrast white ceiling so Whites > 0 sees
    // the actual highlight headroom created by negative Highlights or Contrast.
    let p_hi = if whites > 0.0 {
        estimate_perceptual_percentiles(pixels, cancelled)?
            .1
            .max(0.25)
    } else {
        0.85
    };
    let headroom = (0.90 - p_hi).max(0.0);
    let white_adapt = (headroom / 0.45).clamp(0.0, 1.0);

    // Stage B3 + Tone curves: image-adaptive Whites endpoint stretch and
    // RGB/master Tone Curves.
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 4096 == 0 {
            check_cancelled(cancelled)?;
        }
        if whites != 0.0 {
            let raw_luma = 0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2];
            if raw_luma.is_finite() && raw_luma > 1e-6 {
                if whites > 0.0 {
                    let p_w = (raw_luma / (1.0 + raw_luma)).powf(1.0 / 2.2);
                    let eff_p = (p_w / p_hi).clamp(0.0, 1.15);
                    let white_mask =
                        p_w.powi(2) * (1.0 - white_adapt) + eff_p.powi(3) * white_adapt;
                    // Compensate for the ACES filmic shoulder above p_w = 0.55 so
                    // positive Whites lifts bright skies/whites to the display white
                    // point without bloating midtones.
                    let shoulder_comp = 1.0 + 1.50 * smoothstep(0.55, 0.80, p_w);
                    let white_gain = (2.05 + 1.90 * headroom) * shoulder_comp;
                    let gain = 2.0_f32.powf(whites * white_mask * white_gain);
                    for channel in pixel.iter_mut() {
                        *channel *= gain;
                    }
                } else {
                    let p_w = (raw_luma / (1.0 + raw_luma)).powf(1.0 / 2.2);
                    let gain = 2.0_f32.powf(whites * p_w.powi(2) * 1.10);
                    for channel in pixel.iter_mut() {
                        *channel *= gain;
                    }
                }
            }
        }
        if let Some(curve) = &recipe.tone_curve {
            let before = (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).max(0.0);
            if before.is_finite() && before > 1e-6 {
                let after = eval_srgb_curve_linear(curve, before);
                let ratio = after.max(0.0) / before;
                for channel in pixel.iter_mut() {
                    *channel = if channel.is_finite() {
                        *channel * ratio
                    } else {
                        0.0
                    };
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
            if pixel[0].is_finite() {
                pixel[0].max(0.0).powf(inv_gamma)
            } else {
                0.0
            },
            if pixel[1].is_finite() {
                pixel[1].max(0.0).powf(inv_gamma)
            } else {
                0.0
            },
            if pixel[2].is_finite() {
                pixel[2].max(0.0).powf(inv_gamma)
            } else {
                0.0
            },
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
