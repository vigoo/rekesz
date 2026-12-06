use std::sync::{Arc, atomic::AtomicBool};

use rawler::{
    RawImageData,
    imgop::{
        chromatic_adaption::adapt_bradford,
        develop::{Intermediate, ProcessingStep, RawDevelop},
        matrix::{multiply, normalize, pseudo_inverse, transform_1d},
        xyz::{Illuminant, SRGB_TO_XYZ_D65},
    },
    rawimage::RawPhotometricInterpretation,
};
use rayon::prelude::*;

use super::check_cancelled;

const PARALLEL_PIXEL_THRESHOLD: usize = 16_384;
const CHUNK_PIXELS: usize = 4096;

pub(super) struct LinearRgb {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 3]>,
}

/// Runs the Rawler demosaic/geometry stages and then performs unclamped
/// white-balance + camera-to-linear-sRGB calibration.
///
/// Stopping Rawler before `ProcessingStep::Calibrate` avoids Rawler's
/// `clip_euclidean_norm_avg`, which discontinuously desaturates every pixel
/// where a single post-WB channel crosses `1.0` (causing sharp white blobs
/// around suns/highlights and chopping off HDR skin/sky headroom before
/// scene-linear exposure, highlight recovery, and ACES tone mapping).
pub(super) fn develop_linear(
    raw: &rawler::RawImage,
    cancelled: &Arc<AtomicBool>,
) -> Result<LinearRgb, String> {
    let develop = RawDevelop::new_with(&[
        ProcessingStep::Rescale,
        ProcessingStep::Demosaic,
        ProcessingStep::FujiRotate,
        ProcessingStep::CropActiveArea,
        ProcessingStep::CropDefault,
    ]);
    let token = rawler::cancel::CancellationToken::from_atomic(cancelled.clone());
    let intermediate = develop
        .develop_intermediate_cancellable(raw, &token)
        .map_err(|error| error.to_string())?;
    calibrate_linear_rgb(raw, intermediate, cancelled)
}

fn calibrate_linear_rgb(
    raw: &rawler::RawImage,
    intermediate: Intermediate,
    cancelled: &AtomicBool,
) -> Result<LinearRgb, String> {
    check_cancelled(cancelled)?;
    let reconstruct_highlights = matches!(raw.data, RawImageData::Integer(_))
        && matches!(raw.photometric, RawPhotometricInterpretation::Cfa(_));
    let (width, height, pixels) = match intermediate {
        Intermediate::Monochrome(pixels) => {
            let mut converted = Vec::with_capacity(pixels.data.len());
            for (index, value) in pixels.data.into_iter().enumerate() {
                if index % 4096 == 0 {
                    check_cancelled(cancelled)?;
                }
                let v = if value.is_finite() {
                    value.max(0.0)
                } else {
                    0.0
                };
                converted.push([v, v, v]);
            }
            (pixels.width as u32, pixels.height as u32, converted)
        }
        Intermediate::ThreeColor(pixels) => {
            let cam2rgb = build_cam2rgb(raw);
            let wb = effective_wb(raw.wb_coeffs, 3);
            let converted =
                calibrate_3ch(&pixels.data, wb, cam2rgb, reconstruct_highlights, cancelled)?;
            (pixels.width as u32, pixels.height as u32, converted)
        }
        Intermediate::FourColor(pixels) => {
            let cam2rgb = build_cam2rgb(raw);
            let wb = effective_wb(raw.wb_coeffs, 4);
            let converted =
                calibrate_4ch(&pixels.data, wb, cam2rgb, reconstruct_highlights, cancelled)?;
            (pixels.width as u32, pixels.height as u32, converted)
        }
    };
    Ok(LinearRgb {
        width,
        height,
        pixels,
    })
}

fn effective_wb(wb_coeffs: [f32; 4], channels: usize) -> [f32; 4] {
    let valid = |v: f32| v.is_finite() && v > 0.0;
    if !valid(wb_coeffs[0]) || !valid(wb_coeffs[1]) || !valid(wb_coeffs[2]) {
        return [1.0, 1.0, 1.0, 1.0];
    }
    let ch3 = if channels >= 4 {
        if valid(wb_coeffs[3]) {
            wb_coeffs[3]
        } else {
            wb_coeffs[1]
        }
    } else {
        1.0
    };
    [wb_coeffs[0], wb_coeffs[1], wb_coeffs[2], ch3]
}

