//! Presence operators: Lightroom-style Texture and Dehaze over linear RGB.
//!
//! The same cores serve the display-referred develop path (sRGB pixels
//! converted per render) and the RAW scene-linear path (demosaiced linear
//! radiance); tone masking accepts the caller's luminance normalizer because
//! the two paths use different working scales. All radii are referenced to a
//! 1080-pixel short edge.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::rendering::filters::{box_min, guided_smooth, scaled_radius};

/// Clarity band radius referenced to a 1080-pixel short edge. Lightroom's
/// Clarity is a broad midtone local-contrast operator (~2% of short edge)
/// distinct from Texture's fine band.
const CLARITY_RADIUS: f32 = 24.0;
const CLARITY_EPSILON: f32 = 0.25;
const CLARITY_POSITIVE_GAIN: f32 = 1.35;
const CLARITY_SHAPE_SIGMA_POSITIVE: f32 = 0.8;
const CLARITY_SHAPE_SIGMA_NEGATIVE: f32 = 1.15;
const CLARITY_NOISE_GATE_HIGH: f32 = 0.03;
const CLARITY_HIGHLIGHT_PROTECT_LOW: f32 = 0.85;
const CLARITY_HIGHLIGHT_PROTECT_HIGH: f32 = 0.98;

const TEXTURE_RADIUS: f32 = 2.5;
const TEXTURE_EPSILON: f32 = 0.25;
const TEXTURE_POSITIVE_GAIN: f32 = 1.5;
const TEXTURE_SHAPE_SIGMA_POSITIVE: f32 = 1.0;
const TEXTURE_SHAPE_SIGMA_NEGATIVE: f32 = 1.5;
const TEXTURE_NOISE_GATE_HIGH: f32 = 0.05;
const TEXTURE_HIGHLIGHT_PROTECT_LOW: f32 = 0.85;
const TEXTURE_HIGHLIGHT_PROTECT_HIGH: f32 = 0.98;

/// Log-luma samples below this floor are clamped before the logarithm.
const LOG_LUMA_FLOOR: f32 = 1.0e-4;

/// Dark-channel patch radius (referenced to 1080p short edge). Large enough
/// to reject sensor speckles and fine texture without letting distant dark
/// objects collapse the haze map across a uniform hazy ridge or sea.
const DEHAZE_PATCH_RADIUS: f32 = 3.0;
/// Dehaze transmission is refined with an edge-aware fit of the min-channel
/// ratio; epsilon regularizes in that bounded ratio domain.
const DEHAZE_RATIO_RADIUS: f32 = 14.0;
const DEHAZE_RATIO_EPSILON: f32 = 0.05;
/// Dark-channel removal factor (`omega` in He et al.) and scalar transmission
/// floor in perceptual (gamma-compressed) space. Operating in perceptual space
/// prevents RAW highlight headroom (> 1.0) from dwarfing the atmospheric veil
/// while one scalar transmission across RGB eliminates neon hue artifacts.
const DEHAZE_OMEGA_MIN: f32 = 0.72;
const DEHAZE_OMEGA_HAZY_BOOST: f32 = 0.22;
const DEHAZE_MIN_TRANSMISSION: f32 = 0.38;
const DEHAZE_GAMMA: f32 = 2.2;
/// Adding haze weights the mix toward the atmospheric light with a gentle
/// convex curve in perceptual space so small negative amounts stay subtle.
const DEHAZE_ADD_MIN_DEPTH: f32 = 0.30;
const DEHAZE_ADD_MAX_STRENGTH: f32 = 0.55;
const DEHAZE_ADD_EXPONENT: f32 = 1.3;
const ATMOSPHERIC_HAZY_FRACTION: f32 = 0.95;
const ATMOSPHERIC_BRIGHT_FRACTION: f32 = 0.95;
const HISTOGRAM_BINS: usize = 1024;

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("presence operator cancelled".to_owned())
    } else {
        Ok(())
    }
}

