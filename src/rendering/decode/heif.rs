use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use image::{DynamicImage, ImageBuffer, Rgb, Rgba};
use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};

use super::decoding_error;
use crate::rendering::SourcePipeline;
use crate::rendering::decoded::DecodedSource;

pub(super) fn decode(
    path: &Path,
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> image::ImageResult<DecodedSource> {
    decode_image(path, cancelled, analysis_memory_budget)
        .map(|(image, orientation, face_transform)| DecodedSource {
            source_dimensions: (image.width(), image.height()),
            image,
            raw_linear: None,
            source_pipeline: SourcePipeline::Heif,
            photographic: None,
            orientation_applied: Some(orientation),
            face_transform,
        })
        .map_err(decoding_error)
}

fn decode_image(
    path: &Path,
    cancelled: &Arc<AtomicBool>,
    analysis_memory_budget: Option<usize>,
) -> Result<(DynamicImage, u8, crate::rendering::FaceTransform), String> {
    let compressed_bytes = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if !heif_pre_read_admitted(compressed_bytes, analysis_memory_budget) {
        return Err("HEIF source exceeds the pre-read analysis memory budget".into());
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    if cancelled.load(Ordering::Acquire) {
        return Err("render cancelled".into());
    }
    let context = HeifContext::read_from_bytes(&bytes).map_err(|error| error.to_string())?;
    let (orientation, face_transform) = heif_transform(&bytes)?;
    let handle = context
        .primary_image_handle()
        .map_err(|error| error.to_string())?;
    let profile = handle
        .color_profile_raw()
        .filter(|profile| profile.data.len() <= 16 * 1024 * 1024)
        .map(|profile| HeifColorProfile::Icc(profile.data))
        .or_else(|| handle.color_profile_nclx().map(HeifColorProfile::Nclx));
    let has_alpha = handle.has_alpha_channel();
    let bit_depth = handle.luma_bits_per_pixel();
    // Face analysis only consumes 8-bit sRGB pixels; decoding 10-bit HEIFs
    // directly to 8-bit halves peak memory so 48 MP iPhone HEIFs stay within
    // the default analysis memory budget.
    let decode_sixteen_bit = bit_depth > 8 && analysis_memory_budget.is_none();
    if analysis_memory_budget.is_some_and(|budget| {
        !heif_allocation_within_budget(
            bytes.len(),
            handle.width() as usize,
            handle.height() as usize,
            has_alpha,
            decode_sixteen_bit,
            budget,
        )
    }) {
        return Err("HEIF dimensions exceed the decoder allocation budget".into());
    }
    let color_space = match (
        decode_sixteen_bit,
        has_alpha,
        cfg!(target_endian = "little"),
    ) {
        (false, false, _) => ColorSpace::Rgb(RgbChroma::Rgb),
        (false, true, _) => ColorSpace::Rgb(RgbChroma::Rgba),
        (true, false, true) => ColorSpace::Rgb(RgbChroma::HdrRgbLe),
        (true, false, false) => ColorSpace::Rgb(RgbChroma::HdrRgbBe),
        (true, true, true) => ColorSpace::Rgb(RgbChroma::HdrRgbaLe),
        (true, true, false) => ColorSpace::Rgb(RgbChroma::HdrRgbaBe),
    };
    let decoded = LibHeif::new()
        .decode(&handle, color_space, None)
        .map_err(|error| error.to_string())?;
    let plane = decoded
        .planes()
        .interleaved
        .ok_or_else(|| "decoded HEIF has no interleaved RGB plane".to_owned())?;
    if plane.width == 0 || plane.height == 0 || plane.stride == 0 {
        return Err("decoded HEIF has empty dimensions or zero stride".into());
    }
    let channels = if has_alpha { 4 } else { 3 };
    let sample_bytes = if decode_sixteen_bit { 2 } else { 1 };
    let row_bytes = (plane.width as usize)
        .checked_mul(channels)
        .and_then(|value| value.checked_mul(sample_bytes))
        .ok_or_else(|| "decoded HEIF dimensions overflow".to_owned())?;
    if row_bytes > plane.stride {
        return Err("decoded HEIF RGB row exceeds its plane stride".into());
    }
    let capacity = row_bytes
        .checked_mul(plane.height as usize)
        .ok_or_else(|| "decoded HEIF dimensions overflow".to_owned())?;
    if plane.data.len() < plane.stride.saturating_mul(plane.height as usize) {
        return Err("decoded HEIF plane is truncated".into());
    }
    let plane_width = plane.width;
    let plane_height = plane.height;
    let mut pixels = Vec::with_capacity(capacity);
    for row in plane
        .data
        .chunks_exact(plane.stride)
        .take(plane_height as usize)
    {
        if cancelled.load(Ordering::Acquire) {
            return Err("render cancelled".into());
        }
        pixels.extend_from_slice(&row[..row_bytes]);
    }
    // Release libheif buffers before ICC conversion to cut peak memory.
    drop(decoded);
    drop(handle);
    drop(context);
    drop(bytes);
    let image = if sample_bytes == 1 {
        convert_profile_to_srgb_8(&mut pixels, channels, profile.as_ref());
        if has_alpha {
            DynamicImage::ImageRgba8(
                ImageBuffer::<Rgba<u8>, _>::from_raw(plane_width, plane_height, pixels)
                    .ok_or_else(|| "invalid decoded HEIF RGBA buffer".to_owned())?,
            )
        } else {
            DynamicImage::ImageRgb8(
                ImageBuffer::<Rgb<u8>, _>::from_raw(plane_width, plane_height, pixels)
                    .ok_or_else(|| "invalid decoded HEIF RGB buffer".to_owned())?,
            )
        }
    } else {
        if bit_depth == 0 || bit_depth > 16 {
            return Err(format!("unsupported HEIF bit depth {bit_depth}"));
        }
        let max_val = ((1_u32 << bit_depth) - 1).max(1);
        let mut samples: Vec<u16> = pixels
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| {
                let raw = u32::from(u16::from_ne_bytes([bytes[0], bytes[1]])).min(max_val);
                if bit_depth == 16 {
                    raw as u16
                } else {
                    ((raw * 65535 + max_val / 2) / max_val) as u16
                }
            })
            .collect();
        drop(pixels);
        convert_profile_to_srgb_16(&mut samples, channels, profile.as_ref());
        if has_alpha {
            DynamicImage::ImageRgba16(
                ImageBuffer::<Rgba<u16>, _>::from_raw(plane_width, plane_height, samples)
                    .ok_or_else(|| "invalid decoded HEIF 16-bit RGBA buffer".to_owned())?,
            )
        } else {
            DynamicImage::ImageRgb16(
                ImageBuffer::<Rgb<u16>, _>::from_raw(plane_width, plane_height, samples)
                    .ok_or_else(|| "invalid decoded HEIF 16-bit RGB buffer".to_owned())?,
            )
        }
    };
    if cancelled.load(Ordering::Acquire) {
        Err("render cancelled".into())
    } else {
        Ok((image, orientation, face_transform))
    }
}

pub(super) fn heif_compressed_source_admitted(compressed_bytes: u64, budget: usize) -> bool {
    // Before dimensions are available, reserve the fixed allocations known to
    // coexist with the compressed source: maximum accepted ICC and analysis output.
    let fixed = 16_u64 * 1024 * 1024 + 2048_u64 * 2048 * 4;
    compressed_bytes
        .checked_add(fixed)
        .is_some_and(|peak| peak <= budget as u64)
}

pub(super) fn heif_pre_read_admitted(
    compressed_bytes: u64,
    analysis_budget: Option<usize>,
) -> bool {
    analysis_budget.is_none_or(|budget| heif_compressed_source_admitted(compressed_bytes, budget))
}

pub(super) fn heif_allocation_within_budget(
    compressed_bytes: usize,
    width: usize,
    height: usize,
    alpha: bool,
    sixteen_bit: bool,
    budget: usize,
) -> bool {
    heif_peak_bytes(compressed_bytes, width, height, alpha, sixteen_bit)
        .is_some_and(|peak| peak <= budget)
}

pub(super) fn heif_peak_bytes(
    compressed_bytes: usize,
    width: usize,
    height: usize,
    alpha: bool,
    sixteen_bit: bool,
) -> Option<usize> {
    let channels = if alpha { 4_usize } else { 3 };
    let sample_bytes = if sixteen_bit { 2_usize } else { 1 };
    let plane = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(channels))
        .and_then(|samples| samples.checked_mul(sample_bytes))?;
    // Compressed source bytes, libheif plane, copied conversion buffer,
    // DynamicImage ownership and bounded analysis derivative coexist briefly.
    let concurrent_planes = if sixteen_bit { 4 } else { 3 };
    compressed_bytes
        .checked_add(plane.saturating_mul(concurrent_planes))
        .and_then(|peak| peak.checked_add(16 * 1024 * 1024))
        .and_then(|peak| peak.checked_add(2048 * 2048 * 4))
}

