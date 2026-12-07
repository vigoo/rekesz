//! Neutral data boundary between source decoding, caching, and photographic processing.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use image::DynamicImage;
use rayon::prelude::*;

use super::{AppliedPhotographicTransform, FaceTransform, SourcePipeline};

/// Decoded pixel payload separating raster sources from scene-linear RAW data
/// so the two states cannot coexist with placeholder buffers.
pub(super) enum DecodedPayload {
    Raster {
        image: DynamicImage,
        photographic: Option<AppliedPhotographicTransform>,
    },
    Raw(Box<DecodedRaw>),
}

pub(super) struct DecodedSource {
    payload: DecodedPayload,
    source_dimensions: (u32, u32),
    source_pipeline: SourcePipeline,
    orientation_applied: Option<u8>,
    face_transform: FaceTransform,
}

impl DecodedSource {
    pub(super) fn raster(
        image: DynamicImage,
        source_dimensions: (u32, u32),
        source_pipeline: SourcePipeline,
        orientation_applied: Option<u8>,
        face_transform: FaceTransform,
    ) -> Self {
        Self {
            payload: DecodedPayload::Raster {
                image,
                photographic: None,
            },
            source_dimensions,
            source_pipeline,
            orientation_applied,
            face_transform,
        }
    }

    pub(super) fn raw(raw: DecodedRaw) -> Self {
        let source_dimensions = raw.oriented_dimensions();
        let orientation_applied = raw.orientation().map(image::metadata::Orientation::to_exif);
        let face_transform = orientation_applied.map_or(FaceTransform::IDENTITY, |exif| {
            FaceTransform::orientation(exif)
        });
        Self {
            payload: DecodedPayload::Raw(Box::new(raw)),
            source_dimensions,
            source_pipeline: SourcePipeline::Raw,
            orientation_applied,
            face_transform,
        }
    }

    pub(super) fn source_dimensions(&self) -> (u32, u32) {
        self.source_dimensions
    }

    pub(super) fn source_pipeline(&self) -> SourcePipeline {
        self.source_pipeline
    }

    pub(super) fn orientation_applied(&self) -> Option<u8> {
        self.orientation_applied
    }

    pub(super) fn face_transform(&self) -> FaceTransform {
        self.face_transform
    }

    pub(super) fn is_raw(&self) -> bool {
        matches!(self.payload, DecodedPayload::Raw(_))
    }

    pub(super) fn raw_linear(&self) -> Option<&DecodedRaw> {
        match &self.payload {
            DecodedPayload::Raw(raw) => Some(raw.as_ref()),
            DecodedPayload::Raster { .. } => None,
        }
    }

    /// Consumes a raster payload without cloning when this `Arc` is uniquely
    /// owned, falling back to cloning when shared with the decoded-source cache.
    pub(super) fn into_raster(
        self: Arc<Self>,
    ) -> Option<(DynamicImage, Option<AppliedPhotographicTransform>)> {
        if self.is_raw() {
            return None;
        }
        match Arc::try_unwrap(self) {
            Ok(owned) => match owned.payload {
                DecodedPayload::Raster {
                    image,
                    photographic,
                } => Some((image, photographic)),
                DecodedPayload::Raw(_) => None,
            },
            Err(shared) => match &shared.payload {
                DecodedPayload::Raster {
                    image,
                    photographic,
                } => Some((image.clone(), *photographic)),
                DecodedPayload::Raw(_) => None,
            },
        }
    }

    #[cfg(test)]
    pub(super) fn raster_image(&self) -> Option<&DynamicImage> {
        match &self.payload {
            DecodedPayload::Raster { image, .. } => Some(image),
            DecodedPayload::Raw(_) => None,
        }
    }
}

