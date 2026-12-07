use std::sync::{Arc, atomic::AtomicBool};

use super::decoded::DecodedSource;

mod heif;
mod raw;
mod standard;

pub(super) fn decode(
    plan: &super::plan::RenderPlan,
    cancelled: &Arc<AtomicBool>,
) -> image::ImageResult<DecodedSource> {
    check_cancelled(cancelled)?;
    match plan.decode() {
        super::plan::DecodePlan::Heif => heif::decode(
            plan.request().path(),
            cancelled,
            plan.analysis_memory_budget(),
        ),
        super::plan::DecodePlan::Raw => raw::decode(
            plan.request().path(),
            cancelled,
            plan.analysis_memory_budget(),
        ),
        super::plan::DecodePlan::Standard { scaled_jpeg } => standard::decode(
            plan.request().path(),
            plan.request().variant(),
            scaled_jpeg,
            cancelled,
            plan.analysis_memory_budget(),
        ),
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> image::ImageResult<()> {
    super::check_cancelled_image(cancelled)
}

fn decoding_error(error: String) -> image::ImageError {
    super::decoding_image_error(error)
}

#[cfg(test)]
mod tests;