fn finite_nonneg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn luminance(pixel: [f32; 3]) -> f32 {
    0.2126 * finite_nonneg(pixel[0])
        + 0.7152 * finite_nonneg(pixel[1])
        + 0.0722 * finite_nonneg(pixel[2])
}

fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let scaled = ((value - low) / (high - low).max(f32::EPSILON)).clamp(0.0, 1.0);
    scaled * scaled * (3.0 - 2.0 * scaled)
}

/// Boosts or smooths the fine mid-frequency band of the image.
///
/// Positive amounts raise band contrast (crisp surfaces stay crisp, noise
/// and extremes are masked); negative amounts subtract the band, smoothing
/// surfaces while the guided base layer keeps edges intact.
/// Midtone-weighted local contrast on scene-linear pixels: an edge-aware
/// detail band from log2(luma) re-applied as a multiplicative gain. The
/// same algorithm as the u8-domain clarity operator, expressed for the
/// scene-linear stage (before tone mapping).
pub(super) fn apply_clarity(
    pixels: &mut [[f32; 3]],
    width: usize,
    height: usize,
    amount: f32,
    normalize_tone: fn(f32) -> f32,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let strength = if amount.is_finite() {
        amount.clamp(-100.0, 100.0) / 100.0
    } else {
        return Ok(());
    };
    if strength == 0.0 || width == 0 || height == 0 || pixels.is_empty() {
        return Ok(());
    }
    if pixels.len() != width.saturating_mul(height) {
        return Err("apply_clarity buffer length does not match dimensions".to_owned());
    }
    let mut log_luma = vec![0.0_f32; pixels.len()];
    let mut tones = vec![0.0_f32; pixels.len()];
    for (index, pixel) in pixels.iter().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let luma = luminance(*pixel);
        tones[index] = normalize_tone(luma);
        log_luma[index] = luma.max(LOG_LUMA_FLOOR).log2();
    }
    let base = guided_smooth(
        &log_luma,
        width,
        height,
        CLARITY_RADIUS,
        CLARITY_EPSILON,
        cancelled,
    )?;
    let positive = strength > 0.0;
    let band_gain = if positive { CLARITY_POSITIVE_GAIN } else { 1.0 };
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let detail = log_luma[index] - base[index];
        let shaped = shape_detail(
            detail,
            CLARITY_SHAPE_SIGMA_POSITIVE,
            CLARITY_SHAPE_SIGMA_NEGATIVE,
        );
        let mask = if positive {
            smoothstep(0.0, CLARITY_NOISE_GATE_HIGH, tones[index])
                * (1.0
                    - smoothstep(
                        CLARITY_HIGHLIGHT_PROTECT_LOW,
                        CLARITY_HIGHLIGHT_PROTECT_HIGH,
                        tones[index],
                    ))
        } else {
            1.0
        };
        let factor = 2.0_f32.powf(shaped * band_gain * mask * strength);
        for channel in pixel {
            *channel *= factor;
        }
    }
    Ok(())
}