const IDENTITY_CAM2RGB: [[f32; 4]; 3] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

fn build_cam2rgb(raw: &rawler::RawImage) -> [[f32; 4]; 3] {
    let (illu, matrix) = raw
        .color_matrix_find_first([
            Illuminant::D65,
            Illuminant::Daylight,
            Illuminant::Flash,
            Illuminant::D55,
            Illuminant::D75,
            Illuminant::D50,
            Illuminant::C,
            Illuminant::B,
            Illuminant::A,
            Illuminant::Tungsten,
            Illuminant::IsoStudioTungsten,
        ])
        .unwrap_or_else(|| {
            (
                Illuminant::D65,
                vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            )
        });
    if !matches!(matrix.len(), 9 | 12) || !matrix.iter().all(|v| v.is_finite()) {
        return IDENTITY_CAM2RGB;
    }
    // `rawler::imgop::chromatic_adaption::adapt_bradford` panics with `todo!()`
    // on `Tungsten`/`IsoStudioTungsten`; both share Standard Illuminant A's
    // 2856 K white point.
    let bradford_src = match illu {
        Illuminant::Tungsten | Illuminant::IsoStudioTungsten => Illuminant::A,
        other => other,
    };
    let d65_matrix = if bradford_src == Illuminant::D65 || matrix.len() != 9 {
        matrix
    } else if let Some(mat3) = transform_1d::<3, 3>(&matrix) {
        adapt_bradford(&bradford_src, &Illuminant::D65, &mat3)
            .as_flattened()
            .to_vec()
    } else {
        matrix
    };
    let mut xyz2cam = [[0.0_f32; 3]; 4];
    let components = (d65_matrix.len() / 3).min(4);
    for (row_idx, row) in xyz2cam.iter_mut().enumerate().take(components) {
        row[0] = d65_matrix[row_idx * 3];
        row[1] = d65_matrix[row_idx * 3 + 1];
        row[2] = d65_matrix[row_idx * 3 + 2];
    }
    let rgb2cam = normalize(multiply(&xyz2cam, &SRGB_TO_XYZ_D65));
    let cam2rgb = pseudo_inverse(rgb2cam);
    if cam2rgb.iter().flatten().all(|v| v.is_finite()) {
        cam2rgb
    } else {
        IDENTITY_CAM2RGB
    }
}