/// Optional DNG container metadata parsed alongside a decoded RAW image.
#[derive(Clone, Default)]
pub(super) struct DngMetadata {
    /// Effective DNG baseline exposure (`BaselineExposure` + optional
    /// `BaselineExposureOffset`) in EV, when declared by the container.
    baseline_exposure: Option<f32>,
    /// DNG 1.6 `ProfileGainTableMap` (`0xCD2D`) spatially-varying tone-mapping
    /// gain table, when embedded by the camera/converter (e.g. Apple ProRAW,
    /// Pixel RAW, Samsung Expert RAW, HDR DNGs).
    gain_table_map: Option<DngGainTableMap>,
    /// DNG `ProfileToneCurve` (`0xC6FC`) linear `[0, 1] -> [0, 1]` profile
    /// tone curve, when embedded by the container.
    profile_tone_curve: Option<DngToneCurve>,
}

impl DngMetadata {
    pub(super) fn new(
        baseline_exposure: Option<f32>,
        gain_table_map: Option<DngGainTableMap>,
        profile_tone_curve: Option<DngToneCurve>,
    ) -> Self {
        Self {
            baseline_exposure,
            gain_table_map,
            profile_tone_curve,
        }
    }

    pub(super) fn baseline_exposure(&self) -> Option<f32> {
        self.baseline_exposure
    }

    pub(super) fn gain_table_map(&self) -> Option<&DngGainTableMap> {
        self.gain_table_map.as_ref()
    }

    pub(super) fn profile_tone_curve(&self) -> Option<&DngToneCurve> {
        self.profile_tone_curve.as_ref()
    }
}

#[derive(Clone)]
pub(super) struct DecodedRaw {
    raw: rawler::RawImage,
    orientation: Option<image::metadata::Orientation>,
    /// EXIF focal length in millimeters; selects the lens-correction
    /// profile entry.
    focal_length: Option<f32>,
    dng: DngMetadata,
}

impl DecodedRaw {
    pub(super) fn new(
        raw: rawler::RawImage,
        orientation: Option<image::metadata::Orientation>,
        focal_length: Option<f32>,
        dng: DngMetadata,
    ) -> Self {
        Self {
            raw,
            orientation,
            focal_length,
            dng,
        }
    }

    pub(super) fn raw(&self) -> &rawler::RawImage {
        &self.raw
    }

    pub(super) fn orientation(&self) -> Option<image::metadata::Orientation> {
        self.orientation
    }

    pub(super) fn focal_length(&self) -> Option<f32> {
        self.focal_length
    }

    pub(super) fn dng(&self) -> &DngMetadata {
        &self.dng
    }
}

/// Parsed DNG `ProfileToneCurve` (`0xC6FC`) piecewise-linear curve over linear
/// `[0, 1] -> [0, 1]`, applied with Adobe DNG SDK hue-preserving RGB mapping.
#[derive(Clone)]
pub(super) struct DngToneCurve {
    points: Arc<Vec<[f32; 2]>>,
}

impl DngToneCurve {
    pub(super) fn from_flat_pairs(values: &[f32]) -> Option<Self> {
        if values.len() < 4 || !values.len().is_multiple_of(2) || values.len() > 65_536 {
            return None;
        }
        let mut points = Vec::with_capacity(values.len() / 2);
        let mut prev_x = -1.0_f32;
        for &[x, y] in values.as_chunks::<2>().0 {
            if !x.is_finite() || !y.is_finite() || x < prev_x {
                return None;
            }
            prev_x = x;
            points.push([x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]);
        }
        Some(Self {
            points: Arc::new(points),
        })
    }

    pub(super) fn sample(&self, x: f32) -> f32 {
        let pts = self.points.as_slice();
        let last = pts[pts.len() - 1];
        if x.is_nan() || x <= pts[0][0] {
            return pts[0][1];
        }
        if !x.is_finite() || x >= last[0] {
            return last[1];
        }
        let idx = pts.partition_point(|p| p[0] <= x);
        let right = idx.min(pts.len() - 1);
        let left = right.saturating_sub(1);
        let dx = pts[right][0] - pts[left][0];
        if dx <= 1e-7 {
            return pts[right][1];
        }
        let t = ((x - pts[left][0]) / dx).clamp(0.0, 1.0);
        (pts[left][1] + (pts[right][1] - pts[left][1]) * t).clamp(0.0, 1.0)
    }

