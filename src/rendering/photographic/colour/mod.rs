use std::sync::atomic::AtomicBool;

use image::RgbImage;
use rayon::prelude::*;

use super::{PhotographicSettings, check_cancelled, tone_mapping};
use crate::rendering::srgb::LinearToSrgbLut;

#[cfg(test)]
use super::exposure::exposure_multiplier;

const PARALLEL_PIXEL_THRESHOLD: usize = 16_384;
const CHUNK_PIXELS: usize = 4096;

#[cfg(test)]
pub(super) fn render_linear_rgb(
    width: u32,
    height: u32,
    pixels: Vec<[f32; 3]>,
    settings: &PhotographicSettings,
    cancelled: &AtomicBool,
) -> Result<(RgbImage, f32), String> {
    let automatic = exposure_multiplier(&pixels, settings.auto_exposure, cancelled)?;
    render_linear_rgb_with_exposure(width, height, pixels, settings, automatic, None, cancelled)
}

pub(super) fn render_linear_rgb_with_exposure(
    width: u32,
    height: u32,
    pixels: Vec<[f32; 3]>,
    settings: &PhotographicSettings,
    automatic: f32,
    dng_profile_tone_curve: Option<&crate::rendering::decoded::DngToneCurve>,
    cancelled: &AtomicBool,
) -> Result<(RgbImage, f32), String> {
    check_cancelled(cancelled)?;
    let exposure = automatic * 2.0_f32.powf(settings.exposure_compensation_stops);
    let tone_mapper = settings.tone_mapper;
    let srgb_lut = LinearToSrgbLut::get();
    let byte_len = pixels.len().saturating_mul(3);
    let mut bytes = vec![0_u8; byte_len];

    let encode_chunk = |(dst_chunk, src_chunk): (&mut [u8], &[[f32; 3]])| -> Result<(), String> {
        check_cancelled(cancelled)?;
        for (dst, pixel) in dst_chunk
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(src_chunk.iter())
        {
            if let Some(curve) = dng_profile_tone_curve {
                let exposed = [
                    (pixel[0].max(0.0) * exposure).max(0.0),
                    (pixel[1].max(0.0) * exposure).max(0.0),
                    (pixel[2].max(0.0) * exposure).max(0.0),
                ];
                let mapped = curve.map_rgb(exposed);
                for c in 0..3 {
                    dst[c] = srgb_lut.encode(mapped[c]);
                }
            } else {
                for c in 0..3 {
                    let linear = (pixel[c].max(0.0) * exposure).max(0.0);
                    let mapped = tone_mapping::map(tone_mapper, linear);
                    dst[c] = srgb_lut.encode(mapped);
                }
            }
        }
        Ok(())
    };

    if pixels.len() >= PARALLEL_PIXEL_THRESHOLD {
        bytes
            .par_chunks_mut(CHUNK_PIXELS * 3)
            .zip(pixels.par_chunks(CHUNK_PIXELS))
            .try_for_each(encode_chunk)?;
    } else {
        bytes
            .chunks_mut(CHUNK_PIXELS * 3)
            .zip(pixels.chunks(CHUNK_PIXELS))
            .try_for_each(encode_chunk)?;
    }

    let image = RgbImage::from_raw(width, height, bytes)
        .ok_or_else(|| format!("rendered RGB buffer length does not match {width}x{height}"))?;
    Ok((image, automatic.log2()))
}

#[cfg(test)]
mod tests;
