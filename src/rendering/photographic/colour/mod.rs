use std::sync::atomic::AtomicBool;

use image::RgbImage;
use rayon::prelude::*;

use super::{PhotographicSettings, check_cancelled, tone_mapping};
use crate::rendering::srgb::LinearToSrgbLut;

#[cfg(test)]
use super::exposure::exposure_multiplier;

const PARALLEL_PIXEL_THRESHOLD: usize = 16_384;
const CHUNK_PIXELS: usize = 4096;

#[derive(Default, Copy, Clone)]
pub(super) struct ColourToneOptions<'a> {
    dng_profile_tone_curve: Option<&'a crate::rendering::decoded::DngToneCurve>,
    parametric_curve: Option<[f32; 4]>,
}

impl<'a> ColourToneOptions<'a> {
    pub(super) fn with_dng_profile_tone_curve(
        mut self,
        curve: Option<&'a crate::rendering::decoded::DngToneCurve>,
    ) -> Self {
        self.dng_profile_tone_curve = curve;
        self
    }

    pub(super) fn with_parametric_curve(mut self, controls: Option<[f32; 4]>) -> Self {
        self.parametric_curve = controls;
        self
    }
}

#[cfg(test)]
pub(super) fn render_linear_rgb(
    width: u32,
    height: u32,
    pixels: Vec<[f32; 3]>,
    settings: &PhotographicSettings,
    cancelled: &AtomicBool,
) -> Result<(RgbImage, f32), String> {
    let automatic = exposure_multiplier(&pixels, settings.auto_exposure, cancelled)?;
    render_linear_rgb_with_exposure(
        width,
        height,
        pixels,
        settings,
        automatic,
        ColourToneOptions::default(),
        cancelled,
    )
}

pub(super) fn render_linear_rgb_with_exposure(
    width: u32,
    height: u32,
    pixels: Vec<[f32; 3]>,
    settings: &PhotographicSettings,
    automatic: f32,
    tone: ColourToneOptions<'_>,
    cancelled: &AtomicBool,
) -> Result<(RgbImage, f32), String> {
    check_cancelled(cancelled)?;
    let exposure = automatic * 2.0_f32.powf(settings.exposure_compensation_stops);
    let tone_mapper = settings.tone_mapper;
    let srgb_lut = LinearToSrgbLut::get();
    let parametric_lut = tone
        .parametric_curve
        .and_then(crate::rendering::develop::ParametricLut::from_controls);
    let dng_profile_tone_curve = tone.dng_profile_tone_curve;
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
            let exposed = [
                (pixel[0].max(0.0) * exposure).max(0.0),
                (pixel[1].max(0.0) * exposure).max(0.0),
                (pixel[2].max(0.0) * exposure).max(0.0),
            ];
            let mut mapped = if let Some(curve) = dng_profile_tone_curve {
                curve.map_rgb(exposed)
            } else {
                tone_mapping::map_rgb(tone_mapper, exposed)
            };
            // Evaluate Lightroom's post-Basic Parametric Tone Curve in
            // display-linear [0, 1] space so all four tonal zones (including
            // ParametricHighlights on bright sky/highlights) map consistently
            // with non-RAW renders.
            if let Some(ref lut) = parametric_lut {
                mapped = lut.apply_linear_rgb(mapped);
            }
            for c in 0..3 {
                dst[c] = srgb_lut.encode(mapped[c]);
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