#[inline]
fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sanitize_channel(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Applies white balance and `cam2rgb` without clipping scene-linear HDR
/// headroom `> 1.0`. For integer CFA RAWs, pixels whose *raw sensor* channels
/// actually hit saturation (`>= 0.92`) receive smooth neutral highlight
/// reconstruction so clipped sun/cloud cores stay crisp white rather than
/// magenta, while unclipped golden halos and float/HDR RAW headroom retain
/// full linear range and chromaticity.
#[inline]
fn map_unclamped_3ch(
    pix: [f32; 3],
    wb: [f32; 4],
    cam2rgb: [[f32; 4]; 3],
    reconstruct_highlights: bool,
) -> [f32; 3] {
    let r0 = sanitize_channel(pix[0]);
    let g0 = sanitize_channel(pix[1]);
    let b0 = sanitize_channel(pix[2]);
    let mut r = r0 * wb[0];
    let mut g = g0 * wb[1];
    let mut b = b0 * wb[2];

    if reconstruct_highlights {
        // If the green sensor channel clipped at white level while both red and
        // blue also rose above green, lift green smoothly toward min(r, b) to
        // prevent magenta clipping on blown highlights without desaturating
        // unclipped warm sunsets (where b << g).
        let g_clip = smoothstep(0.92, 0.995, g0);
        if g_clip > 0.0 {
            let floor_rb = r.min(b);
            if floor_rb > g {
                g += (floor_rb - g) * g_clip;
            }
        }
        // If all 3 sensor channels hit saturation (e.g. direct sun core), blend
        // smoothly toward neutral white at the maximum WB channel radiance.
        let all_clip = smoothstep(0.92, 0.995, r0.min(g0).min(b0));
        if all_clip > 0.0 {
            let peak = r.max(g).max(b);
            r += (peak - r) * all_clip;
            g += (peak - g) * all_clip;
            b += (peak - b) * all_clip;
        }
    }

    [
        (cam2rgb[0][0] * r + cam2rgb[0][1] * g + cam2rgb[0][2] * b).max(0.0),
        (cam2rgb[1][0] * r + cam2rgb[1][1] * g + cam2rgb[1][2] * b).max(0.0),
        (cam2rgb[2][0] * r + cam2rgb[2][1] * g + cam2rgb[2][2] * b).max(0.0),
    ]
}

fn calibrate_3ch(
    src: &[[f32; 3]],
    wb: [f32; 4],
    cam2rgb: [[f32; 4]; 3],
    reconstruct_highlights: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<[f32; 3]>, String> {
    let mut out = vec![[0.0_f32; 3]; src.len()];
    let process_chunk =
        |(dst_chunk, src_chunk): (&mut [[f32; 3]], &[[f32; 3]])| -> Result<(), String> {
            check_cancelled(cancelled)?;
            for (dst, &pix) in dst_chunk.iter_mut().zip(src_chunk) {
                *dst = map_unclamped_3ch(pix, wb, cam2rgb, reconstruct_highlights);
            }
            Ok(())
        };
    if src.len() >= PARALLEL_PIXEL_THRESHOLD {
        out.par_chunks_mut(CHUNK_PIXELS)
            .zip(src.par_chunks(CHUNK_PIXELS))
            .try_for_each(process_chunk)?;
    } else {
        out.chunks_mut(CHUNK_PIXELS)
            .zip(src.chunks(CHUNK_PIXELS))
            .try_for_each(process_chunk)?;
    }
    Ok(out)
}

fn calibrate_4ch(
    src: &[[f32; 4]],
    wb: [f32; 4],
    cam2rgb: [[f32; 4]; 3],
    reconstruct_highlights: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<[f32; 3]>, String> {
    let mut out = vec![[0.0_f32; 3]; src.len()];
    let process_chunk =
        |(dst_chunk, src_chunk): (&mut [[f32; 3]], &[[f32; 4]])| -> Result<(), String> {
            check_cancelled(cancelled)?;
            for (dst, &pix) in dst_chunk.iter_mut().zip(src_chunk) {
                let s = [
                    sanitize_channel(pix[0]),
                    sanitize_channel(pix[1]),
                    sanitize_channel(pix[2]),
                    sanitize_channel(pix[3]),
                ];
                let mut ch = [s[0] * wb[0], s[1] * wb[1], s[2] * wb[2], s[3] * wb[3]];
                if reconstruct_highlights {
                    let all_clip = smoothstep(0.92, 0.995, s[0].min(s[1]).min(s[2]).min(s[3]));
                    if all_clip > 0.0 {
                        let peak = ch[0].max(ch[1]).max(ch[2]).max(ch[3]);
                        for c in &mut ch {
                            *c += (peak - *c) * all_clip;
                        }
                    }
                }
                *dst = [
                    (cam2rgb[0][0] * ch[0]
                        + cam2rgb[0][1] * ch[1]
                        + cam2rgb[0][2] * ch[2]
                        + cam2rgb[0][3] * ch[3])
                        .max(0.0),
                    (cam2rgb[1][0] * ch[0]
                        + cam2rgb[1][1] * ch[1]
                        + cam2rgb[1][2] * ch[2]
                        + cam2rgb[1][3] * ch[3])
                        .max(0.0),
                    (cam2rgb[2][0] * ch[0]
                        + cam2rgb[2][1] * ch[1]
                        + cam2rgb[2][2] * ch[2]
                        + cam2rgb[2][3] * ch[3])
                        .max(0.0),
                ];
            }
            Ok(())
        };
    if src.len() >= PARALLEL_PIXEL_THRESHOLD {
        out.par_chunks_mut(CHUNK_PIXELS)
            .zip(src.par_chunks(CHUNK_PIXELS))
            .try_for_each(process_chunk)?;
    } else {
        out.chunks_mut(CHUNK_PIXELS)
            .zip(src.chunks(CHUNK_PIXELS))
            .try_for_each(process_chunk)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
