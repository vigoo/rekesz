//! Develop Mode `Canvas` painters and pixel-exact hit-testing (`winio` UI).
//!
//! - [`paint_develop_workspace`] paints the dark photo canvas (Fit / 1:1 zoom,
//!   instant Original hold-compare badge, interactive Crop & Straighten overlay)
//!   and the bottom thumbnail filmstrip.
//! - [`paint_develop_panel`] paints the scrollable right Develop controls panel
//!   (Auto Tone / Crop / Undo / Redo / Reset toolbar, collapsible sections,
//!   bi-directional sliders, clickable numeric value cells for inline `Edit`,
//!   interactive Tone Curve graph, Auto Straighten & Auto Crop buttons, and
//!   clickable edit History list).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    catalog::{DevelopRecipe, RecipeEntry},
    controller::{
        CropAspectPreset, CropHandle, DEVELOP_STRIP_HEIGHT, DevelopModeState, DevelopParam,
        DevelopSection, DevelopTool, ToneCurveChannel, ZoomLevel, path_display_name,
        render_identity_for_path,
    },
    preview::{DecodedPreview, PreviewCache, PreviewState},
    rendering::RenderVariant,
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

pub const STRIP_THUMB_W: f64 = 72.0;
pub const STRIP_THUMB_H: f64 = 64.0;
pub const STRIP_GAP: f64 = 8.0;
pub const STRIP_PAD_X: f64 = 12.0;
pub const DEVELOP_STRIP_THUMB_WIDTH_PX: u32 = 160;

/// Pixel-exact hit targets recorded during [`paint_develop_workspace`].
#[derive(Clone, Debug, Default)]
pub struct DevelopWorkspaceLayout {
    pub photo_viewport: Rect,
    pub image_rect: Option<Rect>,
    pub strip_rect: Rect,
    pub strip_content_width: f64,
    pub strip_items: Vec<(usize, Rect)>,
    pub crop_box_rect: Option<Rect>,
    pub crop_handles: Vec<(CropHandle, Rect)>,
}

impl DevelopWorkspaceLayout {
    pub fn hit_strip(&self, pos: Point) -> Option<usize> {
        if !rect_contains(self.strip_rect, pos) {
            return None;
        }
        self.strip_items
            .iter()
            .find(|(_, r)| rect_contains(*r, pos))
            .map(|(idx, _)| *idx)
    }

    pub fn hit_crop_handle(&self, pos: Point) -> Option<CropHandle> {
        for (handle, r) in &self.crop_handles {
            if rect_contains(*r, pos) {
                return Some(*handle);
            }
        }
        if let Some(box_rect) = self.crop_box_rect
            && rect_contains(box_rect, pos)
        {
            return Some(CropHandle::Move);
        }
        None
    }
}

/// Interactive targets inside the right Develop panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DevelopPanelAction {
    AutoTone,
    ToggleCropTool,
    Undo,
    Redo,
    ResetAll,
    ToggleSection(DevelopSection),
    AutoStraighten,
    AutoCropBorders,
    ResetCrop,
    SetCropAspect(CropAspectPreset),
    ToggleMonochrome,
    ResetWhiteBalance,
    ClearUpright,
    ClearHealSpots,
    SetCurveChannel(ToneCurveChannel),
    ResetToneCurve,
    SelectHistoryStep(i64),
    DiscardHistory,
}

#[derive(Clone, Debug)]
pub struct SliderHitRow {
    pub param: DevelopParam,
    pub label_rect: Rect,
    pub track_rect: Rect,
    pub value_rect: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct DevelopPanelLayout {
    pub header_height: f64,
    pub total_height: f64,
    pub header_buttons: Vec<(DevelopPanelAction, Rect)>,
    pub buttons: Vec<(DevelopPanelAction, Rect)>,
    pub sliders: Vec<SliderHitRow>,
    pub curve_graph_rect: Option<Rect>,
}

impl DevelopPanelLayout {
    pub fn hit_button(&self, pos: Point) -> Option<DevelopPanelAction> {
        if pos.y < self.header_height {
            return self
                .header_buttons
                .iter()
                .rev()
                .find(|(_, r)| rect_contains(*r, pos))
                .map(|(act, _)| *act);
        }
        self.buttons
            .iter()
            .rev()
            .find(|(_, r)| rect_contains(*r, pos))
            .map(|(act, _)| *act)
    }

    pub fn hit_slider_track(&self, pos: Point) -> Option<&SliderHitRow> {
        if pos.y < self.header_height {
            return None;
        }
        self.sliders.iter().find(|row| {
            let top = (row.track_rect.origin.y - 8.0).max(self.header_height);
            let bottom = row.track_rect.origin.y + row.track_rect.size.height + 8.0;
            let expanded = Rect::new(
                Point::new(row.track_rect.origin.x - 4.0, top),
                Size::new(row.track_rect.size.width + 8.0, (bottom - top).max(0.0)),
            );
            rect_contains(expanded, pos)
        })
    }

    pub fn hit_slider_value(&self, pos: Point) -> Option<&SliderHitRow> {
        if pos.y < self.header_height {
            return None;
        }
        self.sliders
            .iter()
            .find(|row| rect_contains(row.value_rect, pos))
    }

    pub fn hit_slider_label(&self, pos: Point) -> Option<&SliderHitRow> {
        if pos.y < self.header_height {
            return None;
        }
        self.sliders
            .iter()
            .find(|row| rect_contains(row.label_rect, pos))
    }

    pub fn slider_row(&self, param: DevelopParam) -> Option<&SliderHitRow> {
        self.sliders.iter().find(|row| row.param == param)
    }
}

#[inline]
pub fn rect_contains(r: Rect, p: Point) -> bool {
    p.x >= r.origin.x
        && p.x <= r.origin.x + r.size.width
        && p.y >= r.origin.y
        && p.y <= r.origin.y + r.size.height
}

pub struct DevelopWorkspacePaintParams<'a> {
    pub state: &'a DevelopModeState,
    pub active_preview: Option<&'a DecodedPreview>,
    pub baseline_preview: Option<&'a DecodedPreview>,
    pub preview_error: Option<&'a str>,
    pub strip_cache: &'a PreviewCache,
    pub recipes: Option<&'a HashMap<PathBuf, RecipeEntry>>,
    pub image_cache: &'a mut CanvasImageCache,
    pub palette: ThemePalette,
    pub scale_factor: f64,
}