    /// Maps a linear RGB triple using Adobe DNG SDK's hue-preserving curve
    /// evaluation (min and max channels pass through the curve; the middle
    /// channel keeps its exact fractional position between them).
    pub(super) fn map_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        // Clamp channels into the curve domain [0, 1] first (handling +Inf -> 1
        // and NaN/-Inf -> 0) so HDR highlights > 1.0 cannot distort the
        // middle-channel ratio and cause color-clipping shifts.
        let clamped = rgb.map(|c| {
            if c.is_nan() || c <= 0.0 {
                0.0
            } else if !c.is_finite() || c >= 1.0 {
                1.0
            } else {
                c
            }
        });
        let mut order = [0_usize, 1, 2];
        if clamped[order[0]] > clamped[order[1]] {
            order.swap(0, 1);
        }
        if clamped[order[1]] > clamped[order[2]] {
            order.swap(1, 2);
        }
        if clamped[order[0]] > clamped[order[1]] {
            order.swap(0, 1);
        }
        let min_v = clamped[order[0]];
        let mid_v = clamped[order[1]];
        let max_v = clamped[order[2]];
        let min_out = self.sample(min_v);
        let max_out = self.sample(max_v);
        let mid_out = if max_v - min_v > 1e-7 {
            min_out + (max_out - min_out) * ((mid_v - min_v) / (max_v - min_v))
        } else {
            min_out
        };
        let mut out = [0.0_f32; 3];
        out[order[0]] = min_out;
        out[order[1]] = mid_out.clamp(0.0, 1.0);
        out[order[2]] = max_out;
        out
    }
}

/// Parsed DNG 1.6 `ProfileGainTableMap` (`0xCD2D`) 3D lookup table
/// `(row, col, luminance_weight) -> linear gain`.
#[derive(Clone)]
pub(super) struct DngGainTableMap {
    pub(super) points_v: usize,
    pub(super) points_h: usize,
    pub(super) points_n: usize,
    pub(super) spacing_v: f64,
    pub(super) spacing_h: f64,
    pub(super) origin_v: f64,
    pub(super) origin_h: f64,
    pub(super) weights: [f32; 5],
    pub(super) gains: Arc<Vec<f32>>,
}