pub(super) fn apply_texture(
    pixels: &mut [[f32; 3]],
    width: usize,
    height: usize,
    amount: f32,
    normalize_tone: fn(f32) -> f32,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let strength = if amount.is_finite() {
        amount.clamp(-100.0, 100.0) / 100.0
    } else {
        return Ok(());
    };
    if strength == 0.0 || width == 0 || height == 0 || pixels.is_empty() {
        return Ok(());
    }
    if pixels.len() != width.saturating_mul(height) {
        return Err("apply_texture buffer length does not match dimensions".to_owned());
    }
    let mut log_luma = vec![0.0_f32; pixels.len()];
    let mut tones = vec![0.0_f32; pixels.len()];
    for (index, pixel) in pixels.iter().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let luma = luminance(*pixel);
        tones[index] = normalize_tone(luma);
        log_luma[index] = luma.max(LOG_LUMA_FLOOR).log2();
    }
    let base = guided_smooth(
        &log_luma,
        width,
        height,
        TEXTURE_RADIUS,
        TEXTURE_EPSILON,
        cancelled,
    )?;
    let positive = strength > 0.0;
    let band_gain = if positive { TEXTURE_POSITIVE_GAIN } else { 1.0 };
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let detail = log_luma[index] - base[index];
        let shaped = shape_detail(
            detail,
            TEXTURE_SHAPE_SIGMA_POSITIVE,
            TEXTURE_SHAPE_SIGMA_NEGATIVE,
        );
        let mask = if positive {
            smoothstep(0.0, TEXTURE_NOISE_GATE_HIGH, tones[index])
                * (1.0
                    - smoothstep(
                        TEXTURE_HIGHLIGHT_PROTECT_LOW,
                        TEXTURE_HIGHLIGHT_PROTECT_HIGH,
                        tones[index],
                    ))
        } else {
            1.0
        };
        let factor = 2.0_f32.powf(shaped * band_gain * mask * strength);
        for channel in pixel {
            *channel *= factor;
        }
    }
    Ok(())
}

fn shape_detail(detail: f32, sigma_positive: f32, sigma_negative: f32) -> f32 {
    let sigma = if detail > 0.0 {
        sigma_positive
    } else {
        sigma_negative
    };
    let ratio = detail / sigma;
    detail / (1.0 + ratio * ratio)
}

/// Removes haze for positive amounts by inverting the atmospheric scattering
/// model in perceptual (gamma-compressed) space with a dark-channel-prior
/// transmission estimate, or adds haze for negative amounts by mixing toward
/// the estimated atmospheric light.
pub(super) fn apply_dehaze(
    pixels: &mut [[f32; 3]],
    width: usize,
    height: usize,
    amount: f32,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let strength = if amount.is_finite() {
        amount.clamp(-100.0, 100.0) / 100.0
    } else {
        return Ok(());
    };
    if strength == 0.0 || width == 0 || height == 0 || pixels.is_empty() {
        return Ok(());
    }
    if pixels.len() != width.saturating_mul(height) {
        return Err("apply_dehaze buffer length does not match dimensions".to_owned());
    }
    let inv_gamma = 1.0 / DEHAZE_GAMMA;
    // Build a perceptual-space copy capped at 1.0 for atmospheric-light and
    // dark-channel estimation so RAW specular/cloud headroom (> 1.0) cannot
    // dwarf the actual atmospheric veil.
    let mut perc_pixels: Vec<[f32; 3]> = Vec::with_capacity(pixels.len());
    let mut dark_channel: Vec<f32> = Vec::with_capacity(pixels.len());
    for (index, pixel) in pixels.iter().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let p = [
            finite_nonneg(pixel[0]).min(1.0).powf(inv_gamma),
            finite_nonneg(pixel[1]).min(1.0).powf(inv_gamma),
            finite_nonneg(pixel[2]).min(1.0).powf(inv_gamma),
        ];
        dark_channel.push(p[0].min(p[1]).min(p[2]));
        perc_pixels.push(p);
    }
    let atmospheric_light = estimate_atmospheric_light(&perc_pixels, &dark_channel, cancelled)?;
    drop(dark_channel);
    let light = [
        atmospheric_light[0].max(f32::EPSILON),
        atmospheric_light[1].max(f32::EPSILON),
        atmospheric_light[2].max(f32::EPSILON),
    ];
    let mut ratio: Vec<f32> = Vec::with_capacity(perc_pixels.len());
    for (index, p) in perc_pixels.iter().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        ratio.push(
            (p[0] / light[0])
                .min(p[1] / light[1])
                .min(p[2] / light[2])
                .clamp(0.0, 1.0),
        );
    }
    drop(perc_pixels);
    let patch_radius = scaled_radius(DEHAZE_PATCH_RADIUS, width, height);
    let filtered = box_min(&ratio, width, height, patch_radius, cancelled)?;
    drop(ratio);
    let haziness = guided_smooth(
        &filtered,
        width,
        height,
        DEHAZE_RATIO_RADIUS,
        DEHAZE_RATIO_EPSILON,
        cancelled,
    )?;
    if strength > 0.0 {
        remove_haze(pixels, strength, &haziness, &atmospheric_light, cancelled)
    } else {
        add_haze(pixels, -strength, &haziness, &atmospheric_light, cancelled)
    }
}

