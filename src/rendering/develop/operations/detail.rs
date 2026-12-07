use std::sync::atomic::AtomicBool;

use image::RgbaImage;

use super::DevelopAction;
use super::log_detail::{srgb_to_linear_table, to_image_error};
use crate::{
    catalog::DetailRecipe,
    rendering::develop::{actions, cancellable_box_blur, check, linear_to_srgb},
};

pub(crate) struct Detail {
    parameters: DetailRecipe,
}

impl Detail {
    pub(crate) fn new(parameters: DetailRecipe) -> Self {
        Self { parameters }
    }
}

/// Guided-filter smoothing parameters for one noise-reduction channel group.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GuidedNrSpec {
    radius: f32,
    eps: f32,
    mix: f32,
}

impl GuidedNrSpec {
    pub(crate) fn radius(self) -> f32 {
        self.radius
    }

    pub(crate) fn eps(self) -> f32 {
        self.eps
    }

    pub(crate) fn mix(self) -> f32 {
        self.mix
    }
}

/// Normalized noise-reduction parameters derived once from [`DetailRecipe`],
/// shared between RAW scene-linear and display-referred detail stages so both
/// paths stay in lockstep.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DetailNoiseParams {
    luma_nr: f32,
    color_nr: f32,
    luma_detail: f32,
    luma_contrast: f32,
    color_smoothness: f32,
}

