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
    width: u32,
    height: u32,
    pixels: Vec<[f32; 3]>,
}

impl LinearRgb {
    pub(super) fn new(width: u32, height: u32, pixels: Vec<[f32; 3]>) -> Self {
        Self {
            width,
            height,
            pixels,
        }
    }

    pub(super) fn width(&self) -> u32 {
        self.width
    }

    pub(super) fn height(&self) -> u32 {
        self.height
    }

    pub(super) fn pixels(&self) -> &[[f32; 3]] {
        &self.pixels
    }

    pub(super) fn pixels_mut(&mut self) -> &mut Vec<[f32; 3]> {
        &mut self.pixels
    }

    pub(super) fn into_parts(self) -> (u32, u32, Vec<[f32; 3]>) {
        (self.width, self.height, self.pixels)
    }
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
    let valid = |v: f32| v.is_finite() && v >= 1e-6;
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

fn has_valid_3ch_wb(wb_coeffs: [f32; 4]) -> bool {
    wb_coeffs[..3].iter().all(|&v| v.is_finite() && v >= 1e-6)
}

fn normalized_cam_neutral(wb: [f32; 4]) -> Option<[f32; 3]> {
    let inv = [wb[0].recip(), wb[1].recip(), wb[2].recip()];
    let max_n = inv[0].max(inv[1]).max(inv[2]);
    if !max_n.is_finite() || max_n <= 0.0 {
        return None;
    }
    Some([inv[0] / max_n, inv[1] / max_n, inv[2] / max_n])
}

const IDENTITY_CAM2RGB: [[f32; 4]; 3] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// Linear CIE XYZ (D65) to linear sRGB (Rec.709) matrix.
const XYZ_D65_TO_SRGB: [[f32; 3]; 3] = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266, 1.876_010_8, 0.041_556],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];