fn heif_transform(bytes: &[u8]) -> Result<(u8, crate::rendering::FaceTransform), String> {
    use libheif_sys as sys;

    struct ContextGuard(*mut sys::heif_context);
    impl Drop for ContextGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { sys::heif_context_free(self.0) };
            }
        }
    }
    struct HandleGuard(*mut sys::heif_image_handle);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { sys::heif_image_handle_release(self.0) };
            }
        }
    }

    // SAFETY: `bytes` outlives both RAII guards; `HandleGuard` is declared
    // after `ContextGuard` so Rust drops the handle before freeing the context,
    // including on any panic unwind.
    unsafe {
        let context = ContextGuard(sys::heif_context_alloc());
        if context.0.is_null() {
            return Err("cannot allocate HEIF context".to_owned());
        }
        let read = sys::heif_context_read_from_memory_without_copy(
            context.0,
            bytes.as_ptr().cast(),
            bytes.len(),
            std::ptr::null(),
        );
        if read.code != 0 {
            return Err("cannot inspect HEIF transformations".to_owned());
        }
        let mut raw_handle = std::ptr::null_mut();
        let primary = sys::heif_context_get_primary_image_handle(context.0, &mut raw_handle);
        let handle = HandleGuard(raw_handle);
        if primary.code != 0 || handle.0.is_null() {
            return Err("cannot inspect primary HEIF image".to_owned());
        }
        let item_id = sys::heif_image_handle_get_item_id(handle.0);
        let mut width = sys::heif_image_handle_get_ispe_width(handle.0);
        let mut height = sys::heif_image_handle_get_ispe_height(handle.0);
        if width <= 0 || height <= 0 {
            return Err("invalid HEIF canonical dimensions".to_owned());
        }
        let count = sys::heif_item_get_transformation_properties(
            context.0,
            item_id,
            std::ptr::null_mut(),
            0,
        )
        .max(0) as usize;
        let mut properties = vec![0; count];
        if count > 0 {
            sys::heif_item_get_transformation_properties(
                context.0,
                item_id,
                properties.as_mut_ptr(),
                count as i32,
            );
        }
        let mut orientation = 1_u8;
        let mut face_transform = crate::rendering::FaceTransform::IDENTITY;
        for property in properties {
            let property_type = sys::heif_item_get_property_type(context.0, item_id, property);
            let operation = if property_type
                == sys::heif_item_property_type_heif_item_property_type_transform_rotation
            {
                match sys::heif_item_get_property_transform_rotation_ccw(
                    context.0, item_id, property,
                ) {
                    90 => Some(8),
                    180 => Some(3),
                    270 => Some(6),
                    _ => None,
                }
            } else if property_type
                == sys::heif_item_property_type_heif_item_property_type_transform_mirror
            {
                match sys::heif_item_get_property_transform_mirror(context.0, item_id, property) {
                    sys::heif_transform_mirror_direction_heif_transform_mirror_direction_horizontal => Some(2),
                    sys::heif_transform_mirror_direction_heif_transform_mirror_direction_vertical => Some(4),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(operation) = operation {
                orientation = crate::rendering::compose_orientations(orientation, operation);
                face_transform =
                    face_transform.then(crate::rendering::FaceTransform::orientation(operation));
                if matches!(operation, 5..=8) {
                    std::mem::swap(&mut width, &mut height);
                }
            } else if property_type
                == sys::heif_item_property_type_heif_item_property_type_transform_crop
            {
                let (mut left, mut top, mut right, mut bottom) = (0, 0, 0, 0);
                sys::heif_item_get_property_transform_crop_borders(
                    context.0,
                    item_id,
                    property,
                    width,
                    height,
                    &mut left,
                    &mut top,
                    &mut right,
                    &mut bottom,
                );
                let (w64, h64) = (i64::from(width), i64::from(height));
                let (l64, t64, r64, b64) = (
                    i64::from(left),
                    i64::from(top),
                    i64::from(right),
                    i64::from(bottom),
                );
                if l64 < 0 || t64 < 0 || r64 < 0 || b64 < 0 || l64 + r64 >= w64 || t64 + b64 >= h64
                {
                    return Err("invalid HEIF clean aperture".to_owned());
                }
                face_transform = face_transform.then(crate::rendering::FaceTransform::crop(
                    left as f32 / width as f32,
                    top as f32 / height as f32,
                    right as f32 / width as f32,
                    bottom as f32 / height as f32,
                ));
                width = (w64 - l64 - r64) as i32;
                height = (h64 - t64 - b64) as i32;
            }
        }
        Ok((orientation, face_transform))
    }
}

enum HeifColorProfile {
    Icc(Vec<u8>),
    Nclx(libheif_rs::ColorProfileNCLX),
}

fn mox_profile(profile: &HeifColorProfile) -> Result<moxcms::ColorProfile, String> {
    match profile {
        HeifColorProfile::Icc(data) => {
            moxcms::ColorProfile::new_from_slice(data).map_err(|error| error.to_string())
        }
        HeifColorProfile::Nclx(nclx) => {
            let primaries = u8::try_from(nclx.color_primaries() as u32)
                .map_err(|_| "unsupported NCLX color primaries".to_owned())
                .and_then(|v| {
                    moxcms::CicpColorPrimaries::try_from(v).map_err(|error| error.to_string())
                })?;
            let transfer = u8::try_from(nclx.transfer_characteristics() as u32)
                .map_err(|_| "unsupported NCLX transfer characteristics".to_owned())
                .and_then(|v| {
                    moxcms::TransferCharacteristics::try_from(v).map_err(|error| error.to_string())
                })?;
            let matrix = u8::try_from(nclx.matrix_coefficients() as u32)
                .map_err(|_| "unsupported NCLX matrix coefficients".to_owned())
                .and_then(|v| {
                    moxcms::MatrixCoefficients::try_from(v).map_err(|error| error.to_string())
                })?;
            Ok(moxcms::ColorProfile::new_from_cicp(moxcms::CicpProfile {
                color_primaries: primaries,
                transfer_characteristics: transfer,
                matrix_coefficients: matrix,
                full_range: nclx.full_range_flag() != 0,
            }))
        }
    }
}

fn convert_profile_to_srgb_8(
    pixels: &mut [u8],
    channels: usize,
    profile: Option<&HeifColorProfile>,
) {
    let Some(source) = profile.and_then(|profile| mox_profile(profile).ok()) else {
        return;
    };
    let destination = moxcms::ColorProfile::new_srgb();
    let layout = if channels == 4 {
        moxcms::Layout::Rgba
    } else {
        moxcms::Layout::Rgb
    };
    let Ok(transform) =
        source.create_transform_8bit(layout, &destination, layout, Default::default())
    else {
        return;
    };
    let source_pixels = pixels.to_vec();
    let _ = transform.transform(&source_pixels, pixels);
}

fn convert_profile_to_srgb_16(
    pixels: &mut [u16],
    channels: usize,
    profile: Option<&HeifColorProfile>,
) {
    let Some(source) = profile.and_then(|profile| mox_profile(profile).ok()) else {
        return;
    };
    let destination = moxcms::ColorProfile::new_srgb();
    let layout = if channels == 4 {
        moxcms::Layout::Rgba
    } else {
        moxcms::Layout::Rgb
    };
    let Ok(transform) =
        source.create_transform_16bit(layout, &destination, layout, Default::default())
    else {
        return;
    };
    let source_pixels = pixels.to_vec();
    let _ = transform.transform(&source_pixels, pixels);
}