impl DngGainTableMap {
    /// Parses a big-endian DNG 1.6 `ProfileGainTableMap` binary payload.
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        const HEADER_LEN: usize = 64;
        const MAX_ENTRIES: usize = 4_000_000;
        if bytes.len() < HEADER_LEN {
            return None;
        }
        let read_u32 = |off: usize| -> u32 {
            u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        };
        let read_f32 = |off: usize| -> f32 { f32::from_bits(read_u32(off)) };
        let read_f64 = |off: usize| -> f64 {
            f64::from_be_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
                bytes[off + 5],
                bytes[off + 6],
                bytes[off + 7],
            ])
        };

        let points_v = read_u32(0) as usize;
        let points_h = read_u32(4) as usize;
        let spacing_v = read_f64(8);
        let spacing_h = read_f64(16);
        let origin_v = read_f64(24);
        let origin_h = read_f64(32);
        let points_n = read_u32(40) as usize;
        let weights = [
            read_f32(44),
            read_f32(48),
            read_f32(52),
            read_f32(56),
            read_f32(60),
        ];

        if points_v == 0
            || points_h == 0
            || points_n == 0
            || !spacing_v.is_finite()
            || !spacing_h.is_finite()
            || (points_v > 1 && spacing_v <= 0.0)
            || (points_h > 1 && spacing_h <= 0.0)
            || spacing_v < 0.0
            || spacing_h < 0.0
            || !origin_v.is_finite()
            || !origin_h.is_finite()
            || !weights.iter().all(|w| w.is_finite())
        {
            return None;
        }
        let total = points_v.checked_mul(points_h)?.checked_mul(points_n)?;
        if total > MAX_ENTRIES {
            return None;
        }
        let payload_bytes = total.checked_mul(4)?;
        let end = HEADER_LEN.checked_add(payload_bytes)?;
        if bytes.len() < end {
            return None;
        }
        let mut gains = Vec::with_capacity(total);
        for &chunk in bytes[HEADER_LEN..end].as_chunks::<4>().0 {
            let value = f32::from_be_bytes(chunk);
            if !value.is_finite() || value < 0.0 {
                return None;
            }
            gains.push(value);
        }
        Some(Self {
            points_v,
            points_h,
            points_n,
            spacing_v,
            spacing_h,
            origin_v,
            origin_h,
            weights,
            gains: Arc::new(gains),
        })
    }

    /// Applies `exposure_scale` (from `BaselineExposure`) followed by the
    /// trilinearly interpolated gain table to scene-linear RGB pixels in-place.
    pub(super) fn apply_with_exposure(
        &self,
        pixels: &mut [[f32; 3]],
        width: u32,
        height: u32,
        exposure_scale: f32,
        cancelled: &AtomicBool,
    ) -> Result<(), String> {
        let w = width as usize;
        let h = height as usize;
        if w == 0 || h == 0 || pixels.len() != w.saturating_mul(h) {
            return Ok(());
        }
        let max_v = (self.points_v - 1) as f64;
        let max_h = (self.points_h - 1) as f64;
        let max_n = (self.points_n - 1) as f32;
        let stride_h = self.points_n;
        let stride_v = self.points_h * self.points_n;
        let gains = self.gains.as_slice();
        let weights = self.weights;
        let inv_h = 1.0 / h as f64;
        let inv_w = 1.0 / w as f64;

        let process_row = |(y, row): (usize, &mut [[f32; 3]])| -> Result<(), String> {
            if y % 16 == 0 && cancelled.load(Ordering::Acquire) {
                return Err("DNG gain table map cancelled".to_owned());
            }
            let v = (y as f64 + 0.5) * inv_h;
            let fv = if self.points_v == 1 {
                0.0
            } else {
                ((v - self.origin_v) / self.spacing_v).clamp(0.0, max_v)
            };
            let v0 = (fv.floor() as usize).min(self.points_v - 1);
            let v1 = (v0 + 1).min(self.points_v - 1);
            let tv = (fv - v0 as f64) as f32;
            let row0 = v0 * stride_v;
            let row1 = v1 * stride_v;

            for (x, pixel) in row.iter_mut().enumerate() {
                let sanitize = |c: f32| {
                    let scaled = c * exposure_scale;
                    if scaled.is_finite() && scaled > 0.0 {
                        scaled
                    } else {
                        0.0
                    }
                };
                let r = sanitize(pixel[0]);
                let g = sanitize(pixel[1]);
                let b = sanitize(pixel[2]);

                let u = (x as f64 + 0.5) * inv_w;
                let fh = if self.points_h == 1 {
                    0.0
                } else {
                    ((u - self.origin_h) / self.spacing_h).clamp(0.0, max_h)
                };
                let h0 = (fh.floor() as usize).min(self.points_h - 1);
                let h1 = (h0 + 1).min(self.points_h - 1);
                let th = (fh - h0 as f64) as f32;

                let min_c = r.min(g).min(b);
                let max_c = r.max(g).max(b);
                let raw_weight = weights[0] * r
                    + weights[1] * g
                    + weights[2] * b
                    + weights[3] * min_c
                    + weights[4] * max_c;
                let weight = if raw_weight.is_finite() {
                    raw_weight.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let fn_idx = weight * max_n;
                let n0 = (fn_idx.floor() as usize).min(self.points_n - 1);
                let n1 = (n0 + 1).min(self.points_n - 1);
                let tn = fn_idx - n0 as f32;

                let c00 = row0 + h0 * stride_h;
                let c01 = row0 + h1 * stride_h;
                let c10 = row1 + h0 * stride_h;
                let c11 = row1 + h1 * stride_h;

                let g00 = gains[c00 + n0] + (gains[c00 + n1] - gains[c00 + n0]) * tn;
                let g01 = gains[c01 + n0] + (gains[c01 + n1] - gains[c01 + n0]) * tn;
                let g10 = gains[c10 + n0] + (gains[c10 + n1] - gains[c10 + n0]) * tn;
                let g11 = gains[c11 + n0] + (gains[c11 + n1] - gains[c11 + n0]) * tn;

                let top = g00 + (g01 - g00) * th;
                let bot = g10 + (g11 - g10) * th;
                let gain = top + (bot - top) * tv;

                pixel[0] = r * gain;
                pixel[1] = g * gain;
                pixel[2] = b * gain;
            }
            Ok(())
        };

        if pixels.len() >= 16_384 {
            pixels
                .par_chunks_exact_mut(w)
                .enumerate()
                .try_for_each(process_row)
        } else {
            pixels
                .chunks_exact_mut(w)
                .enumerate()
                .try_for_each(process_row)
        }
    }
}

