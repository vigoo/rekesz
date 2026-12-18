use std::{
    fs::File,
    io::Read,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use image::DynamicImage;

use super::decoding_error;
use crate::rendering::{
    SourcePipeline,
    decoded::{DecodedRaw, DecodedSource, DngMetadata},
};

const MAX_BUFFERED_RAW_BYTES: u64 = 128 * 1024 * 1024;
const RAW_READ_CHUNK_BYTES: usize = 2 * 1024 * 1024;
const MIN_RAW_READ_CHUNK_BYTES: usize = 64 * 1024;

/// Reads a RAW file sequentially into memory outside `shared_compute_pool()`
/// (with cancellation checks every chunk and `EINTR` retries) so disk I/O is
/// gated by `ResourceKind::DiskIo` instead of parking Rayon compute workers in
/// `mmap(MAP_POPULATE)`. Falls back to `RawSource::new` if the file exceeds
/// `max_bytes` (including while growing concurrently).
pub(super) fn read_raw_source(
    path: &Path,
    max_bytes: u64,
    cancelled: &AtomicBool,
) -> image::ImageResult<rawler::rawsource::RawSource> {
    use rawler::rawsource::RawSource;

    super::check_cancelled(cancelled)?;
    let limit = max_bytes.min(MAX_BUFFERED_RAW_BYTES);
    let mut file = File::open(path).map_err(|error| decoding_error(error.to_string()))?;
    let file_len = file
        .metadata()
        .map_err(|error| decoding_error(error.to_string()))?
        .len();
    if limit == 0 || file_len > limit {
        drop(file);
        return RawSource::new(path).map_err(|error| decoding_error(error.to_string()));
    }
    let capacity = usize::try_from(file_len).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    let chunk_len = capacity.clamp(MIN_RAW_READ_CHUNK_BYTES, RAW_READ_CHUNK_BYTES);
    let mut chunk = vec![0_u8; chunk_len];
    loop {
        super::check_cancelled(cancelled)?;
        let read = match file.read(&mut chunk) {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(decoding_error(error.to_string())),
        };
        if read == 0 {
            break;
        }
        if (bytes.len() as u64).saturating_add(read as u64) > limit {
            // File grew past the preload cap (or is a special file); drop heap
            // buffer and fall back to mmap.
            drop(bytes);
            drop(file);
            return RawSource::new(path).map_err(|error| decoding_error(error.to_string()));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    Ok(RawSource::new_from_shared_vec(Arc::new(bytes)).with_path(canonical))
}

pub(super) fn decode(
    path: &Path,
    preloaded: Option<rawler::rawsource::RawSource>,
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> image::ImageResult<DecodedSource> {
    if let Some(budget) = analysis_memory_budget {
        return decode_raw_for_analysis(path, preloaded, cancelled, budget).map_err(decoding_error);
    }
    decode_raw(path, preloaded, cancelled, None)
        .map(DecodedSource::raw)
        .map_err(decoding_error)
}

fn decode_raw_for_analysis(
    path: &Path,
    preloaded: Option<rawler::rawsource::RawSource>,
    cancelled: &Arc<AtomicBool>,
    budget: usize,
) -> Result<DecodedSource, String> {
    use rawler::{decoders::RawDecodeParams, rawsource::RawSource};

    let source = match preloaded {
        Some(source) => source,
        None => RawSource::new(path).map_err(|error| error.to_string())?,
    };
    check_cancelled(cancelled)?;
    let decoder = rawler::global_loader()
        .get_decoder(&source)
        .map_err(|error| error.to_string())?;
    let params = RawDecodeParams::default();
    let rawler_cancellation = rawler::cancel::CancellationToken::from_atomic(cancelled.clone());
    let metadata = decoder
        .raw_metadata(&source, &params)
        .map_err(|error| error.to_string())?;
    check_cancelled(cancelled)?;
    let probe = decoder
        .raw_image(&source, &params, true)
        .map_err(|error| error.to_string())?;
    let orientation = metadata
        .exif
        .orientation
        .and_then(|value| u8::try_from(value).ok())
        .or_else(|| u8::try_from(probe.orientation.to_u16()).ok())
        .and_then(image::metadata::Orientation::from_exif);
    let exif_code = orientation.map(|value| value.to_exif()).unwrap_or(1);
    let sensor_w = probe.width as u32;
    let sensor_h = probe.height as u32;
    let oriented_dims = if matches!(exif_code, 5..=8) {
        (sensor_h, sensor_w)
    } else {
        (sensor_w, sensor_h)
    };
    check_cancelled(cancelled)?;

    // Fast path for face analysis: camera RAWs (CR2/CR3/NEF/ARW/RAF/ORF/DNG)
    // embed a full-size or large JPEG preview. Using it avoids a full Bayer
    // demosaic (4-10x faster and <30 MiB peak RAM) while preserving exact
    // canonical face coordinates whenever aspect ratio and orientation match.
    if let Some(preview) = try_usable_raw_preview(
        &*decoder,
        &source,
        &params,
        (sensor_w, sensor_h),
        oriented_dims,
        orientation,
        exif_code,
    ) {
        let face_transform = orientation
            .map_or(crate::rendering::FaceTransform::IDENTITY, |value| {
                crate::rendering::FaceTransform::orientation(value.to_exif())
            });
        return Ok(DecodedSource::raster(
            preview,
            oriented_dims,
            SourcePipeline::Standard,
            orientation.map(|value| value.to_exif()),
            face_transform,
        ));
    }

    if !raw_decode_admitted(probe.width, probe.height, probe.cpp, Some(budget)) {
        return Err("RAW dimensions exceed the decoder allocation budget".into());
    }
    check_cancelled(cancelled)?;
    let raw = decoder
        .raw_image_cancellable(&source, &params, false, &rawler_cancellation)
        .map_err(|error| error.to_string())?;
    check_cancelled(cancelled)?;
    Ok(DecodedSource::raw(build_decoded_raw(
        &*decoder,
        &metadata,
        orientation,
        raw,
    )))
}

fn try_usable_raw_preview(
    decoder: &dyn rawler::decoders::Decoder,
    source: &rawler::rawsource::RawSource,
    params: &rawler::decoders::RawDecodeParams,
    sensor_dims: (u32, u32),
    oriented_dims: (u32, u32),
    orientation: Option<image::metadata::Orientation>,
    exif_code: u8,
) -> Option<DynamicImage> {
    // Only use embedded previews when orientation is identity or an
    // aspect-swapping 90°/270° transform where we can unambiguously tell
    // whether the embedded JPEG is already oriented.
    let swaps_axes = matches!(exif_code, 5..=8);
    if exif_code != 1 && !swaps_axes {
        return None;
    }
    let (sensor_w, sensor_h) = sensor_dims;
    let (oriented_w, oriented_h) = oriented_dims;
    if sensor_w == 0 || sensor_h == 0 || oriented_w == 0 || oriented_h == 0 {
        return None;
    }
    // For square sensors, 90°/270° rotation cannot be distinguished by aspect ratio.
    if swaps_axes && sensor_w == sensor_h {
        return None;
    }
    let mut preview = decoder
        .full_image(source, params)
        .ok()
        .flatten()
        .or_else(|| decoder.preview_image(source, params).ok().flatten())?;
    let (pw, ph) = (preview.width(), preview.height());
    if pw.max(ph) < 1024 || pw == 0 || ph == 0 {
        return None;
    }
    let aspect_close = |aw: u32, ah: u32, bw: u32, bh: u32| -> bool {
        let a = aw as f64 / ah as f64;
        let b = bw as f64 / bh as f64;
        (a - b).abs() / b.max(1e-6) <= 0.05
    };
    if aspect_close(pw, ph, oriented_w, oriented_h) {
        // Already in display orientation (or exif_code == 1).
        Some(preview)
    } else if swaps_axes && aspect_close(pw, ph, sensor_w, sensor_h) {
        if let Some(orientation) = orientation {
            preview.apply_orientation(orientation);
        }
        Some(preview)
    } else {
        None
    }
}

fn decode_raw(
    path: &Path,
    preloaded: Option<rawler::rawsource::RawSource>,
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> Result<DecodedRaw, String> {
    use rawler::{decoders::RawDecodeParams, rawsource::RawSource};

    let source = match preloaded {
        Some(source) => source,
        None => RawSource::new(path).map_err(|error| error.to_string())?,
    };
    check_cancelled(cancelled)?;
    let decoder = rawler::global_loader()
        .get_decoder(&source)
        .map_err(|error| error.to_string())?;
    let params = RawDecodeParams::default();
    let rawler_cancellation = rawler::cancel::CancellationToken::from_atomic(cancelled.clone());
    let metadata = decoder
        .raw_metadata(&source, &params)
        .map_err(|error| error.to_string())?;
    check_cancelled(cancelled)?;
    // Rawler's dummy decode parses the container and reports sensor geometry
    // without allocating/decompressing the pixel plane. Only pay for that extra
    // pass when an allocation budget is actually enforced.
    if let Some(budget) = analysis_memory_budget {
        let probe = decoder
            .raw_image(&source, &params, true)
            .map_err(|error| error.to_string())?;
        if !raw_allocation_within_budget(probe.width, probe.height, probe.cpp, budget) {
            return Err("RAW dimensions exceed the decoder allocation budget".into());
        }
        check_cancelled(cancelled)?;
    }
    let raw = decoder
        .raw_image_cancellable(&source, &params, false, &rawler_cancellation)
        .map_err(|error| error.to_string())?;
    check_cancelled(cancelled)?;
    Ok(build_decoded_raw(&*decoder, &metadata, None, raw))
}

fn build_decoded_raw(
    decoder: &dyn rawler::decoders::Decoder,
    metadata: &rawler::decoders::RawMetadata,
    probed_orientation: Option<image::metadata::Orientation>,
    mut raw: rawler::RawImage,
) -> DecodedRaw {
    apply_dng_analog_balance(decoder, &mut raw);
    let orientation = probed_orientation
        .or_else(|| {
            metadata
                .exif
                .orientation
                .and_then(|value| u8::try_from(value).ok())
                .and_then(image::metadata::Orientation::from_exif)
        })
        .or_else(|| {
            u8::try_from(raw.orientation.to_u16())
                .ok()
                .and_then(image::metadata::Orientation::from_exif)
        });
    let focal_length = metadata
        .exif
        .focal_length
        .filter(|rational| rational.d > 0)
        .map(|rational| rational.n as f32 / rational.d as f32)
        .filter(|value| value.is_finite() && *value > 0.0);
    let dng = DngMetadata::new(
        dng_baseline_exposure(decoder),
        dng_gain_table_map(decoder),
        dng_profile_tone_curve(decoder),
    );
    DecodedRaw::new(raw, orientation, focal_length, dng)
}

/// Folds DNG `AnalogBalance` (`0xC627`) into `raw.color_matrix` per DNG
/// Specification §6 (`XYZtoCamera = AnalogBalance * CameraCalibration * ColorMatrix`).
///
/// Rawler's DNG decoder reads `ColorMatrix1/2` and `AsShotNeutral` verbatim
/// without applying `AnalogBalance`. On linear DNGs like Apple ProRAW where
/// `AnalogBalance` carries the camera's channel gains (`~[2.2, 1.0, 1.8]`) and
/// `AsShotNeutral` is `[1, 1, 1]`, omitting `AnalogBalance` makes
/// `inv(ColorMatrix) * AsShotNeutral` see a false magenta illuminant white
/// point and breaks both illuminant interpolation and Bradford adaptation.
fn apply_dng_analog_balance(decoder: &dyn rawler::decoders::Decoder, raw: &mut rawler::RawImage) {
    use rawler::{decoders::WellKnownIFD, formats::tiff::Value, tags::DngTag};

    let Some(root) = decoder.ifd(WellKnownIFD::Root).ok().flatten() else {
        return;
    };
    let Some(entry) = root.get_entry(DngTag::AnalogBalance) else {
        return;
    };
    let ab: Vec<f32> = match &entry.value {
        Value::Rational(values) => values
            .iter()
            .filter_map(|r| {
                (r.d > 0)
                    .then(|| r.n as f32 / r.d as f32)
                    .filter(|v| v.is_finite() && *v > 1e-6 && *v <= 1e6)
            })
            .collect(),
        Value::SRational(values) => values
            .iter()
            .filter_map(|r| {
                (r.d != 0)
                    .then(|| r.n as f32 / r.d as f32)
                    .filter(|v| v.is_finite() && *v > 1e-6 && *v <= 1e6)
            })
            .collect(),
        _ => return,
    };
    if !matches!(ab.len(), 3 | 4) || ab.len() != entry.count() as usize {
        return;
    }
    if ab.iter().all(|&v| (v - 1.0).abs() <= 1e-5) {
        return;
    }
    for matrix in raw.color_matrix.values_mut() {
        if matrix.len() != ab.len() * 3 {
            continue;
        }
        for (row, &scale) in ab.iter().enumerate() {
            matrix[row * 3] *= scale;
            matrix[row * 3 + 1] *= scale;
            matrix[row * 3 + 2] *= scale;
        }
    }
    // `AsShotNeutral` is already expressed in post-AnalogBalance coordinates,
    // whereas Rawler's `AsShotWhiteXY` path computes `1 / (CM * XYZ)` without
    // AnalogBalance; scale those coefficients so `wb_coeffs` matches the
    // updated `XYZtoCamera` matrix.
    if root.get_entry(DngTag::AsShotNeutral).is_none()
        && root.get_entry(DngTag::AsShotWhiteXY).is_some()
    {
        for (ch, &scale) in ab.iter().enumerate() {
            if raw.wb_coeffs[ch].is_finite() {
                raw.wb_coeffs[ch] /= scale;
            }
        }
    }
}

/// Reads the DNG `ProfileToneCurve` (`0xC6FC`) from the decoder's already-parsed
/// root IFD without re-opening the file.
fn dng_profile_tone_curve(
    decoder: &dyn rawler::decoders::Decoder,
) -> Option<crate::rendering::decoded::DngToneCurve> {
    use rawler::{decoders::WellKnownIFD, formats::tiff::Value, tags::DngTag};

    let root = decoder.ifd(WellKnownIFD::Root).ok().flatten()?;
    let entry = root.get_entry(DngTag::ProfileToneCurve)?;
    match &entry.value {
        Value::Float(values) => crate::rendering::decoded::DngToneCurve::from_flat_pairs(values),
        _ => None,
    }
}

/// Reads the DNG 1.6 `ProfileGainTableMap` (`0xCD2D`) from the decoder's
/// already-parsed raw IFD (with root IFD fallback) without re-opening the file.
fn dng_gain_table_map(
    decoder: &dyn rawler::decoders::Decoder,
) -> Option<crate::rendering::decoded::DngGainTableMap> {
    use rawler::{decoders::WellKnownIFD, formats::tiff::Value, tags::DngTag};

    let entry_bytes = |wk: WellKnownIFD| -> Option<Vec<u8>> {
        let ifd = decoder.ifd(wk).ok().flatten()?;
        let entry = ifd.get_entry(DngTag::ProfileGainTableMap)?;
        match &entry.value {
            Value::Undefined(bytes) | Value::Byte(bytes) => Some(bytes.clone()),
            _ => None,
        }
    };
    let bytes = entry_bytes(WellKnownIFD::Raw).or_else(|| entry_bytes(WellKnownIFD::Root))?;
    crate::rendering::decoded::DngGainTableMap::parse(&bytes)
}

/// Reads the DNG `BaselineExposure` (`0xC62A`) plus optional
/// `BaselineExposureOffset` (`0xC7A5`) tags directly from the decoder's
/// already-parsed root IFD without re-opening the file.
///
/// Per DNG spec, either tag defaults to `0.0` EV when omitted in a DNG file;
/// non-DNG cameras return `None` so the proprietary RAW baseline heuristic
/// applies.
fn dng_baseline_exposure(decoder: &dyn rawler::decoders::Decoder) -> Option<f32> {
    use rawler::{
        decoders::{FormatHint, WellKnownIFD},
        formats::tiff::Value,
        tags::DngTag,
    };

    let root = decoder.ifd(WellKnownIFD::Root).ok().flatten();
    let read_ev = |tag: DngTag| -> Option<f32> {
        let entry = root.as_ref()?.get_entry(tag)?;
        match &entry.value {
            Value::SRational(values) => {
                let rational = values.first()?;
                if rational.d == 0 {
                    return None;
                }
                let ev = rational.n as f32 / rational.d as f32;
                ev.is_finite().then_some(ev)
            }
            Value::Rational(values) => {
                let rational = values.first()?;
                if rational.d == 0 {
                    return None;
                }
                let ev = rational.n as f32 / rational.d as f32;
                ev.is_finite().then_some(ev)
            }
            _ => None,
        }
    };
    let base = read_ev(DngTag::BaselineExposure);
    let offset = read_ev(DngTag::BaselineExposureOffset);
    match (base, offset) {
        (Some(base), offset) => combine_dng_baseline_exposure(base, offset.unwrap_or(0.0)),
        (None, Some(offset)) => combine_dng_baseline_exposure(0.0, offset),
        (None, None) => (decoder.format_hint() == FormatHint::DNG).then_some(0.0),
    }
}

fn combine_dng_baseline_exposure(base: f32, offset: f32) -> Option<f32> {
    let total = base + offset;
    total.is_finite().then(|| total.clamp(-6.0, 6.0))
}

fn raw_decode_admitted(
    width: usize,
    height: usize,
    components: usize,
    budget: Option<usize>,
) -> bool {
    budget.is_none_or(|budget| raw_allocation_within_budget(width, height, components, budget))
}

fn raw_allocation_within_budget(
    width: usize,
    height: usize,
    components: usize,
    budget: usize,
) -> bool {
    let Some(pixels) = width.checked_mul(height) else {
        return false;
    };
    let Some(mosaic) = pixels
        .checked_mul(components.max(1))
        .and_then(|value| value.checked_mul(std::mem::size_of::<u16>()))
    else {
        return false;
    };
    // Raw mosaic plus Rawler's scene-linear demosaic intermediate (16 B/px);
    // analysis mode immediately downsamples the linear buffer to <= 2048px
    // before tone mapping and orientation, avoiding multi-copy full-res buffers.
    let Some(peak) = pixels
        .checked_mul(16)
        .and_then(|working| working.checked_add(mosaic))
    else {
        return false;
    };
    let analysis_output = 2048_usize * 2048 * 4;
    peak.checked_add(analysis_output)
        .is_some_and(|peak| peak <= budget)
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    crate::rendering::check_cancelled(cancelled)
}

#[cfg(test)]
mod tests;