impl DetailNoiseParams {
    pub(crate) fn from_recipe(detail: DetailRecipe) -> Self {
        let norm = |value: f32, fallback: f32| {
            if value.is_finite() {
                (value / 100.0).clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        Self {
            luma_nr: norm(detail.luminance_noise_reduction, 0.0),
            color_nr: norm(detail.color_noise_reduction, 0.0),
            luma_detail: norm(detail.luminance_detail, 0.5),
            luma_contrast: norm(detail.luminance_contrast, 0.0),
            color_smoothness: norm(detail.color_smoothness, 0.5),
        }
    }

    pub(crate) fn luma_nr(self) -> f32 {
        self.luma_nr
    }

    pub(crate) fn has_noise_reduction(self) -> bool {
        self.luma_nr > 0.0 || self.color_nr > 0.0
    }

    pub(crate) fn has_color_nr(self) -> bool {
        self.color_nr > 0.0
    }

    pub(crate) fn luma_spec(self) -> Option<GuidedNrSpec> {
        (self.luma_nr > 0.0).then(|| GuidedNrSpec {
            radius: 0.6 + 1.0 * self.luma_nr,
            eps: (0.00010 + 0.0014 * self.luma_nr * self.luma_nr) * (1.0 - 0.65 * self.luma_detail),
            mix: (self.luma_nr * 0.90).clamp(0.0, 0.92) * (1.0 - 0.35 * self.luma_contrast),
        })
    }

    pub(crate) fn color_spec(self) -> Option<GuidedNrSpec> {
        (self.color_nr > 0.0).then(|| GuidedNrSpec {
            radius: 2.0 + 4.0 * self.color_nr * (0.5 + 0.5 * self.color_smoothness),
            eps: 0.012,
            mix: (self.color_nr * (0.75 + 0.25 * self.color_smoothness)).clamp(0.0, 1.0),
        })
    }
}

impl DevelopAction for Detail {
    fn action_mask(&self) -> u64 {
        actions::DETAIL
    }

    fn apply(&self, image: &mut RgbaImage, cancelled: &AtomicBool) -> image::ImageResult<()> {
        let detail = self.parameters;
        check(cancelled)?;
        let w = image.width() as usize;
        let h = image.height() as usize;
        let pixel_count = w.saturating_mul(h);
        if pixel_count == 0 {
            return Ok(());
        }
        let nr = DetailNoiseParams::from_recipe(detail);

        if nr.has_noise_reduction() && w > 1 && h > 1 {
            let table = srgb_to_linear_table();
            let inv_gamma = 1.0 / 2.2;
            let has_color = nr.has_color_nr();
            let mut p_luma = Vec::with_capacity(pixel_count);
            let mut p_r = if has_color {
                Vec::with_capacity(pixel_count)
            } else {
                Vec::new()
            };
            let mut p_g = if has_color {
                Vec::with_capacity(pixel_count)
            } else {
                Vec::new()
            };
            let mut p_b = if has_color {
                Vec::with_capacity(pixel_count)
            } else {
                Vec::new()
            };
            for (index, pixel) in image.pixels().enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                let r = table[pixel[0] as usize];
                let g = table[pixel[1] as usize];
                let b = table[pixel[2] as usize];
                let lum = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(0.0);
                let pl = lum.powf(inv_gamma);
                p_luma.push(pl);
                if has_color {
                    p_r.push(r.powf(inv_gamma) - pl);
                    p_g.push(g.powf(inv_gamma) - pl);
                    p_b.push(b.powf(inv_gamma) - pl);
                }
            }

            // Blend each guided-filter plane back in-place and immediately drop
            // the temporary buffer to keep peak scratch memory bounded.
            if let Some(spec) = nr.luma_spec() {
                let smooth = crate::rendering::filters::guided_smooth(
                    &p_luma,
                    w,
                    h,
                    spec.radius(),
                    spec.eps(),
                    cancelled,
                )
                .map_err(to_image_error)?;
                let mix = spec.mix();
                for (index, (pl, sl)) in p_luma.iter_mut().zip(smooth).enumerate() {
                    if index % 16_384 == 0 {
                        check(cancelled)?;
                    }
                    *pl = (*pl * (1.0 - mix) + sl * mix).clamp(0.0, 1.0);
                }
            }

            if let Some(spec) = nr.color_spec() {
                let mix = spec.mix();
                for plane in [&mut p_r, &mut p_g, &mut p_b] {
                    let smooth = crate::rendering::filters::guided_smooth(
                        plane,
                        w,
                        h,
                        spec.radius(),
                        spec.eps(),
                        cancelled,
                    )
                    .map_err(to_image_error)?;
                    for (index, (ch, sc)) in plane.iter_mut().zip(smooth).enumerate() {
                        if index % 16_384 == 0 {
                            check(cancelled)?;
                        }
                        *ch = *ch * (1.0 - mix) + sc * mix;
                    }
                }
            }

            for (index, pixel) in image.pixels_mut().enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                let pl_out = p_luma[index];
                if has_color {
                    for (channel, delta) in [0, 1, 2]
                        .into_iter()
                        .zip([p_r[index], p_g[index], p_b[index]])
                    {
                        let pc = (pl_out + delta).clamp(0.0, 1.0);
                        pixel[channel] = linear_to_srgb(pc.powf(2.2));
                    }
                } else if nr.luma_nr() > 0.0 {
                    let r = table[pixel[0] as usize];
                    let g = table[pixel[1] as usize];
                    let b = table[pixel[2] as usize];
                    let lum_in = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(0.0);
                    let lum_out = pl_out.powf(2.2);
                    if lum_in > 1e-6 {
                        let ratio = lum_out / lum_in;
                        pixel[0] = linear_to_srgb(r * ratio);
                        pixel[1] = linear_to_srgb(g * ratio);
                        pixel[2] = linear_to_srgb(b * ratio);
                    } else if lum_out > 1e-6 {
                        let gray = linear_to_srgb(lum_out);
                        pixel[0] = gray;
                        pixel[1] = gray;
                        pixel[2] = gray;
                    }
                }
            }
        }
        let sharpening = if detail.sharpening.is_finite() {
            detail.sharpening.clamp(0.0, 150.0)
        } else {
            0.0
        };
        if sharpening > 0.0 {
            let radius = if detail.sharpen_radius.is_finite() {
                detail.sharpen_radius.round().clamp(1.0, 3.0) as u32
            } else {
                1
            };
            let sharpen_detail = if detail.sharpen_detail.is_finite() {
                detail.sharpen_detail.clamp(0.0, 100.0)
            } else {
                25.0
            };
            let edge_masking = if detail.edge_masking.is_finite() {
                detail.edge_masking.clamp(0.0, 100.0)
            } else {
                0.0
            };
            let blurred = cancellable_box_blur(image, radius, cancelled)?;
            let nr_damp = 1.0 - 0.40 * nr.luma_nr();
            let strength =
                (sharpening / 100.0).clamp(0.0, 2.0) * (0.5 + sharpen_detail / 100.0) * nr_damp;
            let threshold = edge_masking / 100.0 * 32.0;
            for (index, (pixel, low)) in image.pixels_mut().zip(blurred.pixels()).enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                let edge = (0..3)
                    .map(|channel| (f32::from(pixel[channel]) - f32::from(low[channel])).abs())
                    .sum::<f32>()
                    / 3.0;
                let mask = ((edge - threshold) / 16.0).clamp(0.0, 1.0);
                for channel in 0..3 {
                    pixel[channel] = (f32::from(pixel[channel])
                        + (f32::from(pixel[channel]) - f32::from(low[channel])) * strength * mask)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
            }
        }
        Ok(())
    }
}
