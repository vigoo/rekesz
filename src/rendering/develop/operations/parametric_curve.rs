use std::sync::atomic::AtomicBool;

use image::RgbaImage;

use super::DevelopAction;
use crate::rendering::develop::{actions, check, linear_to_srgb, luminance, srgb_to_linear};

pub(in crate::rendering::develop) struct ParametricCurve {
    pub controls: [f32; 4],
}

pub(in crate::rendering) fn build_parametric_lut(controls: [f32; 4]) -> [f32; 256] {
    let clamped = controls.map(|v| {
        if v.is_finite() {
            v.clamp(-100.0, 100.0) / 100.0
        } else {
            0.0
        }
    });
    let centers = [0.875_f32, 0.625, 0.375, 0.125];
    let mut lut = [0.0_f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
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
    lut[0] = 0.0;
    lut[255] = 1.0;
    for i in 1..256 {
        if lut[i] < lut[i - 1] {
            lut[i] = lut[i - 1];
        }
    }
    lut
}

pub(in crate::rendering) fn sample_parametric_lut(lut: &[f32; 256], p: f32) -> f32 {
    if !p.is_finite() {
        return 0.0;
    }
    let scaled = p.clamp(0.0, 1.0) * 255.0;
    let lo = (scaled.floor() as usize).min(255);
    let hi = (lo + 1).min(255);
    let frac = scaled - lo as f32;
    lut[lo] * (1.0 - frac) + lut[hi] * frac
}

impl DevelopAction for ParametricCurve {
    fn action_mask(&self) -> u64 {
        actions::PARAMETRIC_CURVE
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        check(cancelled)?;
        let lut = build_parametric_lut(self.controls);
        for (index, pixel) in image.pixels_mut().enumerate() {
            if index % 16_384 == 0 {
                check(cancelled)?;
            }
            let lin = [
                srgb_to_linear(pixel[0]),
                srgb_to_linear(pixel[1]),
                srgb_to_linear(pixel[2]),
            ];
            let luma = luminance(lin);
            if luma <= 1e-6 {
                continue;
            }
            let p = luma.clamp(0.0, 1.0).powf(1.0 / 2.2);
            let luma_out = sample_parametric_lut(&lut, p).powf(2.2);
            let gain = luma_out / luma;
            for channel in 0..3 {
                pixel[channel] = linear_to_srgb(lin[channel] * gain);
            }
        }
        Ok(())
    }
}