/// Bradford cone-response matrix (`M_BFD`) and its exact inverse.
const BRADFORD_M: [[f32; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];
const BRADFORD_M_INV: [[f32; 3]; 3] = [
    [0.986_992_9, -0.147_054_3, 0.159_962_7],
    [0.432_305_3, 0.518_360_3, 0.049_291_2],
    [-0.008_528_7, 0.040_042_8, 0.968_486_7],
];

const XYZ_D65_WHITE: [f32; 3] = [0.950_47, 1.0, 1.088_83];

#[inline]
fn inv_mat3(m: [[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if !det.is_finite() || det.abs() < 1e-8 {
        return None;
    }
    let inv_det = det.recip();
    Some([
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * inv_det,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv_det,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv_det,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * inv_det,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv_det,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv_det,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * inv_det,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv_det,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv_det,
        ],
    ])
}

#[inline]
fn mul_mat3(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0_f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

#[inline]
fn mul_mat3_vec(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Estimates the correlated color temperature (Kelvin) of `raw.wb_coeffs` via
/// DNG Specification §6 iterative `CameraNeutral -> XYZ -> CCT` convergence so
/// dual-illuminant RAWs (e.g. `Illuminant::A` + `Illuminant::D65`) interpolate
/// their `ColorMatrix` to the scene's actual lighting instead of hardcoding D65.
fn estimate_wb_temperature(raw: &rawler::RawImage, wb: [f32; 4]) -> Option<f32> {
    if raw.color_matrix.len() < 2 {
        return None;
    }
    let cam_neutral = normalized_cam_neutral(wb)?;
    let mut cct = 5_000.0_f32;
    for _ in 0..5 {
        let matrix = super::white_balance::interpolated_color_matrix(raw, cct)?;
        if matrix.len() != 9 || !matrix.iter().all(|v| v.is_finite()) {
            return None;
        }
        let inv = inv_mat3([
            [matrix[0], matrix[1], matrix[2]],
            [matrix[3], matrix[4], matrix[5]],
            [matrix[6], matrix[7], matrix[8]],
        ])?;
        let xyz = mul_mat3_vec(inv, cam_neutral);
        if xyz[0] < 0.0 || xyz[1] <= 1e-6 || xyz[2] < 0.0 {
            return None;
        }
        let sum = xyz[0] + xyz[1] + xyz[2];
        if !sum.is_finite() || sum <= 1e-6 {
            return None;
        }
        let cx = xyz[0] / sum;
        let cy = xyz[1] / sum;
        // McCamy's formula is only physically valid strictly above its
        // epicenter (y_e = 0.1858) and within its monotonic n-range [-1.8, 1.28].
        if cy <= 0.19 {
            return None;
        }
        let n = (cx - 0.3320) / (cy - 0.1858);
        if !n.is_finite() || !(-1.8..=1.28).contains(&n) {
            return None;
        }
        let raw_cct = -449.0 * n.powi(3) + 3_525.0 * n.powi(2) - 6_823.3 * n + 5_520.33;
        if !raw_cct.is_finite() {
            return None;
        }
        let next = raw_cct.clamp(2_000.0, 25_000.0);
        if (next - cct).abs() < 1.0 {
            cct = next;
            break;
        }
        cct = next;
    }
    Some(cct)
}

/// Computes the exact DNG Specification §6 `cam_wb -> linear sRGB (D65)` matrix
/// using Bradford chromatic adaptation from the scene's white point (`inv(CM) *
/// cam_neutral`) to D65, folding `diag(cam_neutral) / Y_scene` so WB-scaled
/// neutrals `[1, 1, 1]` map to `[1, 1, 1]` with zero exposure shift.
fn build_dng_bradford_cam2rgb(cm: &[f32], wb: [f32; 4]) -> Option<[[f32; 4]; 3]> {
    if cm.len() != 9 || !cm.iter().all(|v| v.is_finite()) {
        return None;
    }
    let cam2xyz = inv_mat3([
        [cm[0], cm[1], cm[2]],
        [cm[3], cm[4], cm[5]],
        [cm[6], cm[7], cm[8]],
    ])?;
    let cam_neutral = normalized_cam_neutral(wb)?;
    let xyz_scene = mul_mat3_vec(cam2xyz, cam_neutral);
    let y_scene = xyz_scene[1];
    if !xyz_scene.iter().all(|v| v.is_finite())
        || xyz_scene[0] <= 1e-5
        || y_scene <= 1e-5
        || xyz_scene[2] <= 1e-5
    {
        return None;
    }
    let xyz_scene_norm = [xyz_scene[0] / y_scene, 1.0, xyz_scene[2] / y_scene];
    let cone_src = mul_mat3_vec(BRADFORD_M, xyz_scene_norm);
    let cone_dst = mul_mat3_vec(BRADFORD_M, XYZ_D65_WHITE);
    // Require strictly positive, physically plausible LMS cone responses so
    // extreme out-of-locus WB sliders (e.g. 2500 K + Tint +100) cannot flip a
    // cone channel's sign or explode chromatic adaptation gains.
    if cone_src.iter().any(|&v| !v.is_finite() || v < 0.05) {
        return None;
    }
    let diag_b = [
        [cone_dst[0] / cone_src[0], 0.0, 0.0],
        [0.0, cone_dst[1] / cone_src[1], 0.0],
        [0.0, 0.0, cone_dst[2] / cone_src[2]],
    ];
    let adapt = mul_mat3(BRADFORD_M_INV, mul_mat3(diag_b, BRADFORD_M));
    let diag_n = [
        [cam_neutral[0] / y_scene, 0.0, 0.0],
        [0.0, cam_neutral[1] / y_scene, 0.0],
        [0.0, 0.0, cam_neutral[2] / y_scene],
    ];
    let m = mul_mat3(XYZ_D65_TO_SRGB, mul_mat3(adapt, mul_mat3(cam2xyz, diag_n)));
    if !m.iter().flatten().all(|v| v.is_finite() && v.abs() < 5.0)
        || m[0][0] <= 0.0
        || m[1][1] <= 0.0
        || m[2][2] <= 0.0
    {
        return None;
    }
    Some([
        [m[0][0], m[0][1], m[0][2], 0.0],
        [m[1][0], m[1][1], m[1][2], 0.0],
        [m[2][0], m[2][1], m[2][2], 0.0],
    ])
}

fn build_cam2rgb(raw: &rawler::RawImage) -> [[f32; 4]; 3] {
    let valid_wb = has_valid_3ch_wb(raw.wb_coeffs);
    if valid_wb {
        let wb = effective_wb(raw.wb_coeffs, 3);
        let selected = estimate_wb_temperature(raw, wb)
            .and_then(|cct| super::white_balance::interpolated_color_matrix(raw, cct))
            .filter(|m| matches!(m.len(), 9 | 12) && m.iter().all(|v| v.is_finite()));
        if let Some(ref cm) = selected
            && let Some(dng_cam2rgb) = build_dng_bradford_cam2rgb(cm, wb)
        {
            return dng_cam2rgb;
        }
    }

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
    if valid_wb && raw.color_matrix.len() < 2 {
        let wb = effective_wb(raw.wb_coeffs, 3);
        if let Some(dng_cam2rgb) = build_dng_bradford_cam2rgb(&matrix, wb) {
            return dng_cam2rgb;
        }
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