/// Returns the true 1:1 pixel dimensions `(width, height)` of the displayed
/// image, using the full source dimensions (adjusted for any active crop) even
/// while a downscaled working preview is temporarily on screen.
pub fn actual_size_dimensions(
    preview: &DecodedPreview,
    recipe: &DevelopRecipe,
    uncropped: bool,
) -> (u32, u32) {
    let (out_w, out_h) = preview.metadata.output_dimensions;
    let (src_w, src_h) = preview.metadata.display_source_dimensions();
    if src_w == 0 || src_h == 0 {
        return (out_w, out_h);
    }
    if !uncropped && let Some(crop) = recipe.crop {
        let orient = preview.metadata.orientation_applied.or_else(|| {
            preview
                .metadata
                .photographic
                .and_then(|p| p.orientation_applied)
        });
        if let Some(cropped) =
            rekesz::rendering::develop::resolved_crop_dimensions(crop, src_w, src_h, orient)
        {
            return cropped;
        }
    }
    (src_w.max(out_w), src_h.max(out_h))
}

/// Paints the Develop photo canvas + bottom filmstrip into `ctx`.
pub fn paint_develop_workspace(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    params: &mut DevelopWorkspacePaintParams<'_>,
) -> Result<(DevelopWorkspaceLayout, bool)> {
    ctx.clear(params.palette.photo_canvas_bg())?;
    ctx.set_interpolation_mode(InterpolationMode::HighQuality);

    let mut device_lost = false;
    let strip_h = f64::from(DEVELOP_STRIP_HEIGHT).min((viewport.height * 0.35).max(60.0));
    let photo_h = (viewport.height - strip_h).max(40.0);

    let mut layout = DevelopWorkspaceLayout {
        photo_viewport: Rect::new(Point::zero(), Size::new(viewport.width, photo_h)),
        strip_rect: Rect::new(Point::new(0.0, photo_h), Size::new(viewport.width, strip_h)),
        ..DevelopWorkspaceLayout::default()
    };

    // --- 1. Photo Canvas ---
    let showing_original = params.state.comparing_original;
    let chosen_preview = if showing_original || params.state.tool == DevelopTool::Crop {
        // In Crop tool mode we show the uncropped/baseline-aligned preview if
        // available, or active preview if baseline isn't ready yet.
        params.baseline_preview.or(params.active_preview)
    } else {
        params.active_preview.or(params.baseline_preview)
    };

    let info_font = ui::canvas_font(13.0, FontWeight::Normal);
    let badge_font = ui::canvas_font(11.0, FontWeight::SemiBold);

    let mut loading_full_1to1 = false;
    ctx.push_clip(layout.photo_viewport)?;
    if let Some(preview) = chosen_preview {
        match params.image_cache.get_or_upload(ctx, &preview.image) {
            Ok(drawing_img) => {
                let (iw, ih) = preview.metadata.output_dimensions;
                let uncropped = showing_original || params.state.tool == DevelopTool::Crop;
                let dst = match params.state.zoom {
                    ZoomLevel::FitWindow => {
                        let padded = Rect::new(
                            Point::new(16.0, 16.0),
                            Size::new(
                                (layout.photo_viewport.size.width - 32.0).max(1.0),
                                (layout.photo_viewport.size.height - 32.0).max(1.0),
                            ),
                        );
                        fitted_rect(padded, iw, ih)
                    }
                    ZoomLevel::ActualSize => {
                        let (full_w, full_h) =
                            actual_size_dimensions(preview, &params.state.draft_recipe, uncropped);
                        if iw + 2 < full_w || ih + 2 < full_h {
                            loading_full_1to1 = true;
                        }
                        let sf = params.scale_factor.max(1.0);
                        let logical_w = f64::from(full_w) / sf;
                        let logical_h = f64::from(full_h) / sf;
                        Rect::new(
                            Point::new(
                                (layout.photo_viewport.size.width - logical_w) / 2.0
                                    + f64::from(params.state.pan.0),
                                (layout.photo_viewport.size.height - logical_h) / 2.0
                                    + f64::from(params.state.pan.1),
                            ),
                            Size::new(logical_w, logical_h),
                        )
                    }
                };
                if let Err(err) = ctx.draw_image(drawing_img, dst, None)
                    && err.is_device_lost()
                {
                    device_lost = true;
                }
                layout.image_rect = Some(dst);

                // Interactive Crop & Straighten overlay
                if params.state.tool == DevelopTool::Crop && !showing_original {
                    paint_crop_overlay(ctx, dst, params.state, params.palette, &mut layout)?;
                }
            }
            Err(err) => {
                if err.is_device_lost() {
                    device_lost = true;
                }
            }
        }
    } else if let Some(err_msg) = params.preview_error {
        let msg = format!("Cannot render photo: {err_msg}");
        draw_truncated_text(
            ctx,
            params.palette.error_text(),
            info_font.clone(),
            Point::new(24.0, photo_h * 0.5 - 10.0),
            (viewport.width - 48.0).max(40.0),
            &msg,
        )?;
    } else if let Some(path) = params.state.active_path() {
        let msg = format!("Rendering {}…", path_display_name(path));
        draw_truncated_text(
            ctx,
            params.palette.dim_text(),
            info_font.clone(),
            Point::new(24.0, photo_h * 0.5 - 10.0),
            (viewport.width - 48.0).max(40.0),
            &msg,
        )?;
    } else {
        draw_truncated_text(
            ctx,
            params.palette.dim_text(),
            info_font.clone(),
            Point::new(24.0, photo_h * 0.5 - 10.0),
            (viewport.width - 48.0).max(40.0),
            "No photos in this folder to develop.",
        )?;
    }

    // "Original" hold-to-compare badge
    if showing_original {
        let pill = Rect::new(Point::new(16.0, 14.0), Size::new(82.0, 24.0));
        draw_badge(
            ctx,
            pill,
            ui::rgba(ui::FLOATING_BAR),
            params.palette.accent(),
            ui::rgb(ui::TEXT_EMPHASIS),
            badge_font.clone(),
            "Original",
        )?;
    } else if params.state.tool == DevelopTool::Crop {
        let pill = Rect::new(Point::new(16.0, 14.0), Size::new(210.0, 24.0));
        draw_badge(
            ctx,
            pill,
            ui::rgba(ui::FLOATING_BAR),
            params.palette.accent(),
            ui::rgb(ui::TEXT_EMPHASIS),
            badge_font.clone(),
            "Crop mode · Enter apply · Esc cancel",
        )?;
    } else if loading_full_1to1 {
        let pill = Rect::new(Point::new(16.0, 14.0), Size::new(186.0, 24.0));
        draw_badge(
            ctx,
            pill,
            ui::rgba(ui::FLOATING_BAR),
            ui::rgb(ui::BORDER_STRONG),
            ui::rgb(ui::TEXT_EMPHASIS),
            badge_font.clone(),
            "1:1 · Loading full resolution…",
        )?;
    }

    // Transient status hint (e.g. "Auto Tone applied", "No white borders detected")
    if let Some(hint) = &params.state.status_hint {
        let pill_w = (hint.len() as f64 * 7.2 + 24.0).clamp(120.0, 360.0);
        let pill = Rect::new(
            Point::new((viewport.width - pill_w) * 0.5, photo_h - 36.0),
            Size::new(pill_w, 24.0),
        );
        draw_badge(
            ctx,
            pill,
            ui::rgba(ui::FLOATING_BAR),
            ui::rgb(ui::BORDER_STRONG),
            ui::rgb(ui::TEXT_EMPHASIS),
            badge_font,
            hint,
        )?;
    }
    ctx.pop_clip()?;

    // --- 2. Bottom Filmstrip ---
    paint_filmstrip(ctx, params, &mut layout, &mut device_lost)?;

    Ok((layout, device_lost))
}