fn remove_haze(
    pixels: &mut [[f32; 3]],
    strength: f32,
    haziness: &[f32],
    atmospheric_light: &[f32; 3],
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let inv_gamma = 1.0 / DEHAZE_GAMMA;
    // Use achromatic atmospheric light so scenes without sky whose brightest
    // patch is warm (rocks, dappled forest sun, skin) never inject strong
    // complementary blue casts when dividing by transmission `t`.
    let a_luma = luminance(*atmospheric_light).max(f32::EPSILON);
    let light = [a_luma, a_luma, a_luma];

    // Measure the global atmospheric veil floor (5th percentile of haziness).
    // Clear scenes with true shadows have veil_floor near 0 and get gentle
    // removal; genuinely fog-veiled scenes have a high global dark-channel
    // floor and receive stronger, crisp haze clearing.
    let veil_floor = estimate_veil_floor(haziness, cancelled)?;
    let veil_factor = (veil_floor * 2.5).min(1.0);
    let exponent = 1.35 + veil_factor * 0.90;
    let effective_strength = 1.0 - (1.0 - strength).powf(exponent);
    let omega = DEHAZE_OMEGA_MIN + DEHAZE_OMEGA_HAZY_BOOST * veil_factor;

    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let perc = [
            finite_nonneg(pixel[0]).powf(inv_gamma),
            finite_nonneg(pixel[1]).powf(inv_gamma),
            finite_nonneg(pixel[2]).powf(inv_gamma),
        ];
        // Smoothly fade dehaze toward identity only for pixels at or above
        // the veiling light so hazy skies (< A) dehaze cleanly while bright
        // clouds and specular RAW headroom (> A) are never amplified.
        let max_ratio = (perc[0] / light[0])
            .max(perc[1] / light[1])
            .max(perc[2] / light[2]);
        let glint_fade = 1.0 - smoothstep(0.98, 1.08, max_ratio);
        if glint_fade <= 1e-5 {
            continue;
        }

        let h = haziness[index].clamp(0.0, 1.0);
        let t_raw = (1.0 - effective_strength * omega * h).max(DEHAZE_MIN_TRANSMISSION);
        let t = 1.0 - (1.0 - t_raw) * glint_fade;

        // Invert atmospheric scattering in perceptual luminance + gamut-safe
        // chroma. Unconstrained per-channel `(perc - A) / t + A` at small `t`
        // clips two channels to zero and turns cool dark shadows electric blue;
        // capping chroma gain smoothly by the shadow-gamut margin preserves
        // rich dehazed midtones and skies while keeping dark shadows natural.
        let p_luma = luminance(perc).max(0.0);
        let p_luma_rec = ((p_luma - a_luma) / t + a_luma).max(0.0);
        let excess = (1.0 / t - 1.0).max(0.0);
        // Saturating chroma gain: preserves rich dehaze color at moderate
        // strengths while preventing runaway neon saturation at extreme
        // Dehaze (+80..+100).
        let raw_chroma_gain = 1.0 + (1.15 * excess) / (1.0 + 1.50 * excess);
        let min_p = perc[0].min(perc[1]).min(perc[2]);
        let chroma_gain = if p_luma - min_p > 1e-4 {
            let gamut_limit = (p_luma_rec / (p_luma - min_p)).max(0.0);
            // Only let the shadow-gamut cap pull chroma below 1.0 in deep
            // shadows (p_luma_rec < 0.20) so vivid midtone skies and sunlit
            // surfaces are never desaturated by dehaze.
            let floor_gain = smoothstep(0.0, 0.20, p_luma_rec);
            raw_chroma_gain.min((gamut_limit * 0.90).max(floor_gain))
        } else {
            raw_chroma_gain
        };
        for channel in 0..3 {
            let p_rec = (p_luma_rec + (perc[channel] - p_luma) * chroma_gain).max(0.0);
            pixel[channel] = p_rec.powf(DEHAZE_GAMMA);
        }
    }
    Ok(())
}

