use std::sync::atomic::AtomicBool;

use image::RgbaImage;

use super::DevelopAction;
use super::log_detail::{srgb_to_linear_table, to_image_error};
use crate::{
    catalog::DetailRecipe,
    rendering::develop::{actions, cancellable_box_blur, check, linear_to_srgb},
};

pub(in crate::rendering::develop) struct Detail {
    pub parameters: DetailRecipe,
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
        let luma_nr = if detail.luminance_noise_reduction.is_finite() {
            (detail.luminance_noise_reduction / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let color_nr = if detail.color_noise_reduction.is_finite() {
            (detail.color_noise_reduction / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let luma_detail = if detail.luminance_detail.is_finite() {
            (detail.luminance_detail / 100.0).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let luma_contrast = if detail.luminance_contrast.is_finite() {
            (detail.luminance_contrast / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let color_smoothness = if detail.color_smoothness.is_finite() {
            (detail.color_smoothness / 100.0).clamp(0.0, 1.0)
        } else {
            0.5
        };

        if (luma_nr > 0.0 || color_nr > 0.0) && w > 1 && h > 1 {
            let table = srgb_to_linear_table();
            let inv_gamma = 1.0 / 2.2;
            let mut p_luma = Vec::with_capacity(pixel_count);
            let mut p_r = if color_nr > 0.0 {
                Vec::with_capacity(pixel_count)
            } else {
                Vec::new()
            };
            let mut p_g = if color_nr > 0.0 {
                Vec::with_capacity(pixel_count)
            } else {
                Vec::new()
            };
            let mut p_b = if color_nr > 0.0 {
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
                if color_nr > 0.0 {
                    p_r.push(r.powf(inv_gamma) - pl);
                    p_g.push(g.powf(inv_gamma) - pl);
                    p_b.push(b.powf(inv_gamma) - pl);
                }
            }

            // Blend each guided-filter plane back in-place and immediately drop
            // the temporary buffer to keep peak scratch memory bounded.
            let luma_mix = (luma_nr * 0.90).clamp(0.0, 0.92);
            let effective_luma_mix = luma_mix * (1.0 - 0.35 * luma_contrast);
            if luma_nr > 0.0 {
                let radius = 1.0 + 1.8 * luma_nr;
                let eps = (0.00015 + 0.0022 * luma_nr * luma_nr) * (1.0 - 0.65 * luma_detail);
                let smooth =
                    crate::rendering::filters::guided_smooth(&p_luma, w, h, radius, eps, cancelled)
                        .map_err(to_image_error)?;
                for (index, (pl, sl)) in p_luma.iter_mut().zip(smooth).enumerate() {
                    if index % 16_384 == 0 {
                        check(cancelled)?;
                    }
                    *pl = (*pl * (1.0 - effective_luma_mix) + sl * effective_luma_mix)
                        .clamp(0.0, 1.0);
                }
            }

            let color_mix = (color_nr * (0.75 + 0.25 * color_smoothness)).clamp(0.0, 1.0);
            if color_nr > 0.0 {
                let c_radius = 2.0 + 4.0 * color_nr * (0.5 + 0.5 * color_smoothness);
                let c_eps = 0.012;
                for plane in [&mut p_r, &mut p_g, &mut p_b] {
                    let smooth = crate::rendering::filters::guided_smooth(
                        plane, w, h, c_radius, c_eps, cancelled,
                    )
                    .map_err(to_image_error)?;
                    for (index, (ch, sc)) in plane.iter_mut().zip(smooth).enumerate() {
                        if index % 16_384 == 0 {
                            check(cancelled)?;
                        }
                        *ch = *ch * (1.0 - color_mix) + sc * color_mix;
                    }
                }
            }

            for (index, pixel) in image.pixels_mut().enumerate() {
                if index % 16_384 == 0 {
                    check(cancelled)?;
                }
                let pl_out = p_luma[index];
                if color_nr > 0.0 {
                    for (channel, delta) in [0, 1, 2]
                        .into_iter()
                        .zip([p_r[index], p_g[index], p_b[index]])
                    {
                        let pc = (pl_out + delta).clamp(0.0, 1.0);
                        pixel[channel] = linear_to_srgb(pc.powf(2.2));
                    }
                } else if luma_nr > 0.0 {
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
            let nr_damp = 1.0 - 0.40 * luma_nr;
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