fn paint_crop_overlay(
    ctx: &mut DrawingContext<'_>,
    dst: Rect,
    state: &DevelopModeState,
    palette: ThemePalette,
    layout: &mut DevelopWorkspaceLayout,
) -> Result<()> {
    let draft = state.crop_draft;
    let cx0 = dst.origin.x + f64::from(draft.left) * dst.size.width;
    let cy0 = dst.origin.y + f64::from(draft.top) * dst.size.height;
    let cx1 = dst.origin.x + f64::from(draft.right) * dst.size.width;
    let cy1 = dst.origin.y + f64::from(draft.bottom) * dst.size.height;
    let crop_rect = Rect::new(
        Point::new(cx0, cy0),
        Size::new((cx1 - cx0).max(4.0), (cy1 - cy0).max(4.0)),
    );
    layout.crop_box_rect = Some(crop_rect);

    // Darkened scrim outside the crop box (4 strips)
    let scrim = SolidColorBrush::new(Color::new(0, 0, 0, 155));
    let top_h = (cy0 - dst.origin.y).max(0.0);
    let bot_y = cy1;
    let bot_h = (dst.origin.y + dst.size.height - bot_y).max(0.0);
    let left_w = (cx0 - dst.origin.x).max(0.0);
    let right_x = cx1;
    let right_w = (dst.origin.x + dst.size.width - right_x).max(0.0);

    if top_h > 0.0 {
        ctx.fill_rect(
            scrim.clone(),
            Rect::new(dst.origin, Size::new(dst.size.width, top_h)),
        )?;
    }
    if bot_h > 0.0 {
        ctx.fill_rect(
            scrim.clone(),
            Rect::new(
                Point::new(dst.origin.x, bot_y),
                Size::new(dst.size.width, bot_h),
            ),
        )?;
    }
    if left_w > 0.0 {
        ctx.fill_rect(
            scrim.clone(),
            Rect::new(
                Point::new(dst.origin.x, cy0),
                Size::new(left_w, crop_rect.size.height),
            ),
        )?;
    }
    if right_w > 0.0 {
        ctx.fill_rect(
            scrim,
            Rect::new(
                Point::new(right_x, cy0),
                Size::new(right_w, crop_rect.size.height),
            ),
        )?;
    }

    // Rule-of-thirds grid lines
    let grid_pen = BrushPen::new(SolidColorBrush::new(Color::new(255, 255, 255, 110)), 1.0);
    for i in 1..=2 {
        let frac = f64::from(i) / 3.0;
        let gx = crop_rect.origin.x + crop_rect.size.width * frac;
        let gy = crop_rect.origin.y + crop_rect.size.height * frac;
        ctx.draw_line(
            grid_pen.clone(),
            Point::new(gx, crop_rect.origin.y),
            Point::new(gx, crop_rect.origin.y + crop_rect.size.height),
        )?;
        ctx.draw_line(
            grid_pen.clone(),
            Point::new(crop_rect.origin.x, gy),
            Point::new(crop_rect.origin.x + crop_rect.size.width, gy),
        )?;
    }

    // Crisp outer border
    ctx.draw_rect(
        BrushPen::new(SolidColorBrush::new(Color::new(255, 255, 255, 235)), 1.5),
        crop_rect,
    )?;

    // 8 draggable handles (corners + edge midpoints)
    let hs = 10.0;
    let half = hs * 0.5;
    let mx = crop_rect.origin.x + crop_rect.size.width * 0.5;
    let my = crop_rect.origin.y + crop_rect.size.height * 0.5;
    let handles = [
        (CropHandle::TopLeft, Point::new(cx0, cy0)),
        (CropHandle::TopRight, Point::new(cx1, cy0)),
        (CropHandle::BottomLeft, Point::new(cx0, cy1)),
        (CropHandle::BottomRight, Point::new(cx1, cy1)),
        (CropHandle::Top, Point::new(mx, cy0)),
        (CropHandle::Bottom, Point::new(mx, cy1)),
        (CropHandle::Left, Point::new(cx0, my)),
        (CropHandle::Right, Point::new(cx1, my)),
    ];
    let fill = SolidColorBrush::new(palette.accent());
    let stroke = BrushPen::new(SolidColorBrush::new(Color::new(255, 255, 255, 240)), 1.5);
    for (kind, pt) in handles {
        let r = Rect::new(Point::new(pt.x - half, pt.y - half), Size::new(hs, hs));
        ctx.fill_rect(fill.clone(), r)?;
        ctx.draw_rect(stroke.clone(), r)?;
        // Slightly larger hit rect for comfortable pointer grab
        let hit = Rect::new(
            Point::new(pt.x - half - 4.0, pt.y - half - 4.0),
            Size::new(hs + 8.0, hs + 8.0),
        );
        layout.crop_handles.push((kind, hit));
    }
    Ok(())
}

