use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use image::DynamicImage;

use super::decoding_error;
use crate::rendering::{
    SourcePipeline,
    decoded::{DecodedRaw, DecodedSource},
};

pub(super) fn decode(
    path: &Path,
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> image::ImageResult<DecodedSource> {
    if let Some(budget) = analysis_memory_budget {
        return decode_raw_for_analysis(path, cancelled, budget).map_err(decoding_error);
    }
    decode_raw(path, cancelled, None)
        .map(decoded_source_from_raw)
        .map_err(decoding_error)
}

fn decoded_source_from_raw(raw: DecodedRaw) -> DecodedSource {
    DecodedSource {
        source_dimensions: raw.oriented_dimensions(),
        image: DynamicImage::new_rgb8(1, 1),
        source_pipeline: SourcePipeline::Raw,
        orientation_applied: raw.orientation.map(|value| value.to_exif()),
        face_transform: raw
            .orientation
            .map_or(crate::rendering::FaceTransform::IDENTITY, |value| {
                crate::rendering::FaceTransform::orientation(value.to_exif())
            }),
        raw_linear: Some(raw),
        photographic: None,
    }
}

fn decode_raw_for_analysis(
    path: &Path,
    cancelled: &Arc<AtomicBool>,
    budget: usize,
) -> Result<DecodedSource, String> {
    use rawler::{decoders::RawDecodeParams, rawsource::RawSource};

    let source = RawSource::new(path).map_err(|error| error.to_string())?;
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
        return Ok(DecodedSource {
            source_dimensions: oriented_dims,
            image: preview,
            source_pipeline: SourcePipeline::Standard,
            orientation_applied: orientation.map(|value| value.to_exif()),
            face_transform,
            raw_linear: None,
            photographic: None,
        });
    }

    if !raw_decode_admitted(probe.width, probe.height, probe.cpp, Some(budget)) {
        return Err("RAW dimensions exceed the decoder allocation budget".into());
    }
    check_cancelled(cancelled)?;
    let raw = decoder
        .raw_image_cancellable(&source, &params, false, &rawler_cancellation)
        .map_err(|error| error.to_string())?;
    check_cancelled(cancelled)?;
    let orientation = orientation.or_else(|| {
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
    Ok(decoded_source_from_raw(DecodedRaw {
        raw,
        orientation,
        focal_length,
    }))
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
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> Result<DecodedRaw, String> {
    use rawler::{decoders::RawDecodeParams, rawsource::RawSource};

    let source = RawSource::new(path).map_err(|error| error.to_string())?;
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
    let orientation = metadata
        .exif
        .orientation
        .and_then(|value| u8::try_from(value).ok())
        .or_else(|| u8::try_from(raw.orientation.to_u16()).ok())
        .and_then(image::metadata::Orientation::from_exif);
    let focal_length = metadata
        .exif
        .focal_length
        .filter(|rational| rational.d > 0)
        .map(|rational| rational.n as f32 / rational.d as f32)
        .filter(|value| value.is_finite() && *value > 0.0);
    Ok(DecodedRaw {
        raw,
        orientation,
        focal_length,
    })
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
    use std::sync::atomic::Ordering;
    if cancelled.load(Ordering::Acquire) {
        Err("render cancelled".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
