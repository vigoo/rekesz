use std::sync::atomic::AtomicBool;

use image::RgbaImage;

use super::DevelopAction;
use crate::{
    catalog::GrainRecipe,
    rendering::develop::{actions, check},
};

pub(crate) struct Grain {
    parameters: GrainRecipe,
}

impl Grain {
    pub(crate) fn new(parameters: GrainRecipe) -> Self {
        Self { parameters }
    }
}

impl DevelopAction for Grain {
    fn action_mask(&self) -> u64 {
        actions::GRAIN
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        let grain = self.parameters;
        if !grain.amount.is_finite() || grain.amount <= 0.0 {
            return Ok(());
        }
        let size = if grain.size.is_finite() {
            grain.size.clamp(0.0, 100.0)
        } else {
            25.0
        };
        let roughness = if grain.roughness.is_finite() {
            0.5 + grain.roughness.clamp(0.0, 100.0) / 100.0
        } else {
            1.0
        };
        let scale =
            crate::rendering::filters::size_scale(image.width() as usize, image.height() as usize);
        let cell = ((1.0 + size / 35.0) * scale).max(1.0);
        let strength = grain.amount.clamp(0.0, 100.0) * 0.45 * roughness;
        for y in 0..image.height() {
            if y % 8 == 0 {
                check(cancelled)?;
            }
            let fy = y as f32 / cell;
            let gy0 = fy.floor() as u32;
            let ty = fy - gy0 as f32;
            let wy = ((1.0 - ty) * (1.0 - ty) + ty * ty).sqrt();
            for x in 0..image.width() {
                let fx = x as f32 / cell;
                let gx0 = fx.floor() as u32;
                let tx = fx - gx0 as f32;
                // Bilinearly interpolated triangular-distribution film grain
                // with variance normalization eliminates square blocks and
                // periodic plaid contrast modulation at larger GrainSize.
                let n00 = cell_noise(grain.seed, gx0, gy0);
                let n10 = cell_noise(grain.seed, gx0 + 1, gy0);
                let n01 = cell_noise(grain.seed, gx0, gy0 + 1);
                let n11 = cell_noise(grain.seed, gx0 + 1, gy0 + 1);
                let top = n00 + (n10 - n00) * tx;
                let bot = n01 + (n11 - n01) * tx;
                let wx = ((1.0 - tx) * (1.0 - tx) + tx * tx).sqrt();
                let sample = (top + (bot - top) * ty) / (wx * wy).max(0.5);
                let pixel = image.get_pixel_mut(x, y);
                let luma = (0.2126 * f32::from(pixel[0])
                    + 0.7152 * f32::from(pixel[1])
                    + 0.0722 * f32::from(pixel[2]))
                    / 255.0;
                // Film grain peaks in midtones and tapers in pure black/white.
                let midtone_weight = 4.0 * luma * (1.0 - luma);
                let noise = sample * strength * (0.25 + 0.75 * midtone_weight);
                for channel in 0..3 {
                    pixel[channel] = (f32::from(pixel[channel]) + noise)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
            }
        }
        Ok(())
    }
}

fn cell_noise(seed: u64, gx: u32, gy: u32) -> f32 {
    let hash_a = mix_hash(seed, gx, gy);
    let hash_b = mix_hash(seed ^ 0xA076_1D64_78BD_642F, gx, gy);
    // Difference of two uniforms produces a zero-mean triangular distribution
    // in [-1, 1], much closer to photographic Gaussian grain than uniform noise.
    (hash_a as f64 / u64::MAX as f64 - hash_b as f64 / u64::MAX as f64) as f32
}

fn mix_hash(seed: u64, gx: u32, gy: u32) -> u64 {
    let mut hash = seed
        ^ u64::from(gx).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(gy).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    hash = (hash ^ (hash >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    hash = (hash ^ (hash >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^ (hash >> 31)
}