fn paint_filmstrip(
    ctx: &mut DrawingContext<'_>,
    params: &mut DevelopWorkspacePaintParams<'_>,
    layout: &mut DevelopWorkspaceLayout,
    device_lost: &mut bool,
) -> Result<()> {
    let strip = layout.strip_rect;
    ctx.push_clip(strip)?;
    ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::PANEL_SUNK)), strip)?;
    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0),
        strip.origin,
        Point::new(strip.origin.x + strip.size.width, strip.origin.y),
    )?;

    let count = params.state.filmstrip.len();
    let step = STRIP_THUMB_W + STRIP_GAP;
    layout.strip_content_width = if count == 0 {
        0.0
    } else {
        STRIP_PAD_X * 2.0
            + count as f64 * STRIP_THUMB_W
            + (count.saturating_sub(1)) as f64 * STRIP_GAP
    };

    let scroll_x = f64::from(params.state.strip_scroll_x).max(0.0);
    let thumb_y = strip.origin.y + ((strip.size.height - STRIP_THUMB_H) * 0.5).max(6.0);

    let first_vis = ((scroll_x - STRIP_PAD_X) / step).floor().max(0.0) as usize;
    let last_vis = (((scroll_x + strip.size.width) / step).ceil() as usize + 1).min(count);

    for idx in first_vis..last_vis {
        let path = &params.state.filmstrip[idx];
        let x = strip.origin.x + STRIP_PAD_X + idx as f64 * step - scroll_x;
        let tile = Rect::new(
            Point::new(x, thumb_y),
            Size::new(STRIP_THUMB_W, STRIP_THUMB_H),
        );
        layout.strip_items.push((idx, tile));

        let is_active = idx == params.state.active_index;
        ctx.fill_round_rect(
            SolidColorBrush::new(ui::rgb(ui::PANEL)),
            tile,
            Size::new(4.0, 4.0),
        )?;

        let identity = render_identity_for_path(path, true, params.recipes);
        let strip_variant = RenderVariant::Thumbnail {
            width: DEVELOP_STRIP_THUMB_WIDTH_PX,
        };
        if let PreviewState::Loaded(preview) =
            params
                .strip_cache
                .state_for_variant(path, identity, strip_variant)
        {
            match params.image_cache.get_or_upload(ctx, &preview.image) {
                Ok(img) => {
                    let inner = Rect::new(
                        Point::new(tile.origin.x + 2.0, tile.origin.y + 2.0),
                        Size::new(tile.size.width - 4.0, tile.size.height - 4.0),
                    );
                    let dst = fitted_rect(
                        inner,
                        preview.metadata.output_dimensions.0,
                        preview.metadata.output_dimensions.1,
                    );
                    if let Err(err) = ctx.draw_image(img, dst, None)
                        && err.is_device_lost()
                    {
                        *device_lost = true;
                    }
                }
                Err(err) => {
                    if err.is_device_lost() {
                        *device_lost = true;
                    }
                }
            }
        }

        // Edited indicator dot in top-right corner
        if params.recipes.is_some_and(|m| m.contains_key(path)) {
            let dot = Rect::new(
                Point::new(tile.origin.x + tile.size.width - 10.0, tile.origin.y + 4.0),
                Size::new(6.0, 6.0),
            );
            ctx.fill_round_rect(
                SolidColorBrush::new(params.palette.accent()),
                dot,
                Size::new(3.0, 3.0),
            )?;
        }

        // Active border
        let (border_color, border_w) = if is_active {
            (params.palette.accent(), 2.5)
        } else {
            (ui::rgb(ui::BORDER_STRONG), 1.0)
        };
        ctx.draw_round_rect(
            BrushPen::new(SolidColorBrush::new(border_color), border_w),
            tile,
            Size::new(4.0, 4.0),
        )?;
    }
    ctx.pop_clip()?;
    Ok(())
}

/// Computes the visible filmstrip path slice (plus a small prefetch margin) for
/// `DEVELOP_STRIP_SCOPE` demand scheduling.
pub fn visible_strip_indices(
    count: usize,
    scroll_x: f32,
    viewport_width: f64,
    margin: usize,
) -> std::ops::Range<usize> {
    if count == 0 {
        return 0..0;
    }
    let step = STRIP_THUMB_W + STRIP_GAP;
    let first = (((f64::from(scroll_x) - STRIP_PAD_X) / step)
        .floor()
        .max(0.0) as usize)
        .saturating_sub(margin);
    let last =
        ((((f64::from(scroll_x) + viewport_width) / step).ceil() as usize) + 1 + margin).min(count);
    first..last.max(first)
}

pub struct DevelopPanelPaintParams<'a> {
    pub state: &'a DevelopModeState,
    pub filename: Option<&'a str>,
    pub orientation_applied: Option<u8>,
    pub editing_param: Option<DevelopParam>,
    pub palette: ThemePalette,
}

