use std::sync::atomic::AtomicBool;

use image::RgbaImage;

use super::DevelopAction;
use crate::rendering::develop::{actions, check, linear_to_srgb, luminance, srgb_to_linear};

pub(crate) struct ParametricCurve {
    controls: [f32; 4],
}

impl ParametricCurve {
    pub(crate) fn new(controls: [f32; 4]) -> Self {
        Self { controls }
    }
}

/// Monotonic perceptual-domain LUT for Lightroom's 4-zone parametric tone curve
/// (`[Highlights, Lights, Darks, Shadows]`), shared between display-referred
/// develop and RAW post-tonemap evaluation.
pub(crate) struct ParametricLut {
    entries: [f32; 256],
}

impl ParametricLut {
    /// Builds a LUT when any finite control is non-zero; returns `None` for an
    /// identity curve so callers can skip per-pixel evaluation.
    pub(crate) fn from_controls(controls: [f32; 4]) -> Option<Self> {
        if !controls.iter().any(|v| v.is_finite() && *v != 0.0) {
            return None;
        }
        let clamped = controls.map(|v| {
            if v.is_finite() {
                v.clamp(-100.0, 100.0) / 100.0
            } else {
                0.0
            }
        });
        let centers = [0.875_f32, 0.625, 0.375, 0.125];
        let mut entries = [0.0_f32; 256];
        for (i, slot) in entries.iter_mut().enumerate() {
            let p = i as f32 / 255.0;
            let env = (std::f32::consts::PI * p).sin().max(0.0);
            let delta: f32 = clamped
                .iter()
                .zip(centers)
                .map(|(&c, center)| c * (-0.5 * ((p - center) / 0.135).powi(2)).exp())
                .sum::<f32>()
                * env
                * 0.12;
            *slot = (p + delta).clamp(0.0, 1.0);
        }
        entries[0] = 0.0;
        entries[255] = 1.0;
        for i in 1..256 {
            if entries[i] < entries[i - 1] {
                entries[i] = entries[i - 1];
            }
        }
        Some(Self { entries })
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &[f32; 256] {
        &self.entries
    }

    pub(crate) fn sample(&self, p: f32) -> f32 {
        if !p.is_finite() {
            return 0.0;
        }
        let scaled = p.clamp(0.0, 1.0) * 255.0;
        let lo = (scaled.floor() as usize).min(255);
        let hi = (lo + 1).min(255);
        let frac = scaled - lo as f32;
        self.entries[lo] * (1.0 - frac) + self.entries[hi] * frac
    }

    /// Applies the luminance-preserving parametric curve to a display-linear
    /// RGB triple `[0, 1]`.
    pub(crate) fn apply_linear_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        let luma = luminance(rgb);
        if !luma.is_finite() || luma <= 1e-6 {
            return rgb;
        }
        let p = luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
        let luma_out = self.sample(p).powf(2.2);
        let gain = luma_out / luma;
        [rgb[0] * gain, rgb[1] * gain, rgb[2] * gain]
    }
}

impl DevelopAction for ParametricCurve {
    fn action_mask(&self) -> u64 {
        actions::PARAMETRIC_CURVE
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        check(cancelled)?;
        let Some(lut) = ParametricLut::from_controls(self.controls) else {
            return Ok(());
        };
        for (index, pixel) in image.pixels_mut().enumerate() {
            if index % 16_384 == 0 {
                check(cancelled)?;
            }
            let lin = [
                srgb_to_linear(pixel[0]),
                srgb_to_linear(pixel[1]),
                srgb_to_linear(pixel[2]),
            ];
            let out = lut.apply_linear_rgb(lin);
            for channel in 0..3 {
                pixel[channel] = linear_to_srgb(out[channel]);
            }
        }
        Ok(())
    }
}