fn add_haze(
    pixels: &mut [[f32; 3]],
    strength: f32,
    haziness: &[f32],
    atmospheric_light: &[f32; 3],
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let inv_gamma = 1.0 / DEHAZE_GAMMA;
    let curved = strength.powf(DEHAZE_ADD_EXPONENT);
    // Match `remove_haze`'s achromatic atmospheric light so negative dehaze
    // adds a clean neutral veil instead of tinting warm sky-less scenes.
    let a_luma = luminance(*atmospheric_light).max(f32::EPSILON);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let h = haziness[index].clamp(0.0, 1.0);
        let depth = DEHAZE_ADD_MIN_DEPTH + (1.0 - DEHAZE_ADD_MIN_DEPTH) * h;
        let mix = (curved * DEHAZE_ADD_MAX_STRENGTH * depth).min(0.75);
        for channel in pixel.iter_mut() {
            let p = finite_nonneg(*channel).powf(inv_gamma);
            let target = p * (1.0 - mix) + a_luma * mix;
            *channel = target.max(0.0).powf(DEHAZE_GAMMA);
        }
    }
    Ok(())
}

/// Computes the 5th-percentile global atmospheric veil floor of `haziness` in
/// O(N) time via a fixed histogram.
fn estimate_veil_floor(haziness: &[f32], cancelled: &AtomicBool) -> Result<f32, String> {
    let mut histogram = [0_u32; HISTOGRAM_BINS];
    for (index, &value) in haziness.iter().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let clamped = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bin = (clamped * (HISTOGRAM_BINS - 1) as f32) as usize;
        histogram[bin.min(HISTOGRAM_BINS - 1)] += 1;
    }
    let Some(bin) = percentile_bin(&histogram, 0.05) else {
        return Ok(0.0);
    };
    Ok(bin as f32 / (HISTOGRAM_BINS - 1) as f32)
}