/// Paints the scrollable right Develop controls panel and returns its hit layout.
pub fn paint_develop_panel(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    params: &DevelopPanelPaintParams<'_>,
) -> Result<DevelopPanelLayout> {
    ctx.clear(ui::rgb(ui::PANEL_SUNK))?;

    // Left divider
    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0),
        Point::zero(),
        Point::new(0.0, viewport.height),
    )?;

    let mut layout = DevelopPanelLayout::default();
    let x = 12.0;
    let w = (viewport.width - 28.0).max(80.0); // leave 4px right scrollbar room
    let title_font = ui::canvas_font(13.0, FontWeight::SemiBold);
    let section_font = ui::canvas_font(11.5, FontWeight::SemiBold);
    let label_font = ui::canvas_font(11.5, FontWeight::Normal);
    let value_font = ui::canvas_font(11.0, FontWeight::Medium);
    let btn_font = ui::canvas_font(11.0, FontWeight::SemiBold);

    // --- Fixed Top Action Header (non-scrolling) ---
    let header_h = 74.0;
    layout.header_height = header_h;
    let title = params.filename.unwrap_or("Develop");
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_EMPHASIS),
        title_font,
        Point::new(x, 10.0),
        w,
        title,
    )?;

    // Row of 5 quick action buttons: Auto | Crop | Undo | Redo | Reset
    let btn_y = 36.0;
    let btn_h = 26.0;
    let gap = 5.0;
    let btn_w = ((w - gap * 4.0) / 5.0).max(36.0);
    let can_undo = params.state.history.can_undo();
    let can_redo = params.state.history.can_redo();
    let can_reset = !params.state.draft_recipe.is_empty();
    let crop_active = params.state.tool == DevelopTool::Crop;

    let top_buttons = [
        ("Auto", DevelopPanelAction::AutoTone, true, true),
        (
            "Crop",
            DevelopPanelAction::ToggleCropTool,
            true,
            crop_active,
        ),
        ("Undo", DevelopPanelAction::Undo, can_undo, false),
        ("Redo", DevelopPanelAction::Redo, can_redo, false),
        ("Reset", DevelopPanelAction::ResetAll, can_reset, false),
    ];
    for (i, (label, action, enabled, highlighted)) in top_buttons.into_iter().enumerate() {
        let r = Rect::new(
            Point::new(x + i as f64 * (btn_w + gap), btn_y),
            Size::new(btn_w, btn_h),
        );
        paint_panel_button(
            ctx,
            r,
            label,
            enabled,
            highlighted,
            &btn_font,
            params.palette,
        )?;
        if enabled {
            layout.header_buttons.push((action, r));
        }
    }

    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0),
        Point::new(0.0, header_h),
        Point::new(viewport.width, header_h),
    )?;

    // --- Scrollable Sections Body ---
    let body_rect = Rect::new(
        Point::new(0.0, header_h),
        Size::new(viewport.width, (viewport.height - header_h).max(1.0)),
    );
    ctx.push_clip(body_rect)?;

    let scroll_y = f64::from(params.state.panel_scroll_y).max(0.0);
    let mut y = header_h + 8.0 - scroll_y;
    let y_start = y;
    let recipe = &params.state.draft_recipe;

    for &section in DevelopSection::ALL {
        let expanded = params.state.expanded_sections.contains(&section);
        let sec_rect = Rect::new(Point::new(x, y), Size::new(w, 24.0));
        if sec_rect.origin.y + sec_rect.size.height >= header_h
            && sec_rect.origin.y <= viewport.height
        {
            let chevron = if expanded { "▾" } else { "▸" };
            let heading = format!("{chevron}  {}", section.title());
            draw_truncated_text(
                ctx,
                ui::rgb(ui::TEXT_DIM),
                section_font.clone(),
                Point::new(x, y + 4.0),
                w,
                &heading,
            )?;
            layout
                .buttons
                .push((DevelopPanelAction::ToggleSection(section), sec_rect));
        }
        y += 26.0;

        if !expanded {
            ctx.draw_line(
                BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0),
                Point::new(x, y),
                Point::new(x + w, y),
            )?;
            y += 6.0;
            continue;
        }

        // Section-specific controls before/after sliders
        match section {
            DevelopSection::WhiteBalance => {
                if recipe.white_balance.is_some() || recipe.white_balance_increment.is_some() {
                    let r = Rect::new(Point::new(x + w - 68.0, y - 24.0), Size::new(68.0, 20.0));
                    if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                        paint_panel_button(
                            ctx,
                            r,
                            "Reset WB",
                            true,
                            false,
                            &btn_font,
                            params.palette,
                        )?;
                        layout
                            .buttons
                            .push((DevelopPanelAction::ResetWhiteBalance, r));
                    }
                }
            }
            DevelopSection::BlackAndWhite => {
                let bw_on = recipe.monochrome.is_some();
                let r = Rect::new(Point::new(x, y), Size::new(w, 24.0));
                if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                    paint_panel_button(
                        ctx,
                        r,
                        if bw_on {
                            "Black & White: On"
                        } else {
                            "Convert to Black & White"
                        },
                        true,
                        bw_on,
                        &btn_font,
                        params.palette,
                    )?;
                    layout
                        .buttons
                        .push((DevelopPanelAction::ToggleMonochrome, r));
                }
                y += 30.0;
            }
            DevelopSection::ToneCurve => {
                // Channel selector chips + Reset
                let ch_w = ((w - 4.0 * 4.0) / 5.0).max(36.0);
                let channels = [
                    (
                        "RGB",
                        DevelopPanelAction::SetCurveChannel(ToneCurveChannel::Rgb),
                        params.state.curve_channel == ToneCurveChannel::Rgb,
                    ),
                    (
                        "R",
                        DevelopPanelAction::SetCurveChannel(ToneCurveChannel::Red),
                        params.state.curve_channel == ToneCurveChannel::Red,
                    ),
                    (
                        "G",
                        DevelopPanelAction::SetCurveChannel(ToneCurveChannel::Green),
                        params.state.curve_channel == ToneCurveChannel::Green,
                    ),
                    (
                        "B",
                        DevelopPanelAction::SetCurveChannel(ToneCurveChannel::Blue),
                        params.state.curve_channel == ToneCurveChannel::Blue,
                    ),
                    ("Reset", DevelopPanelAction::ResetToneCurve, false),
                ];
                for (i, (lbl, act, active)) in channels.into_iter().enumerate() {
                    let r = Rect::new(
                        Point::new(x + i as f64 * (ch_w + 4.0), y),
                        Size::new(ch_w, 22.0),
                    );
                    if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                        paint_panel_button(ctx, r, lbl, true, active, &btn_font, params.palette)?;
                        layout.buttons.push((act, r));
                    }
                }
                y += 28.0;

                // Point curve graph box
                let graph_h = 120.0;
                let graph_rect = Rect::new(Point::new(x, y), Size::new(w, graph_h));
                if graph_rect.origin.y + graph_h >= header_h
                    && graph_rect.origin.y <= viewport.height
                {
                    paint_tone_curve_graph(ctx, graph_rect, params.state, params.palette)?;
                    layout.curve_graph_rect = Some(graph_rect);
                }
                y += graph_h + 10.0;
            }
            DevelopSection::Geometry => {
                // Auto Straighten + Auto Crop (White Borders) + Reset Crop
                let bw3 = ((w - 8.0) / 3.0).max(60.0);
                let geo_btns = [
                    ("Auto Level", DevelopPanelAction::AutoStraighten, true),
                    ("Auto Crop", DevelopPanelAction::AutoCropBorders, true),
                    (
                        "Reset Crop",
                        DevelopPanelAction::ResetCrop,
                        recipe.crop.is_some(),
                    ),
                ];
                for (i, (lbl, act, enabled)) in geo_btns.into_iter().enumerate() {
                    let r = Rect::new(
                        Point::new(x + i as f64 * (bw3 + 4.0), y),
                        Size::new(bw3, 24.0),
                    );
                    if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                        paint_panel_button(ctx, r, lbl, enabled, false, &btn_font, params.palette)?;
                        if enabled {
                            layout.buttons.push((act, r));
                        }
                    }
                }
                y += 30.0;

                // Aspect ratio preset chips
                let aw = ((w - 5.0 * 3.0) / 6.0).max(32.0);
                for (i, &preset) in CropAspectPreset::ALL.iter().enumerate() {
                    let r = Rect::new(
                        Point::new(x + i as f64 * (aw + 3.0), y),
                        Size::new(aw, 20.0),
                    );
                    if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                        let active = params.state.crop_aspect == preset;
                        paint_panel_button(
                            ctx,
                            r,
                            preset.label(),
                            true,
                            active,
                            &btn_font,
                            params.palette,
                        )?;
                        layout
                            .buttons
                            .push((DevelopPanelAction::SetCropAspect(preset), r));
                    }
                }
                y += 26.0;

                // Optional clear buttons for imported LRC upright / heal spots
                if recipe.upright_homography.is_some() {
                    let r = Rect::new(Point::new(x, y), Size::new(w, 22.0));
                    if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                        paint_panel_button(
                            ctx,
                            r,
                            "Clear Imported Upright",
                            true,
                            false,
                            &btn_font,
                            params.palette,
                        )?;
                        layout.buttons.push((DevelopPanelAction::ClearUpright, r));
                    }
                    y += 28.0;
                }
                if !recipe.heal_spots.is_empty() {
                    let r = Rect::new(Point::new(x, y), Size::new(w, 22.0));
                    if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                        let lbl = format!("Clear {} Imported Spots", recipe.heal_spots.len());
                        paint_panel_button(ctx, r, &lbl, true, false, &btn_font, params.palette)?;
                        layout.buttons.push((DevelopPanelAction::ClearHealSpots, r));
                    }
                    y += 28.0;
                }
            }
            DevelopSection::History => {
                if params.state.history.steps.is_empty() {
                    if y + 18.0 >= header_h && y <= viewport.height {
                        draw_truncated_text(
                            ctx,
                            ui::rgb(ui::TEXT_FAINT),
                            label_font.clone(),
                            Point::new(x + 4.0, y),
                            w - 8.0,
                            "No edits recorded yet",
                        )?;
                    }
                    y += 22.0;
                } else {
                    for step in params.state.history.steps.iter().rev() {
                        let r = Rect::new(Point::new(x, y), Size::new(w, 22.0));
                        if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                            let is_active =
                                params.state.history.active_step == Some(step.step_index);
                            if is_active {
                                ctx.fill_round_rect(
                                    SolidColorBrush::new(params.palette.selection_fill()),
                                    r,
                                    Size::new(4.0, 4.0),
                                )?;
                            }
                            let color = if is_active {
                                ui::rgb(ui::TEXT_EMPHASIS)
                            } else {
                                ui::rgb(ui::TEXT_DIM)
                            };
                            draw_truncated_text(
                                ctx,
                                color,
                                label_font.clone(),
                                Point::new(x + 8.0, y + 3.0),
                                w - 16.0,
                                &step.label,
                            )?;
                            layout
                                .buttons
                                .push((DevelopPanelAction::SelectHistoryStep(step.step_index), r));
                        }
                        y += 24.0;
                    }
                    y += 4.0;
                    let r = Rect::new(Point::new(x, y), Size::new(w, 24.0));
                    if r.origin.y + r.size.height >= header_h && r.origin.y <= viewport.height {
                        paint_panel_button(
                            ctx,
                            r,
                            "Discard history…",
                            true,
                            false,
                            &btn_font,
                            params.palette,
                        )?;
                        layout.buttons.push((DevelopPanelAction::DiscardHistory, r));
                    }
                    y += 28.0;
                }
            }
            _ => {}
        }

        // Render sliders for this section
        let show_sliders = section != DevelopSection::BlackAndWhite || recipe.monochrome.is_some();
        if show_sliders {
            for &param in DevelopParam::section_params(section) {
                let row_h = 34.0;
                if y + row_h >= header_h && y <= viewport.height {
                    let row = paint_slider_row(
                        ctx,
                        x,
                        y,
                        w,
                        param,
                        recipe,
                        params.orientation_applied,
                        params.editing_param == Some(param),
                        &label_font,
                        &value_font,
                        params.palette,
                    )?;
                    layout.sliders.push(row);
                }
                y += row_h;
            }
        }

        ctx.draw_line(
            BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0),
            Point::new(x, y + 2.0),
            Point::new(x + w, y + 2.0),
        )?;
        y += 10.0;
    }

    layout.total_height = (y - y_start) + 16.0;

    // Thin vertical scrollbar indicator on right edge
    let view_h = body_rect.size.height;
    if layout.total_height > view_h {
        let max_scroll = (layout.total_height - view_h).max(1.0);
        let thumb_h = ((view_h / layout.total_height) * view_h).clamp(24.0, view_h);
        let thumb_y = header_h + (scroll_y / max_scroll).clamp(0.0, 1.0) * (view_h - thumb_h);
        let bar = Rect::new(
            Point::new(viewport.width - 6.0, thumb_y),
            Size::new(4.0, thumb_h),
        );
        ctx.fill_round_rect(
            SolidColorBrush::new(ui::rgb(ui::BORDER_STRONG)),
            bar,
            Size::new(2.0, 2.0),
        )?;
    }

    ctx.pop_clip()?;
    Ok(layout)
}