impl DecodedRaw {
    pub(super) fn oriented_dimensions(&self) -> (u32, u32) {
        let width = self.raw.crop_area.map_or(self.raw.width, |area| area.d.w) as u32;
        let height = self.raw.crop_area.map_or(self.raw.height, |area| area.d.h) as u32;
        match self.orientation {
            Some(
                image::metadata::Orientation::Rotate90
                | image::metadata::Orientation::Rotate270
                | image::metadata::Orientation::Rotate90FlipH
                | image::metadata::Orientation::Rotate270FlipH,
            ) => (height, width),
            _ => (width, height),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::{DngGainTableMap, DngToneCurve};
    use test_r::test;

    fn build_gain_table_bytes(
        dims: (u32, u32, u32),
        spacing: (f64, f64),
        origin: (f64, f64),
        weights: [f32; 5],
        gains: &[f32],
    ) -> Vec<u8> {
        let (points_v, points_h, points_n) = dims;
        let (spacing_v, spacing_h) = spacing;
        let (origin_v, origin_h) = origin;
        let mut out = Vec::with_capacity(64 + gains.len() * 4);
        out.extend_from_slice(&points_v.to_be_bytes());
        out.extend_from_slice(&points_h.to_be_bytes());
        out.extend_from_slice(&spacing_v.to_be_bytes());
        out.extend_from_slice(&spacing_h.to_be_bytes());
        out.extend_from_slice(&origin_v.to_be_bytes());
        out.extend_from_slice(&origin_h.to_be_bytes());
        out.extend_from_slice(&points_n.to_be_bytes());
        for w in weights {
            out.extend_from_slice(&w.to_be_bytes());
        }
        for g in gains {
            out.extend_from_slice(&g.to_be_bytes());
        }
        out
    }

    #[test]
    fn dng_gain_table_map_parses_trilinear_and_1d_zero_spacing_tables() {
        // 1x1 spatial table with spacing 0.0 (permitted by DNG 1.6) and 2 luminance points.
        let bytes = build_gain_table_bytes(
            (1, 1, 2),
            (0.0, 0.0),
            (0.0, 0.0),
            [0.2126, 0.7152, 0.0722, 0.0, 0.0],
            &[2.0, 0.5],
        );
        let map = DngGainTableMap::parse(&bytes).expect("1x1 spacing=0 table should parse");
        let mut pixels = vec![[0.0, 0.0, 0.0], [0.5, 0.5, 0.5], [1.0, 1.0, 1.0]];
        map.apply_with_exposure(&mut pixels, 3, 1, 1.0, &AtomicBool::new(false))
            .unwrap();
        assert!((pixels[0][0] - 0.0).abs() < 1e-5);
        // At luma = 0.5, gain = lerp(2.0, 0.5, 0.5) = 1.25 -> 0.5 * 1.25 = 0.625.
        assert!((pixels[1][0] - 0.625).abs() < 1e-4, "{:?}", pixels[1]);
        // At luma = 1.0, gain = 0.5 -> 0.5.
        assert!((pixels[2][0] - 0.5).abs() < 1e-4, "{:?}", pixels[2]);

        // Rejects truncated, negative-gain, and zero-dim tables.
        assert!(DngGainTableMap::parse(&bytes[..63]).is_none());
        let bad_gain = build_gain_table_bytes((1, 1, 1), (0.0, 0.0), (0.0, 0.0), [0.0; 5], &[-1.0]);
        assert!(DngGainTableMap::parse(&bad_gain).is_none());
        let bad_spacing =
            build_gain_table_bytes((2, 1, 1), (0.0, 0.0), (0.0, 0.0), [0.0; 5], &[1.0, 1.0]);
        assert!(DngGainTableMap::parse(&bad_spacing).is_none());
    }

    #[test]
    fn dng_gain_table_map_handles_negative_weights_non_finite_pixels_and_cancellation() {
        let bytes = build_gain_table_bytes(
            (1, 1, 2),
            (0.0, 0.0),
            (0.0, 0.0),
            [0.0, 0.0, 0.0, -1.0, 1.0],
            &[1.0, 2.0],
        );
        let map = DngGainTableMap::parse(&bytes).unwrap();
        let mut pixels = vec![[f32::INFINITY, f32::NAN, -0.5], [0.2, 0.2, 0.7]];
        map.apply_with_exposure(&mut pixels, 2, 1, 1.0, &AtomicBool::new(false))
            .unwrap();
        assert!(pixels[0].iter().all(|c| c.is_finite() && *c >= 0.0));
        // weight = max - min = 0.5 -> gain = 1.5
        assert!((pixels[1][2] - 1.05).abs() < 1e-4, "{:?}", pixels[1]);

        let mut cancelled_pixels = vec![[0.5; 3]; 16];
        assert!(
            map.apply_with_exposure(&mut cancelled_pixels, 4, 4, 1.0, &AtomicBool::new(true))
                .is_err()
        );
    }

    #[test]
    fn dng_tone_curve_handles_hdr_highlights_infinities_and_channel_orderings() {
        let curve = DngToneCurve::from_flat_pairs(&[0.0, 0.0, 0.5, 0.3, 1.0, 0.9]).unwrap();
        assert_eq!(curve.sample(f32::NAN), 0.0);
        assert_eq!(curve.sample(f32::NEG_INFINITY), 0.0);
        assert_eq!(curve.sample(f32::INFINITY), 0.9);
        assert_eq!(curve.sample(2.5), 0.9);
        assert!((curve.sample(0.25) - 0.15).abs() < 1e-5);

        // HDR highlight [4.0, 0.9, 0.2] must clamp before hue ratio so mid
        // channel 0.9 stays high rather than collapsing toward 0.2.
        let hdr = curve.map_rgb([4.0, 0.9, 0.2]);
        assert!((hdr[0] - 0.9).abs() < 1e-5);
        assert!(hdr[1] > 0.75, "mid channel collapsed: {hdr:?}");
        assert!(hdr[2] < hdr[1] && hdr[1] < hdr[0]);

        // Rejects malformed curves.
        assert!(DngToneCurve::from_flat_pairs(&[0.0, 0.0]).is_none());
        assert!(DngToneCurve::from_flat_pairs(&[0.0, 0.0, 1.0]).is_none());
        assert!(DngToneCurve::from_flat_pairs(&[0.5, 0.5, 0.2, 0.2]).is_none());
        assert!(DngToneCurve::from_flat_pairs(&[0.0, f32::NAN, 1.0, 1.0]).is_none());
    }
}