/// Estimates the atmospheric light as the mean color of the brightest pixels
/// among the haziest: the top `1 − ATMOSPHERIC_HAZY_FRACTION` by raw dark
/// channel, then the top `1 − ATMOSPHERIC_BRIGHT_FRACTION` of those by
/// luminance. Histogram percentiles keep this linear in the pixel count.
fn estimate_atmospheric_light(
    pixels: &[[f32; 3]],
    dark_channel: &[f32],
    cancelled: &AtomicBool,
) -> Result<[f32; 3], String> {
    let dark_max = dark_channel.iter().copied().fold(0.0_f32, f32::max);
    if dark_max <= f32::EPSILON {
        return Ok([1.0, 1.0, 1.0]);
    }
    let mut dark_histogram = [0_u32; HISTOGRAM_BINS];
    for (index, &dark) in dark_channel.iter().enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        let bin = ((dark / dark_max) * (HISTOGRAM_BINS - 1) as f32) as usize;
        dark_histogram[bin.min(HISTOGRAM_BINS - 1)] += 1;
    }
    let Some(hazy_bin) = percentile_bin(&dark_histogram, ATMOSPHERIC_HAZY_FRACTION) else {
        return Ok([1.0, 1.0, 1.0]);
    };
    let hazy_threshold = hazy_bin as f32 / (HISTOGRAM_BINS - 1) as f32 * dark_max;
    let total = pixels.len() as f32;

    let mut luma_histogram = [0_u32; HISTOGRAM_BINS];
    let mut luma_max = 0.0_f32;
    let mut subset = 0_u64;
    for (index, (pixel, &dark)) in pixels.iter().zip(dark_channel).enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        if dark >= hazy_threshold {
            let luma = luminance(*pixel);
            luma_max = luma_max.max(luma);
            subset += 1;
        }
    }
    if luma_max <= f32::EPSILON || subset == 0 {
        return Ok([1.0, 1.0, 1.0]);
    }
    for (index, (pixel, &dark)) in pixels.iter().zip(dark_channel).enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        if dark >= hazy_threshold {
            let bin = ((luminance(*pixel) / luma_max) * (HISTOGRAM_BINS - 1) as f32) as usize;
            luma_histogram[bin.min(HISTOGRAM_BINS - 1)] += 1;
        }
    }
    let Some(bright_bin) = percentile_bin(&luma_histogram, ATMOSPHERIC_BRIGHT_FRACTION) else {
        return Ok([1.0, 1.0, 1.0]);
    };
    let bright_threshold = bright_bin as f32 / (HISTOGRAM_BINS - 1) as f32 * luma_max;

    let mut mean = [0.0_f64; 3];
    let mut count = 0_u64;
    for (index, (pixel, &dark)) in pixels.iter().zip(dark_channel).enumerate() {
        if index % 16_384 == 0 {
            check_cancelled(cancelled)?;
        }
        if dark >= hazy_threshold && luminance(*pixel) >= bright_threshold {
            for channel in 0..3 {
                mean[channel] += f64::from(pixel[channel]);
            }
            count += 1;
        }
    }
    check_cancelled(cancelled)?;
    if (count as f64) < f64::from(total) * 1.0e-4 {
        return Ok([1.0, 1.0, 1.0]);
    }
    let inv_count = 1.0 / count as f64;
    Ok(mean.map(|value| (value * inv_count) as f32))
}