#[allow(clippy::too_many_arguments)]
fn paint_slider_row(
    ctx: &mut DrawingContext<'_>,
    x: f64,
    y: f64,
    w: f64,
    param: DevelopParam,
    recipe: &DevelopRecipe,
    orientation_applied: Option<u8>,
    is_editing_text: bool,
    label_font: &Font,
    value_font: &Font,
    palette: ThemePalette,
) -> Result<SliderHitRow> {
    let spec = param.spec(recipe);
    let val = param.get_with_orientation(recipe, orientation_applied);
    let val_str = param.format_value_with_orientation(recipe, orientation_applied);

    let val_w = 56.0;
    let label_rect = Rect::new(
        Point::new(x, y),
        Size::new((w - val_w - 6.0).max(40.0), 16.0),
    );
    let value_rect = Rect::new(Point::new(x + w - val_w, y - 1.0), Size::new(val_w, 18.0));

    let is_modified = (val - spec.default).abs() >= 1e-3;
    draw_truncated_text(
        ctx,
        if is_modified {
            ui::rgb(ui::TEXT_EMPHASIS)
        } else {
            ui::rgb(ui::TEXT)
        },
        label_font.clone(),
        label_rect.origin,
        label_rect.size.width,
        spec.label,
    )?;

    if !is_editing_text {
        ctx.fill_round_rect(
            SolidColorBrush::new(ui::rgb(ui::PANEL)),
            value_rect,
            Size::new(3.0, 3.0),
        )?;
        ctx.draw_round_rect(
            BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0),
            value_rect,
            Size::new(3.0, 3.0),
        )?;
        draw_truncated_text(
            ctx,
            if is_modified {
                ui::rgb(ui::TEXT_EMPHASIS)
            } else {
                ui::rgb(ui::TEXT_DIM)
            },
            value_font.clone(),
            Point::new(value_rect.origin.x + 5.0, value_rect.origin.y + 1.5),
            val_w - 8.0,
            &val_str,
        )?;
    }

    // Slider track
    let track_y = y + 22.0;
    let track_h = 4.0;
    let track_rect = Rect::new(Point::new(x, track_y), Size::new(w, track_h));
    ctx.fill_round_rect(
        SolidColorBrush::new(ui::rgb(ui::BORDER)),
        track_rect,
        Size::new(2.0, 2.0),
    )?;

    let span = (spec.max - spec.min).max(f32::EPSILON);
    let t = f64::from(((val - spec.min) / span).clamp(0.0, 1.0));
    let thumb_x = x + t * w;

    let fill_color = match param {
        DevelopParam::WbTemperature => {
            if val >= spec.default {
                Color::new(214, 168, 72, 255)
            } else {
                Color::new(88, 148, 224, 255)
            }
        }
        DevelopParam::WbTint => {
            if val >= 0.0 {
                Color::new(196, 98, 178, 255)
            } else {
                Color::new(82, 174, 112, 255)
            }
        }
        _ => palette.accent(),
    };

    if spec.bidirectional {
        let zero_t = f64::from(((0.0 - spec.min) / span).clamp(0.0, 1.0));
        let zero_x = x + zero_t * w;
        let (fx, fw) = if thumb_x >= zero_x {
            (zero_x, (thumb_x - zero_x).max(1.5))
        } else {
            (thumb_x, (zero_x - thumb_x).max(1.5))
        };
        ctx.fill_round_rect(
            SolidColorBrush::new(fill_color),
            Rect::new(Point::new(fx, track_y), Size::new(fw, track_h)),
            Size::new(2.0, 2.0),
        )?;
    } else if t > 0.001 {
        ctx.fill_round_rect(
            SolidColorBrush::new(fill_color),
            Rect::new(Point::new(x, track_y), Size::new((t * w).max(2.0), track_h)),
            Size::new(2.0, 2.0),
        )?;
    }

    // Thumb knob
    let knob = Rect::new(
        Point::new(thumb_x - 5.0, track_y - 3.5),
        Size::new(10.0, 11.0),
    );
    ctx.fill_round_rect(
        SolidColorBrush::new(ui::rgb(ui::TEXT_EMPHASIS)),
        knob,
        Size::new(5.0, 5.0),
    )?;

    Ok(SliderHitRow {
        param,
        label_rect,
        track_rect,
        value_rect,
    })
}

