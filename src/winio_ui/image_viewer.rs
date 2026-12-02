//! Single-image Fit / 1:1 Pan & Zoom viewer `Canvas` painter and face bounding
//! box overlay / manual-draw geometry (`winio` M2 + M3).

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    catalog::people::{AssetFaceOverlay, FaceAssignmentKind},
    controller::{ImageViewState, ZoomLevel, face_overlay_bounds, path_display_name},
    preview::PreviewState,
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

pub struct ViewerPaintParams<'a> {
    pub state: &'a ImageViewState,
    pub preview: &'a PreviewState,
    pub image_cache: &'a mut CanvasImageCache,
    pub palette: ThemePalette,
    pub show_faces: bool,
    pub faces: &'a [AssetFaceOverlay],
    pub draw_face_rect: Option<[f32; 4]>,
    pub scale_factor: f64,
}

/// Paints the single-image viewer onto `ctx`, returning `(rendered_image_rect, device_lost)`.
pub fn paint_image_viewer(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    params: &mut ViewerPaintParams<'_>,
) -> Result<(Option<Rect>, bool)> {
    ctx.clear(params.palette.photo_canvas_bg())?;
    ctx.set_interpolation_mode(InterpolationMode::HighQuality);

    let mut device_lost = false;
    let info_font = ui::canvas_font(13.0, FontWeight::Normal);
    let badge_font = ui::canvas_font(11.0, FontWeight::SemiBold);

    match params.preview {
        PreviewState::Loaded(preview) => {
            let drawing_img = match params.image_cache.get_or_upload(ctx, &preview.image) {
                Ok(img) => img,
                Err(err) => {
                    if err.is_device_lost() {
                        device_lost = true;
                    }
                    return Ok((None, device_lost));
                }
            };
            let (iw, ih) = preview.metadata.output_dimensions;
            let dst = match params.state.zoom {
                ZoomLevel::FitWindow => {
                    let padded = Rect::new(
                        Point::new(12.0, 12.0),
                        Size::new(
                            (viewport.width - 24.0).max(1.0),
                            (viewport.height - 24.0).max(1.0),
                        ),
                    );
                    fitted_rect(padded, iw, ih)
                }
                ZoomLevel::ActualSize => {
                    let sf = params.scale_factor.max(1.0);
                    let logical_w = f64::from(iw) / sf;
                    let logical_h = f64::from(ih) / sf;
                    Rect::new(
                        Point::new(
                            (viewport.width - logical_w) / 2.0 + f64::from(params.state.pan.0),
                            (viewport.height - logical_h) / 2.0 + f64::from(params.state.pan.1),
                        ),
                        Size::new(logical_w, logical_h),
                    )
                }
            };

            ctx.push_clip(Rect::new(Point::zero(), viewport))?;
            if let Err(err) = ctx.draw_image(drawing_img, dst, None)
                && err.is_device_lost()
            {
                device_lost = true;
            }

            // Face overlays in Fit mode
            if params.show_faces && params.state.zoom == ZoomLevel::FitWindow {
                for face in params.faces {
                    let b = face_overlay_bounds(&preview.metadata, face.bounds);
                    let x0 = f64::from(b[0].clamp(0.0, 1.0));
                    let y0 = f64::from(b[1].clamp(0.0, 1.0));
                    let x1 = f64::from(b[2].clamp(b[0], 1.0));
                    let y1 = f64::from(b[3].clamp(b[1], 1.0));
                    let face_rect = Rect::new(
                        Point::new(
                            dst.origin.x + x0 * dst.size.width,
                            dst.origin.y + y0 * dst.size.height,
                        ),
                        Size::new(
                            ((x1 - x0) * dst.size.width).max(4.0),
                            ((y1 - y0) * dst.size.height).max(4.0),
                        ),
                    );
                    let (color, label) = match face.kind {
                        FaceAssignmentKind::Confirmed => (
                            ui::rgb(ui::SUCCESS),
                            face.person_name
                                .clone()
                                .unwrap_or_else(|| "Named".to_owned()),
                        ),
                        FaceAssignmentKind::Suggested => (
                            params.palette.accent(),
                            format!(
                                "{}?",
                                face.person_name
                                    .clone()
                                    .unwrap_or_else(|| "Suggested".to_owned())
                            ),
                        ),
                        _ => (ui::rgb(ui::BORDER_STRONG), "Tag…".to_owned()),
                    };
                    ctx.draw_round_rect(
                        BrushPen::new(SolidColorBrush::new(color), 2.0),
                        face_rect,
                        Size::new(3.0, 3.0),
                    )?;
                    let pill = Rect::new(
                        Point::new(
                            face_rect.origin.x,
                            face_rect.origin.y + face_rect.size.height + 2.0,
                        ),
                        Size::new((label.len() as f64 * 7.5 + 16.0).clamp(48.0, 180.0), 20.0),
                    );
                    draw_badge(
                        ctx,
                        pill,
                        ui::rgba(ui::FLOATING_BAR),
                        color,
                        ui::rgb(ui::TEXT_EMPHASIS),
                        badge_font.clone(),
                        &label,
                    )?;
                }

                if let Some(r) = params.draw_face_rect {
                    let draw_rect = Rect::new(
                        Point::new(
                            dst.origin.x + f64::from(r[0]) * dst.size.width,
                            dst.origin.y + f64::from(r[1]) * dst.size.height,
                        ),
                        Size::new(
                            (f64::from(r[2] - r[0]) * dst.size.width).max(2.0),
                            (f64::from(r[3] - r[1]) * dst.size.height).max(2.0),
                        ),
                    );
                    ctx.draw_rect(
                        BrushPen::new(SolidColorBrush::new(params.palette.accent()), 2.0),
                        draw_rect,
                    )?;
                }
            }
            ctx.pop_clip()?;

            Ok((Some(dst), device_lost))
        }
        PreviewState::Error(error) => {
            let msg = format!(
                "Cannot render {}: {error}",
                path_display_name(&params.state.path)
            );
            let measured = ctx
                .measure_str(info_font.clone(), &msg)
                .unwrap_or(Size::new(200.0, 18.0));
            let avail_w = (viewport.width - 48.0).max(0.0);
            let draw_w = measured.width.min(avail_w);
            let x = ((viewport.width - draw_w) * 0.5).max(24.0);
            let y = ((viewport.height - measured.height) * 0.5).max(16.0);
            draw_truncated_text(
                ctx,
                params.palette.error_text(),
                info_font,
                Point::new(x, y),
                avail_w,
                &msg,
            )?;
            Ok((None, false))
        }
        _ => {
            let msg = format!("Rendering {}…", path_display_name(&params.state.path));
            let measured = ctx
                .measure_str(info_font.clone(), &msg)
                .unwrap_or(Size::new(160.0, 18.0));
            let avail_w = (viewport.width - 48.0).max(0.0);
            let draw_w = measured.width.min(avail_w);
            let x = ((viewport.width - draw_w) * 0.5).max(24.0);
            let y = ((viewport.height - measured.height) * 0.5).max(16.0);
            draw_truncated_text(
                ctx,
                params.palette.dim_text(),
                info_font,
                Point::new(x, y),
                avail_w,
                &msg,
            )?;
            Ok((None, false))
        }
    }
}
