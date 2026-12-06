//! Shared lookup and error helpers for display-referred presence operators.

use crate::rendering::develop::srgb_to_linear;

pub(super) fn srgb_to_linear_table() -> [f32; 256] {
    let mut table = [0.0_f32; 256];
    for (value, entry) in table.iter_mut().enumerate() {
        *entry = srgb_to_linear(value as u8);
    }
    table
}

pub(super) fn to_image_error(error: String) -> image::ImageError {
    image::ImageError::Decoding(image::error::DecodingError::new(
        image::error::ImageFormatHint::Unknown,
        error,
    ))
}