fn paint_panel_button(
    ctx: &mut DrawingContext<'_>,
    rect: Rect,
    label: &str,
    enabled: bool,
    highlighted: bool,
    font: &Font,
    palette: ThemePalette,
) -> Result<()> {
    let bg = if highlighted {
        palette.accent()
    } else if enabled {
        ui::rgb(ui::PANEL)
    } else {
        ui::rgb(ui::PANEL_SUNK)
    };
    let border = if highlighted {
        palette.accent()
    } else {
        ui::rgb(ui::BORDER_STRONG)
    };
    let fg = if highlighted {
        Color::new(255, 255, 255, 255)
    } else if enabled {
        ui::rgb(ui::TEXT_EMPHASIS)
    } else {
        ui::rgb(ui::TEXT_FAINT)
    };
    ctx.fill_round_rect(SolidColorBrush::new(bg), rect, Size::new(5.0, 5.0))?;
    ctx.draw_round_rect(
        BrushPen::new(SolidColorBrush::new(border), 1.0),
        rect,
        Size::new(5.0, 5.0),
    )?;
    let measured = ctx
        .measure_str(font.clone(), label)
        .unwrap_or(Size::new(label.len() as f64 * 6.5, 14.0));
    let tx = rect.origin.x + ((rect.size.width - measured.width) * 0.5).max(4.0);
    let ty = rect.origin.y + ((rect.size.height - measured.height) * 0.5).max(2.0);
    draw_truncated_text(
        ctx,
        fg,
        font.clone(),
        Point::new(tx, ty),
        (rect.size.width - 6.0).max(8.0),
        label,
    )?;
    Ok(())
}

