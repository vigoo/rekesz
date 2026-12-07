use std::sync::atomic::AtomicBool;

use image::RgbaImage;

use super::DevelopAction;
use crate::{
    catalog::VignetteRecipe,
    rendering::develop::{actions, check, linear_to_srgb, srgb_to_linear},
};

pub(crate) struct Vignette {
    parameters: VignetteRecipe,
}

impl Vignette {
    pub(crate) fn new(parameters: VignetteRecipe) -> Self {
        Self { parameters }
    }
}

fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low).max(1e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

impl DevelopAction for Vignette {
    fn action_mask(&self) -> u64 {
        actions::VIGNETTE
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        let amount = finite_or_zero(self.parameters.amount).clamp(-100.0, 100.0) / 100.0;
        if amount == 0.0 || image.width() == 0 || image.height() == 0 {
            return Ok(());
        }
        let cx = (image.width() as f32 - 1.0) * 0.5;
        let cy = (image.height() as f32 - 1.0) * 0.5;
        let midpoint = finite_or_zero(self.parameters.midpoint).clamp(0.0, 100.0) / 100.0;
        let feather = finite_or_zero(self.parameters.feather).clamp(0.0, 100.0) / 100.0;
        let roundness = finite_or_zero(self.parameters.roundness).clamp(-100.0, 100.0) / 100.0;

        // Lightroom Roundness maps [-100, 0] from rounded rectangle (convex
        // superellipse exponent 5 -> 2) to frame-fitting oval (exponent 2), and
        // [0, +100] from frame-fitting oval toward circular (equal pixel axes).
        let exponent = if roundness < 0.0 {
            2.0 + (-roundness) * 3.0
        } else {
            2.0
        };
        let circle_blend = roundness.max(0.0);
        let max_half = cx.max(cy).max(0.5);
        let scale_x = cx.max(0.5) * (1.0 - circle_blend) + max_half * circle_blend;
        let scale_y = cy.max(0.5) * (1.0 - circle_blend) + max_half * circle_blend;
        let corner_x = cx / scale_x;
        let corner_y = cy / scale_y;
        let corner_radius = (corner_x.powf(exponent) + corner_y.powf(exponent))
            .powf(1.0 / exponent)
            .max(1e-5);

        let inner = (midpoint * (1.0 - 0.55 * feather)).clamp(0.0, 0.98);
        let outer = (midpoint + (1.0 - midpoint) * feather)
            .max(inner + 0.01)
            .min(1.0);
        for y in 0..image.height() {
            if y % 16 == 0 {
                check(cancelled)?;
            }
            let ny = ((y as f32 - cy).abs() / scale_y).max(0.0);
            let ny_p = ny.powf(exponent);
            for x in 0..image.width() {
                let nx = ((x as f32 - cx).abs() / scale_x).max(0.0);
                let radius = ((nx.powf(exponent) + ny_p).powf(1.0 / exponent) / corner_radius)
                    .clamp(0.0, 1.0);
                let mask = smoothstep(inner, outer, radius);
                if mask <= 0.0 {
                    continue;
                }
                let pixel = image.get_pixel_mut(x, y);
                if amount < 0.0 {
                    // Lightroom's default Post-Crop Vignette style is Highlight
                    // Priority: darkens corners smoothly while gently preserving
                    // bright border highlights from turning muddy gray.
                    let base_stops = amount * 2.2 * mask;
                    let lin = [
                        srgb_to_linear(pixel[0]),
                        srgb_to_linear(pixel[1]),
                        srgb_to_linear(pixel[2]),
                    ];
                    let luma =
                        (0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]).clamp(0.0, 1.0);
                    let highlight_protect = 1.0 - 0.35 * luma.powf(1.5);
                    let gain = 2.0_f32.powf(base_stops * highlight_protect);
                    for channel in 0..3 {
                        pixel[channel] = linear_to_srgb(lin[channel] * gain);
                    }
                } else {
                    let lift = (amount * mask).clamp(0.0, 1.0);
                    for channel in 0..3 {
                        let lin = srgb_to_linear(pixel[channel]);
                        pixel[channel] = linear_to_srgb(lin + (1.0 - lin) * lift);
                    }
                }
            }
        }
        Ok(())
    }
}
