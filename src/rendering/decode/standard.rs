use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use image::{DynamicImage, ImageBuffer, ImageDecoder, Luma, Rgb};

use super::{check_cancelled, decoding_error};
use crate::rendering::decoded::DecodedSource;
use crate::rendering::{RenderVariant, SourcePipeline};

pub(super) fn decode(
    path: &Path,
    variant: RenderVariant,
    scaled_jpeg: bool,
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> image::ImageResult<DecodedSource> {
    if scaled_jpeg {
        match decode_scaled_jpeg(path, variant, cancelled, analysis_memory_budget) {
            Ok(decoded) => return Ok(decoded),
            Err(ScaledJpegError::Fallback) => {}
            Err(ScaledJpegError::Fatal(error)) => return Err(error),
        }
    }
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    if let Some(budget) = analysis_memory_budget {
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(budget as u64);
        reader.limits(limits);
    }
    check_cancelled(cancelled)?;
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    check_cancelled(cancelled)?;
    image.apply_orientation(orientation);
    Ok(DecodedSource {
        source_dimensions: (image.width(), image.height()),
        image,
        raw_linear: None,
        source_pipeline: SourcePipeline::Standard,
        photographic: None,
        orientation_applied: Some(orientation.to_exif()),
        face_transform: crate::rendering::FaceTransform::orientation(orientation.to_exif()),
    })
}

enum ScaledJpegError {
    Fallback,
    Fatal(image::ImageError),
}

fn decode_scaled_jpeg(
    path: &Path,
    variant: RenderVariant,
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> Result<DecodedSource, ScaledJpegError> {
    let file = std::fs::File::open(path).map_err(|e| ScaledJpegError::Fatal(e.into()))?;
    let mut decoder = jpeg_decoder::Decoder::new(std::io::BufReader::new(file));
    if decoder.read_info().is_err() {
        // Misnamed files (e.g. PNG/WebP with a `.jpg` extension) fall back to
        // format-sniffed decoding via `ImageReader::with_guessed_format`.
        return Err(ScaledJpegError::Fallback);
    }
    let original = decoder.info().ok_or_else(|| {
        ScaledJpegError::Fatal(decoding_error("JPEG dimensions are unavailable".into()))
    })?;
    if !matches!(
        original.pixel_format,
        jpeg_decoder::PixelFormat::L8 | jpeg_decoder::PixelFormat::RGB24
    ) {
        // CMYK and other non-RGB JPEGs fall back to the full `image` decoder.
        return Err(ScaledJpegError::Fallback);
    }
    let orientation = decoder
        .exif_data()
        .and_then(|bytes| exif::Reader::new().read_raw(bytes.to_vec()).ok())
        .and_then(|exif| {
            exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                .and_then(|field| field.value.get_uint(0))
        })
        .and_then(exif_orientation);
    let transposed = matches!(
        orientation,
        Some(
            image::metadata::Orientation::Rotate90FlipH
                | image::metadata::Orientation::Rotate90
                | image::metadata::Orientation::Rotate270FlipH
                | image::metadata::Orientation::Rotate270,
        )
    );
    let (requested_width, requested_height) = match variant {
        RenderVariant::Thumbnail { width } => (width, width),
        RenderVariant::Preview {
            max_width,
            max_height,
        } => {
            // Compute fitted display dimensions and transpose into sensor
            // orientation so jpeg-decoder's OR-based IDCT scaling never
            // undersizes EXIF-rotated portrait previews.
            let (disp_w, disp_h) = if transposed {
                (u32::from(original.height), u32::from(original.width))
            } else {
                (u32::from(original.width), u32::from(original.height))
            };
            let fit_scale = (max_width as f64 / disp_w.max(1) as f64)
                .min(max_height as f64 / disp_h.max(1) as f64)
                .min(1.0);
            let target_w = ((disp_w as f64 * fit_scale).ceil() as u32).max(1);
            let target_h = ((disp_h as f64 * fit_scale).ceil() as u32).max(1);
            if transposed {
                (target_h, target_w)
            } else {
                (target_w, target_h)
            }
        }
        RenderVariant::Full
        | RenderVariant::FaceCrop { .. }
        | RenderVariant::FaceContext { .. } => {
            unreachable!("full-resolution JPEGs use the standard decoder")
        }
    };
    let (scaled_w, scaled_h) = decoder
        .scale(
            requested_width.min(u32::from(u16::MAX)) as u16,
            requested_height.min(u32::from(u16::MAX)) as u16,
        )
        .map_err(|error| ScaledJpegError::Fatal(decoding_error(error.to_string())))?;
    if let Some(budget) = analysis_memory_budget {
        let est = usize::from(scaled_w)
            .checked_mul(usize::from(scaled_h))
            .and_then(|px| px.checked_mul(4));
        if !est.is_some_and(|bytes| bytes <= budget) {
            return Err(ScaledJpegError::Fatal(decoding_error(
                "JPEG dimensions exceed the decoder allocation budget".into(),
            )));
        }
    }
    check_cancelled(cancelled).map_err(ScaledJpegError::Fatal)?;
    let pixels = decoder
        .decode()
        .map_err(|error| ScaledJpegError::Fatal(decoding_error(error.to_string())))?;
    let info = decoder.info().ok_or_else(|| {
        ScaledJpegError::Fatal(decoding_error(
            "decoded JPEG dimensions are unavailable".into(),
        ))
    })?;
    let mut image = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => DynamicImage::ImageLuma8(
            ImageBuffer::<Luma<u8>, _>::from_raw(info.width.into(), info.height.into(), pixels)
                .ok_or_else(|| {
                    ScaledJpegError::Fatal(decoding_error("invalid grayscale JPEG buffer".into()))
                })?,
        ),
        jpeg_decoder::PixelFormat::RGB24 => DynamicImage::ImageRgb8(
            ImageBuffer::<Rgb<u8>, _>::from_raw(info.width.into(), info.height.into(), pixels)
                .ok_or_else(|| {
                    ScaledJpegError::Fatal(decoding_error("invalid RGB JPEG buffer".into()))
                })?,
        ),
        _ => return Err(ScaledJpegError::Fallback),
    };
    check_cancelled(cancelled).map_err(ScaledJpegError::Fatal)?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    // source_dimensions is in display space everywhere else, so transpose the
    // sensor dimensions for orientations that rotate by ±90°.
    let source_dimensions = if transposed {
        (u32::from(original.height), u32::from(original.width))
    } else {
        (u32::from(original.width), u32::from(original.height))
    };
    Ok(DecodedSource {
        image,
        raw_linear: None,
        source_dimensions,
        source_pipeline: SourcePipeline::Standard,
        photographic: None,
        orientation_applied: orientation.map(image::metadata::Orientation::to_exif),
        face_transform: orientation.map_or(crate::rendering::FaceTransform::IDENTITY, |value| {
            crate::rendering::FaceTransform::orientation(value.to_exif())
        }),
    })
}

fn exif_orientation(value: u32) -> Option<image::metadata::Orientation> {
    use image::metadata::Orientation;
    Some(match value {
        1 => Orientation::NoTransforms,
        2 => Orientation::FlipHorizontal,
        3 => Orientation::Rotate180,
        4 => Orientation::FlipVertical,
        5 => Orientation::Rotate90FlipH,
        6 => Orientation::Rotate90,
        7 => Orientation::Rotate270FlipH,
        8 => Orientation::Rotate270,
        _ => return None,
    })
}
