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
    let icc_profile = decoder.icc_profile().ok().flatten();
    let mut image = DynamicImage::from_decoder(decoder)?;
    check_cancelled(cancelled)?;
    if let Some(icc) = icc_profile.as_deref() {
        convert_icc_to_srgb(&mut image, icc, cancelled)?;
    }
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
    // Read ICC after `decode()` so APP2 markers placed after SOF are captured.
    let icc_profile = decoder.icc_profile();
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
    if let Some(icc) = icc_profile.as_deref() {
        convert_icc_to_srgb(&mut image, icc, cancelled).map_err(ScaledJpegError::Fatal)?;
    }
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

const MAX_ICC_PROFILE_BYTES: usize = 16 * 1024 * 1024;

fn convert_icc_to_srgb(
    image: &mut DynamicImage,
    icc_bytes: &[u8],
    cancelled: &AtomicBool,
) -> image::ImageResult<()> {
    if icc_bytes.is_empty() || icc_bytes.len() > MAX_ICC_PROFILE_BYTES {
        return Ok(());
    }
    let Ok(source) = moxcms::ColorProfile::new_from_slice(icc_bytes) else {
        return Ok(());
    };
    // Only apply RGB profiles to RGB/RGBA buffers; moxcms accepts `Layout::Rgba`
    // for CMYK/4CLR profiles and `Layout::Rgb` for Lab/XYZ/YCbCr, which would
    // corrupt pixels and clobber alpha if mismatched.
    if source.color_space != moxcms::DataColorSpace::Rgb {
        return Ok(());
    }
    let destination = moxcms::ColorProfile::new_srgb();
    let options = moxcms::TransformOptions::default();
    match image {
        DynamicImage::ImageRgb8(buf) => {
            if buf.width() == 0 || buf.height() == 0 {
                return Ok(());
            }
            let Ok(transform) = source.create_transform_8bit(
                moxcms::Layout::Rgb,
                &destination,
                moxcms::Layout::Rgb,
                options,
            ) else {
                return Ok(());
            };
            let stride = (buf.width() as usize).saturating_mul(3);
            let mut row_src = vec![0_u8; stride];
            for (row_idx, row) in buf.as_mut().chunks_exact_mut(stride).enumerate() {
                if row_idx % 16 == 0 {
                    check_cancelled(cancelled)?;
                }
                row_src.copy_from_slice(row);
                let _ = transform.transform(&row_src, row);
            }
        }
        DynamicImage::ImageRgba8(buf) => {
            if buf.width() == 0 || buf.height() == 0 {
                return Ok(());
            }
            let Ok(transform) = source.create_transform_8bit(
                moxcms::Layout::Rgba,
                &destination,
                moxcms::Layout::Rgba,
                options,
            ) else {
                return Ok(());
            };
            let stride = (buf.width() as usize).saturating_mul(4);
            let mut row_src = vec![0_u8; stride];
            for (row_idx, row) in buf.as_mut().chunks_exact_mut(stride).enumerate() {
                if row_idx % 16 == 0 {
                    check_cancelled(cancelled)?;
                }
                row_src.copy_from_slice(row);
                let _ = transform.transform(&row_src, row);
            }
        }
        DynamicImage::ImageRgb16(buf) => {
            if buf.width() == 0 || buf.height() == 0 {
                return Ok(());
            }
            let Ok(transform) = source.create_transform_16bit(
                moxcms::Layout::Rgb,
                &destination,
                moxcms::Layout::Rgb,
                options,
            ) else {
                return Ok(());
            };
            let stride = (buf.width() as usize).saturating_mul(3);
            let mut row_src = vec![0_u16; stride];
            for (row_idx, row) in buf.as_mut().chunks_exact_mut(stride).enumerate() {
                if row_idx % 16 == 0 {
                    check_cancelled(cancelled)?;
                }
                row_src.copy_from_slice(row);
                let _ = transform.transform(&row_src, row);
            }
        }
        DynamicImage::ImageRgba16(buf) => {
            if buf.width() == 0 || buf.height() == 0 {
                return Ok(());
            }
            let Ok(transform) = source.create_transform_16bit(
                moxcms::Layout::Rgba,
                &destination,
                moxcms::Layout::Rgba,
                options,
            ) else {
                return Ok(());
            };
            let stride = (buf.width() as usize).saturating_mul(4);
            let mut row_src = vec![0_u16; stride];
            for (row_idx, row) in buf.as_mut().chunks_exact_mut(stride).enumerate() {
                if row_idx % 16 == 0 {
                    check_cancelled(cancelled)?;
                }
                row_src.copy_from_slice(row);
                let _ = transform.transform(&row_src, row);
            }
        }
        _ => {}
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use image::{DynamicImage, ImageBuffer, Rgb, Rgba};
    use test_r::test;

    use super::convert_icc_to_srgb;

    #[test]
    fn convert_icc_to_srgb_maps_display_p3_into_srgb_and_preserves_srgb() {
        let p3_bytes = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let srgb_bytes = moxcms::ColorProfile::new_srgb().encode().unwrap();

        // A saturated green in Display P3 [80, 210, 60] maps to a more vivid
        // sRGB green (lower red / higher chroma) than treating it as sRGB.
        let mut p3_img = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(4, 4, Rgb([80, 210, 60])));
        convert_icc_to_srgb(&mut p3_img, &p3_bytes, &AtomicBool::new(false)).unwrap();
        let p3_px = p3_img.to_rgb8().get_pixel(0, 0).0;
        assert!(
            p3_px[0] < 70 && p3_px[1] >= 205,
            "Display P3 green did not widen into sRGB: {p3_px:?}"
        );

        let mut srgb_img =
            DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([120, 140, 160, 200])));
        convert_icc_to_srgb(&mut srgb_img, &srgb_bytes, &AtomicBool::new(false)).unwrap();
        let srgb_px = srgb_img.to_rgba8().get_pixel(0, 0).0;
        assert!((i16::from(srgb_px[0]) - 120).abs() <= 1);
        assert!((i16::from(srgb_px[1]) - 140).abs() <= 1);
        assert!((i16::from(srgb_px[2]) - 160).abs() <= 1);
        assert_eq!(srgb_px[3], 200);
    }

    #[test]
    fn convert_icc_to_srgb_ignores_malformed_profile_and_observes_cancellation() {
        let mut img = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(4, 4, Rgb([50, 100, 150])));
        convert_icc_to_srgb(&mut img, b"not-a-valid-icc", &AtomicBool::new(false)).unwrap();
        assert_eq!(img.to_rgb8().get_pixel(0, 0).0, [50, 100, 150]);

        let p3_bytes = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        assert!(convert_icc_to_srgb(&mut img, &p3_bytes, &AtomicBool::new(true)).is_err());

        let mut empty = DynamicImage::ImageRgb8(ImageBuffer::new(0, 0));
        convert_icc_to_srgb(&mut empty, &p3_bytes, &AtomicBool::new(false)).unwrap();

        // A non-RGB ICC profile (e.g. Lab, which moxcms accepts for Layout::Rgb/Rgba)
        // must be ignored rather than corrupting RGB/RGBA channels.
        let lab_bytes = moxcms::ColorProfile::new_lab().encode().unwrap();
        assert_eq!(
            moxcms::ColorProfile::new_from_slice(&lab_bytes)
                .unwrap()
                .color_space,
            moxcms::DataColorSpace::Lab
        );
        let mut rgba =
            DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([80, 120, 160, 210])));
        convert_icc_to_srgb(&mut rgba, &lab_bytes, &AtomicBool::new(false)).unwrap();
        assert_eq!(rgba.to_rgba8().get_pixel(0, 0).0, [80, 120, 160, 210]);
    }
}
