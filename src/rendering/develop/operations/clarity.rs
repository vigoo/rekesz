use std::sync::atomic::{AtomicBool, Ordering};

use image::RgbaImage;

use super::DevelopAction;
use super::log_detail::{srgb_to_linear_table, to_image_error};
use crate::rendering::develop::{actions, check, linear_to_srgb};
use crate::rendering::presence as core;

pub(crate) struct Clarity {
    amount: f32,
}

impl Clarity {
    pub(crate) fn new(amount: f32) -> Self {
        Self { amount }
    }
}

impl DevelopAction for Clarity {
    fn action_mask(&self) -> u64 {
        actions::CLARITY
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        check(cancelled)?;
        if !self.amount.is_finite() || self.amount == 0.0 {
            return Ok(());
        }
        self.apply_inner(image, cancelled).map_err(to_image_error)
    }
}

impl Clarity {
    fn apply_inner(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> Result<(), String> {
        let width = image.width() as usize;
        let height = image.height() as usize;
        if width == 0 || height == 0 {
            return Ok(());
        }
        let table = srgb_to_linear_table();
        let mut pixels: Vec<[f32; 3]> = Vec::with_capacity(width.saturating_mul(height));
        for (index, pixel) in image.pixels().enumerate() {
            if index % 16_384 == 0 && cancelled.load(Ordering::Acquire) {
                return Err("presence operator cancelled".to_owned());
            }
            pixels.push([
                table[pixel[0] as usize],
                table[pixel[1] as usize],
                table[pixel[2] as usize],
            ]);
        }
        core::apply_clarity(
            &mut pixels,
            width,
            height,
            self.amount,
            display_tone,
            cancelled,
        )?;
        for (index, pixel) in image.pixels_mut().enumerate() {
            if index % 16_384 == 0 && cancelled.load(Ordering::Acquire) {
                return Err("presence operator cancelled".to_owned());
            }
            let value = pixels[index];
            for channel in 0..3 {
                pixel[channel] = linear_to_srgb(value[channel]);
            }
        }
        Ok(())
    }
}

fn display_tone(luma: f32) -> f32 {
    luma
}