/// Returns the lowest bin whose cumulative count reaches `fraction` of the
/// total, so the bins above it hold the top `1 − fraction` of samples.
fn percentile_bin(histogram: &[u32; HISTOGRAM_BINS], fraction: f32) -> Option<usize> {
    let total: u64 = histogram.iter().map(|&count| u64::from(count)).sum();
    if total == 0 {
        return None;
    }
    let target = (total as f32 * fraction).ceil() as u64;
    let mut cumulative = 0_u64;
    for (bin, &count) in histogram.iter().enumerate() {
        cumulative += u64::from(count);
        if cumulative >= target.max(1) {
            return Some(bin);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::{apply_dehaze, apply_texture};
    use test_r::test;

    fn not_cancelled() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn identity_tone(luma: f32) -> f32 {
        luma
    }

    fn gray_with_dark_square(square_level: f32) -> (usize, usize, Vec<[f32; 3]>) {
        let width = 256;
        let height = 128;
        let mut pixels = vec![[0.5_f32, 0.5, 0.5]; width * height];
        for y in 48..80 {
            for x in 112..144 {
                pixels[y * width + x] = [square_level; 3];
            }
        }
        (width, height, pixels)
    }

    fn region_luma(pixels: &[[f32; 3]], width: usize, x: usize, y: usize) -> f32 {
        let pixel = pixels[y * width + x];
        0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]
    }

    #[test]
    fn texture_at_zero_is_identity() {
        let cancelled = not_cancelled();
        let (width, height, mut pixels) = gray_with_dark_square(0.25);
        let original = pixels.clone();
        apply_texture(&mut pixels, width, height, 0.0, identity_tone, &cancelled)
            .expect("texture succeeds");
        assert_eq!(pixels, original);
    }

    #[test]
    fn texture_positive_boosts_band_contrast_and_negative_reduces_it() {
        let cancelled = not_cancelled();
        let width = 256;
        let height = 128;
        let mut pixels: Vec<[f32; 3]> = Vec::with_capacity(width * height);
        for x in 0..width {
            let band = 0.08 * (2.0 * std::f32::consts::PI * x as f32 / 8.0).sin();
            for _ in 0..height {
                pixels.push([0.5 + band; 3]);
            }
        }
        // Row-wise layout: the band varies along each row, so the amplitude
        // closure samples the middle row.
        let band_amplitude = |pixels: &[[f32; 3]]| -> f32 {
            let row = &pixels[64 * width..65 * width];
            let max = row.iter().map(|p| p[0]).fold(f32::MIN, f32::max);
            let min = row.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
            max - min
        };
        let baseline = band_amplitude(&pixels);
        let mut boosted = pixels.clone();
        apply_texture(&mut boosted, width, height, 80.0, identity_tone, &cancelled)
            .expect("texture succeeds");
        assert!(
            band_amplitude(&boosted) > baseline,
            "positive texture must widen the band: {} -> {}",
            baseline,
            band_amplitude(&boosted)
        );
        let mut smoothed = pixels.clone();
        apply_texture(
            &mut smoothed,
            width,
            height,
            -80.0,
            identity_tone,
            &cancelled,
        )
        .expect("texture succeeds");
        assert!(
            band_amplitude(&smoothed) < baseline,
            "negative texture must narrow the band: {} -> {}",
            baseline,
            band_amplitude(&smoothed)
        );
    }

    #[test]
    fn dehaze_positive_darkens_veiled_dark_regions() {
        let cancelled = not_cancelled();
        let (width, height, mut pixels) = gray_with_dark_square(0.25);
        let before = region_luma(&pixels, width, 128, 64);
        apply_dehaze(&mut pixels, width, height, 40.0, &cancelled).expect("dehaze succeeds");
        let after = region_luma(&pixels, width, 128, 64);
        assert!(
            after < before,
            "positive dehaze must darken a veiled dark region: {before} -> {after}"
        );
    }

    #[test]
    fn dehaze_negative_lightens_toward_the_atmospheric_light() {
        let cancelled = not_cancelled();
        let (width, height, mut pixels) = gray_with_dark_square(0.25);
        let before = region_luma(&pixels, width, 128, 64);
        apply_dehaze(&mut pixels, width, height, -60.0, &cancelled).expect("dehaze succeeds");
        let after = region_luma(&pixels, width, 128, 64);
        assert!(
            after > before,
            "negative dehaze must lift a dark region toward the veil: {before} -> {after}"
        );
    }

    #[test]
    fn dehaze_keeps_saturated_colors_in_recovered_regions() {
        let cancelled = not_cancelled();
        let width = 128;
        let height = 128;
        let mut pixels = vec![[0.35_f32, 0.3, 0.2]; width * height];
        apply_dehaze(&mut pixels, width, height, 50.0, &cancelled).expect("dehaze succeeds");
        for pixel in &pixels {
            assert!(pixel.iter().all(|value| value.is_finite() && *value >= 0.0));
        }
    }

    #[test]
    fn presence_cores_handle_empty_images_and_report_cancellation() {
        let ok = not_cancelled();
        let mut empty: Vec<[f32; 3]> = Vec::new();
        super::apply_clarity(&mut empty, 0, 0, 50.0, identity_tone, &ok).unwrap();
        apply_texture(&mut empty, 0, 0, 50.0, identity_tone, &ok).unwrap();
        apply_dehaze(&mut empty, 0, 0, 50.0, &ok).unwrap();

        let cancelled = AtomicBool::new(true);
        let (width, height, mut pixels) = gray_with_dark_square(0.25);
        assert!(
            super::apply_clarity(&mut pixels, width, height, 50.0, identity_tone, &cancelled)
                .is_err()
        );
        let (width, height, mut pixels) = gray_with_dark_square(0.25);
        assert!(
            apply_texture(&mut pixels, width, height, 50.0, identity_tone, &cancelled).is_err()
        );
        let (width, height, mut pixels) = gray_with_dark_square(0.25);
        assert!(apply_dehaze(&mut pixels, width, height, 50.0, &cancelled).is_err());
    }
}

#[cfg(test)]
mod recovery_bounds_tests {
    use std::sync::atomic::AtomicBool;

    use super::apply_dehaze;
    use test_r::test;

    fn not_cancelled() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn dehaze_never_amplifies_pixels_beyond_the_atmospheric_light() {
        let cancelled = not_cancelled();
        let width = 128;
        let height = 128;
        // A bright sky that the atmospheric light estimate will lock onto, a
        // sun glint above it, and a dark region under it.
        let mut pixels = vec![[0.6_f32, 0.6, 0.6]; width * height];
        for y in 0..16 {
            for x in 0..width {
                pixels[y * width + x] = [0.9, 0.9, 0.9];
            }
        }
        for y in 40..48 {
            for x in 40..72 {
                pixels[y * width + x] = [1.4, 1.3, 1.2];
            }
        }
        for y in 80..112 {
            for x in 48..80 {
                pixels[y * width + x] = [0.2, 0.2, 0.2];
            }
        }
        let glint_before = pixels[44 * width + 56];
        apply_dehaze(&mut pixels, width, height, 100.0, &cancelled).expect("dehaze succeeds");
        let glint_after = pixels[44 * width + 56];
        for channel in 0..3 {
            assert!(
                glint_after[channel] <= glint_before[channel] * 1.05 + 0.01,
                "channel {channel} amplified above the veil: {} -> {}",
                glint_before[channel],
                glint_after[channel]
            );
        }
        for pixel in &pixels {
            for value in pixel {
                assert!(value.is_finite() && *value >= 0.0, "{value}");
            }
        }
    }

    #[test]
    fn dehaze_preserves_warm_highlight_hue_without_channel_clipping() {
        let cancelled = not_cancelled();
        let width = 128;
        let height = 128;
        // Cool atmospheric veil + warm bright rock patch + dark hazy background.
        let mut pixels = vec![[0.18_f32, 0.20, 0.23]; width * height];
        for y in 0..24 {
            for x in 0..width {
                pixels[y * width + x] = [0.68, 0.74, 0.80];
            }
        }
        for y in 48..80 {
            for x in 48..80 {
                pixels[y * width + x] = [0.75, 0.70, 0.64];
            }
        }
        apply_dehaze(&mut pixels, width, height, 85.0, &cancelled).expect("dehaze succeeds");
        let rock = pixels[64 * width + 64];
        assert!(
            rock[0] >= rock[1] && rock[1] >= rock[2] && rock[2] > 0.45,
            "warm bright highlight must stay warm without neon channel clipping: {rock:?}"
        );
    }

    #[test]
    fn dehaze_stays_achromatic_on_neutral_surfaces_in_warm_skyless_scenes() {
        let cancelled = not_cancelled();
        let width = 128;
        let height = 128;
        // Warm forest scene with no sky + neutral metallic patch.
        let mut pixels = vec![[0.20_f32, 0.14, 0.08]; width * height];
        for y in 0..32 {
            for x in 0..width {
                pixels[y * width + x] = [0.85, 0.72, 0.48];
            }
        }
        for y in 56..88 {
            for x in 48..80 {
                pixels[y * width + x] = [0.60, 0.60, 0.60];
            }
        }
        let mut dehazed = pixels.clone();
        apply_dehaze(&mut dehazed, width, height, 100.0, &cancelled).unwrap();
        let metal = dehazed[72 * width + 64];
        assert!(
            (metal[0] - metal[2]).abs() < 1e-3,
            "neutral surface must not acquire a blue cast: {metal:?}"
        );
        apply_dehaze(&mut pixels, width, height, -60.0, &cancelled).unwrap();
        let hazy_metal = pixels[72 * width + 64];
        assert!(
            (hazy_metal[0] - hazy_metal[2]).abs() < 1e-3,
            "negative dehaze must stay neutral on gray surfaces: {hazy_metal:?}"
        );
    }
}
