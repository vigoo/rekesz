//! Shared lookup and error helpers for display-referred presence operators.

pub(super) fn srgb_to_linear_table() -> &'static [f32; 256] {
    crate::rendering::srgb::srgb_to_linear_table()
}

pub(super) fn to_image_error(error: String) -> image::ImageError {
    crate::rendering::decoding_image_error(error)
}