fn paint_tone_curve_graph(
    ctx: &mut DrawingContext<'_>,
    rect: Rect,
    state: &DevelopModeState,
    palette: ThemePalette,
) -> Result<()> {
    ctx.fill_round_rect(
        SolidColorBrush::new(ui::rgb(ui::CANVAS_DEEP)),
        rect,
        Size::new(4.0, 4.0),
    )?;
    ctx.draw_round_rect(
        BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER_STRONG)), 1.0),
        rect,
        Size::new(4.0, 4.0),
    )?;

    // Subtle 4x4 grid + identity diagonal
    let grid_pen = BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0);
    for i in 1..4 {
        let f = f64::from(i) / 4.0;
        let gx = rect.origin.x + rect.size.width * f;
        let gy = rect.origin.y + rect.size.height * f;
        ctx.draw_line(
            grid_pen.clone(),
            Point::new(gx, rect.origin.y),
            Point::new(gx, rect.origin.y + rect.size.height),
        )?;
        ctx.draw_line(
            grid_pen.clone(),
            Point::new(rect.origin.x, gy),
            Point::new(rect.origin.x + rect.size.width, gy),
        )?;
    }
    ctx.draw_line(
        grid_pen,
        Point::new(rect.origin.x, rect.origin.y + rect.size.height),
        Point::new(rect.origin.x + rect.size.width, rect.origin.y),
    )?;

    let curve_color = match state.curve_channel {
        ToneCurveChannel::Rgb => ui::rgb(ui::TEXT_EMPHASIS),
        ToneCurveChannel::Red => Color::new(226, 92, 86, 255),
        ToneCurveChannel::Green => Color::new(92, 198, 118, 255),
        ToneCurveChannel::Blue => Color::new(96, 152, 236, 255),
    };
    let default_pts = [[0.0_f32, 0.0], [1.0, 1.0]];
    let pts = state.active_tone_curve().unwrap_or(&default_pts);
    let parametric = (state.curve_channel == ToneCurveChannel::Rgb)
        .then_some(state.draft_recipe.parametric_curve)
        .flatten();
    let eval_y = |x: f32| -> f32 {
        let y = rekesz::rendering::develop::evaluate_point_curve(pts, x);
        if let Some(controls) = parametric {
            rekesz::rendering::develop::evaluate_parametric_curve(controls, y)
        } else {
            y
        }
    };
    let to_pt = |x: f32, y: f32| -> Point {
        Point::new(
            rect.origin.x + f64::from(x.clamp(0.0, 1.0)) * rect.size.width,
            rect.origin.y + (1.0 - f64::from(y.clamp(0.0, 1.0))) * rect.size.height,
        )
    };
    let curve_pen = BrushPen::new(SolidColorBrush::new(curve_color), 1.8);
    const SEGMENTS: usize = 64;
    let mut prev = to_pt(0.0, eval_y(0.0));
    for i in 1..=SEGMENTS {
        let x = i as f32 / SEGMENTS as f32;
        let next = to_pt(x, eval_y(x));
        ctx.draw_line(curve_pen.clone(), prev, next)?;
        prev = next;
    }
    let dot_fill = SolidColorBrush::new(palette.accent());
    for &p in pts {
        let pt = to_pt(p[0], eval_y(p[0]));
        ctx.fill_round_rect(
            dot_fill.clone(),
            Rect::new(Point::new(pt.x - 3.5, pt.y - 3.5), Size::new(7.0, 7.0)),
            Size::new(3.5, 3.5),
        )?;
    }
    Ok(())
}

/// Converts a pointer X coordinate over a slider track into a quantized
/// parameter value.
pub fn slider_value_from_x(row: &SliderHitRow, x: f64, recipe: &DevelopRecipe) -> f32 {
    let spec = row.param.spec(recipe);
    let t =
        ((x - row.track_rect.origin.x) / row.track_rect.size.width.max(1.0)).clamp(0.0, 1.0) as f32;
    let raw = spec.min + t * (spec.max - spec.min);
    let stepped = if spec.step > 0.0 {
        (raw / spec.step).round() * spec.step
    } else {
        raw
    };
    stepped.clamp(spec.min, spec.max)
}

/// Helper to keep the active filmstrip index scrolled into view.
pub fn ensure_strip_index_visible(
    current_scroll_x: f32,
    active_index: usize,
    total_count: usize,
    viewport_width: f64,
) -> f32 {
    if total_count == 0 || viewport_width <= 0.0 {
        return 0.0;
    }
    let step = STRIP_THUMB_W + STRIP_GAP;
    let content_w = STRIP_PAD_X * 2.0
        + total_count as f64 * STRIP_THUMB_W
        + (total_count.saturating_sub(1)) as f64 * STRIP_GAP;
    let max_scroll = (content_w - viewport_width).max(0.0);
    let item_left = STRIP_PAD_X + active_index as f64 * step;
    let item_right = item_left + STRIP_THUMB_W;
    let mut scroll = f64::from(current_scroll_x).clamp(0.0, max_scroll);
    if item_left < scroll + STRIP_PAD_X {
        scroll = (item_left - STRIP_PAD_X).clamp(0.0, max_scroll);
    } else if item_right > scroll + viewport_width - STRIP_PAD_X {
        scroll = (item_right - viewport_width + STRIP_PAD_X).clamp(0.0, max_scroll);
    }
    scroll as f32
}

/// Formats a compact header metadata string for Develop mode.
pub fn develop_header_label(path: &Path, active_index: usize, total: usize) -> String {
    format!(
        "{}  ({} / {})",
        path_display_name(path),
        active_index + 1,
        total.max(1)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rekesz::{
        catalog::Crop,
        preview::DecodedImage,
        rendering::{RenderMetadata, SourcePipeline},
    };
    use std::sync::Arc;
    use test_r::test;

    #[test]
    fn actual_size_uses_full_source_and_crop_dimensions_even_on_working_preview() {
        let preview = DecodedPreview {
            image: Arc::new(DecodedImage::new(image::DynamicImage::new_rgba8(
                1600, 1067,
            ))),
            metadata: RenderMetadata {
                source_pipeline: SourcePipeline::Raw,
                photographic: None,
                source_dimensions: (6000, 4000),
                output_dimensions: (1600, 1067),
                variant: RenderVariant::Preview {
                    max_width: 1600,
                    max_height: 1200,
                },
                orientation_applied: None,
                face_transform: None,
                develop: None,
            },
        };
        let empty = DevelopRecipe::default();
        assert_eq!(
            actual_size_dimensions(&preview, &empty, false),
            (6000, 4000)
        );

        let cropped = DevelopRecipe {
            crop: Some(Crop {
                left: 0.25,
                top: 0.25,
                right: 0.75,
                bottom: 0.75,
                angle_degrees: 0.0,
                constrain_aspect: false,
            }),
            ..Default::default()
        };
        assert_eq!(
            actual_size_dimensions(&preview, &cropped, false),
            (3000, 2000)
        );
        // Uncropped comparison mode returns full uncropped dimensions
        assert_eq!(
            actual_size_dimensions(&preview, &cropped, true),
            (6000, 4000)
        );
    }
}
