//! Virtualized 60k+ Thumbnail Grid `Canvas` renderer, hit-tester, and geometry
//! helpers (`winio` M2 + M3).

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    catalog,
    controller::{
        DEFAULT_THUMBNAIL_WIDTH, GridSelectionMode, ImageSelection, THUMBNAIL_GAP,
        format_tooltip_capture_time, grid_columns_for, has_develop_recipe, path_display_name,
        thumbnail_display_path_for,
    },
    preview::{PreviewCache, PreviewState},
    rendering::{RenderIdentity, RenderVariant},
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

pub const GRID_PADDING: f64 = 16.0;
pub const TILE_CAPTION_HEIGHT: f64 = 40.0;
pub const TILE_INNER_PAD: f64 = 8.0;
const HOLD_PREVIEW_CARD_PAD: f64 = 12.0;
const HOLD_PREVIEW_FOOTER_HEIGHT: f64 = 38.0;
const HOLD_PREVIEW_FOOTER_GAP: f64 = 8.0;

#[derive(Clone, Copy, Debug)]
pub struct HoldPreviewLayout {
    pub card_rect: Rect,
    pub image_area: Rect,
    pub footer_rect: Rect,
}

/// Computes the centered, aspect-fitted geometry for the press-and-hold preview
/// card inside `viewport`. The card is significantly large while always leaving
/// visible margins inside the grid canvas so it remains clearly smaller than
/// the full window.
pub fn hold_preview_card_layout(
    viewport: Size,
    image_dims: Option<(u32, u32)>,
) -> HoldPreviewLayout {
    let vw = viewport.width.max(1.0);
    let vh = viewport.height.max(1.0);
    let margin_x = (vw * 0.10).clamp(24.0, 96.0).min((vw * 0.25).max(8.0));
    let margin_y = (vh * 0.08).clamp(20.0, 72.0).min((vh * 0.25).max(8.0));
    let max_card_w = (vw - margin_x * 2.0).max(120.0).min(vw);
    let max_card_h = (vh - margin_y * 2.0).max(120.0).min(vh);

    let avail_img_w = (max_card_w - HOLD_PREVIEW_CARD_PAD * 2.0).max(40.0);
    let avail_img_h = (max_card_h
        - HOLD_PREVIEW_CARD_PAD * 2.0
        - HOLD_PREVIEW_FOOTER_HEIGHT
        - HOLD_PREVIEW_FOOTER_GAP)
        .max(40.0);

    let (card_w, card_h) = match image_dims {
        Some((iw, ih)) if iw > 0 && ih > 0 => {
            let scale = (avail_img_w / f64::from(iw)).min(avail_img_h / f64::from(ih));
            let fitted_w = (f64::from(iw) * scale).max(1.0);
            let fitted_h = (f64::from(ih) * scale).max(1.0);
            let min_card_w = 340.0_f64.min(max_card_w);
            let min_card_h = (HOLD_PREVIEW_CARD_PAD * 2.0
                + HOLD_PREVIEW_FOOTER_HEIGHT
                + HOLD_PREVIEW_FOOTER_GAP
                + 16.0)
                .min(max_card_h);
            let w = (fitted_w + HOLD_PREVIEW_CARD_PAD * 2.0).clamp(min_card_w, max_card_w);
            let h = (fitted_h
                + HOLD_PREVIEW_CARD_PAD * 2.0
                + HOLD_PREVIEW_FOOTER_HEIGHT
                + HOLD_PREVIEW_FOOTER_GAP)
                .clamp(min_card_h, max_card_h);
            (w, h)
        }
        _ => {
            let w = (max_card_w * 0.72).clamp(320.0_f64.min(max_card_w), max_card_w);
            let h = (max_card_h * 0.72).clamp(240.0_f64.min(max_card_h), max_card_h);
            (w, h)
        }
    };

    let cx = ((vw - card_w) * 0.5).max(0.0);
    let cy = ((vh - card_h) * 0.5).max(0.0);
    let card_rect = Rect::new(Point::new(cx, cy), Size::new(card_w, card_h));
    let inner_w = (card_w - HOLD_PREVIEW_CARD_PAD * 2.0).max(1.0);
    let inner_h = (card_h - HOLD_PREVIEW_CARD_PAD * 2.0).max(1.0);
    let footer_h = if inner_h >= HOLD_PREVIEW_FOOTER_HEIGHT + HOLD_PREVIEW_FOOTER_GAP + 16.0 {
        HOLD_PREVIEW_FOOTER_HEIGHT
    } else {
        (inner_h - HOLD_PREVIEW_FOOTER_GAP - 16.0).clamp(0.0, HOLD_PREVIEW_FOOTER_HEIGHT)
    };
    let footer_gap = if footer_h > 0.0 {
        HOLD_PREVIEW_FOOTER_GAP
    } else {
        0.0
    };
    let image_h = (inner_h - footer_h - footer_gap).max(1.0);
    let image_area = Rect::new(
        Point::new(cx + HOLD_PREVIEW_CARD_PAD, cy + HOLD_PREVIEW_CARD_PAD),
        Size::new(inner_w, image_h),
    );
    let footer_rect = Rect::new(
        Point::new(
            cx + HOLD_PREVIEW_CARD_PAD,
            image_area.origin.y + image_area.size.height + footer_gap,
        ),
        Size::new(inner_w, footer_h),
    );
    HoldPreviewLayout {
        card_rect,
        image_area,
        footer_rect,
    }
}

/// Active press-and-hold large preview overlay shown while holding the left
/// mouse button on a thumbnail in selection editor mode.
pub struct GridHoldPreview<'a> {
    pub path: &'a Path,
    pub display_path: &'a Path,
    pub identity: RenderIdentity,
    pub preview_variant: RenderVariant,
    pub previews: &'a PreviewCache,
    pub is_selected_member: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct GridMetrics {
    pub columns: usize,
    pub tile_width: f64,
    pub tile_height: f64,
    pub row_stride: f64,
    pub total_rows: usize,
    pub total_height: f64,
    pub left_margin: f64,
}

impl GridMetrics {
    pub fn compute(viewport: Size, image_count: usize, thumbnail_width: u32) -> Self {
        let avail_w = (viewport.width - GRID_PADDING * 2.0).max(f64::from(DEFAULT_THUMBNAIL_WIDTH));
        let columns = grid_columns_for(avail_w as f32, thumbnail_width);
        let tile_width = f64::from(thumbnail_width);
        let tile_height = tile_width + TILE_CAPTION_HEIGHT;
        let gap = f64::from(THUMBNAIL_GAP);
        let row_stride = tile_height + gap;
        let total_rows = image_count.div_ceil(columns);
        let total_height = if total_rows == 0 {
            0.0
        } else {
            GRID_PADDING * 2.0 + (total_rows as f64) * row_stride - gap
        };
        let row_width = (columns as f64) * tile_width + ((columns.saturating_sub(1)) as f64) * gap;
        let left_margin = ((viewport.width - row_width) / 2.0).max(GRID_PADDING);
        Self {
            columns,
            tile_width,
            tile_height,
            row_stride,
            total_rows,
            total_height,
            left_margin,
        }
    }

    pub fn visible_rows(&self, scroll_y: f64, viewport_h: f64) -> Range<usize> {
        if self.total_rows == 0 || viewport_h <= 0.0 {
            return 0..0;
        }
        let start = ((scroll_y - GRID_PADDING).max(0.0) / self.row_stride).floor() as usize;
        let end = (((scroll_y + viewport_h - GRID_PADDING).max(0.0) / self.row_stride).ceil()
            as usize)
            .min(self.total_rows);
        start.min(end)..end
    }

    pub fn tile_rect(&self, index: usize, scroll_y: f64) -> Rect {
        let row = index / self.columns;
        let col = index % self.columns;
        let gap = f64::from(THUMBNAIL_GAP);
        let x = self.left_margin + (col as f64) * (self.tile_width + gap);
        let y = GRID_PADDING + (row as f64) * self.row_stride - scroll_y;
        Rect::new(
            Point::new(x, y),
            Size::new(self.tile_width, self.tile_height),
        )
    }

    pub fn hit_test(&self, pos: Point, scroll_y: f64, image_count: usize) -> Option<usize> {
        let gap = f64::from(THUMBNAIL_GAP);
        let rel_x = pos.x - self.left_margin;
        let rel_y = pos.y + scroll_y - GRID_PADDING;
        if rel_x < 0.0 || rel_y < 0.0 {
            return None;
        }
        let col_stride = self.tile_width + gap;
        let col = (rel_x / col_stride).floor() as usize;
        if col >= self.columns || (rel_x - (col as f64) * col_stride) > self.tile_width {
            return None;
        }
        let row = (rel_y / self.row_stride).floor() as usize;
        if (rel_y - (row as f64) * self.row_stride) > self.tile_height {
            return None;
        }
        let index = row * self.columns + col;
        (index < image_count).then_some(index)
    }

    pub fn scroll_y_to_reveal(&self, index: usize, current_scroll_y: f64, viewport_h: f64) -> f64 {
        let row = index / self.columns;
        let top = GRID_PADDING + (row as f64) * self.row_stride;
        let bottom = top + self.tile_height + GRID_PADDING;
        let max_scroll = (self.total_height - viewport_h).max(0.0);
        if top < current_scroll_y {
            top.clamp(0.0, max_scroll)
        } else if bottom > current_scroll_y + viewport_h {
            (bottom - viewport_h).clamp(0.0, max_scroll)
        } else {
            current_scroll_y.clamp(0.0, max_scroll)
        }
    }
}

pub struct GridPaintContext<'a> {
    pub images: &'a [PathBuf],
    pub selection: &'a ImageSelection,
    pub hovered_index: Option<usize>,
    pub scroll_y: f64,
    pub thumbnail_width: u32,
    pub developed: bool,
    pub recipes: Option<&'a HashMap<PathBuf, catalog::RecipeEntry>>,
    pub companions: &'a HashMap<PathBuf, PathBuf>,
    pub capture_times: &'a HashMap<PathBuf, SystemTime>,
    pub selection_mode: &'a GridSelectionMode,
    pub active_selection_members: &'a HashSet<PathBuf>,
    pub thumbnails: &'a PreviewCache,
    pub image_cache: &'a mut CanvasImageCache,
    pub palette: ThemePalette,
    pub empty_message: &'a str,
    pub empty_action_label: Option<&'a str>,
    pub empty_action_rect: Option<Rect>,
    pub hover_tooltip: Option<(Rect, &'a [String])>,
    pub hold_preview: Option<GridHoldPreview<'a>>,
}

/// Paints the virtualized thumbnail grid onto `ctx`, returning `(metrics, visible_rows, device_lost)`.
pub fn paint_thumbnail_grid(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    params: &mut GridPaintContext<'_>,
) -> Result<(GridMetrics, Range<usize>, bool)> {
    ctx.clear(params.palette.photo_canvas_bg())?;
    ctx.set_interpolation_mode(InterpolationMode::Linear);
    params.empty_action_rect = None;

    let metrics = GridMetrics::compute(viewport, params.images.len(), params.thumbnail_width);
    if params.images.is_empty() {
        let font = ui::canvas_font(13.5, FontWeight::Normal);
        let measured = ctx.measure_str(font.clone(), params.empty_message)?;
        let y_shift = if params.empty_action_label.is_some() {
            -26.0
        } else {
            0.0
        };
        let pos = Point::new(
            ((viewport.width - measured.width) / 2.0).max(16.0),
            ((viewport.height - measured.height) / 2.0 + y_shift).max(16.0),
        );
        ctx.draw_str(
            SolidColorBrush::new(ui::rgb(ui::TEXT_DIM)),
            font,
            RelativePoint::zero(),
            pos,
            params.empty_message,
        )?;
        if let Some(action) = params.empty_action_label {
            let btn_font = ui::canvas_font(12.5, FontWeight::SemiBold);
            let btn_m = ctx.measure_str(btn_font.clone(), action)?;
            let btn_w = (btn_m.width + 36.0).clamp(180.0, (viewport.width - 32.0).max(180.0));
            let btn_h = 34.0;
            let btn_rect = Rect::new(
                Point::new(
                    (viewport.width - btn_w) / 2.0,
                    pos.y + measured.height + 16.0,
                ),
                Size::new(btn_w, btn_h),
            );
            draw_badge(
                ctx,
                btn_rect,
                params.palette.accent(),
                params.palette.accent(),
                params.palette.system.selection_text,
                btn_font,
                action,
            )?;
            params.empty_action_rect = Some(btn_rect);
        }
        return Ok((metrics, 0..0, false));
    }

    let visible_rows = metrics.visible_rows(params.scroll_y, viewport.height);
    let first = (visible_rows.start * metrics.columns).min(params.images.len());
    let last = (visible_rows.end * metrics.columns).min(params.images.len());

    let caption_font = ui::canvas_font(12.0, FontWeight::Normal);
    let meta_font = ui::canvas_font(10.5, FontWeight::Normal);
    let badge_font = ui::canvas_font(10.0, FontWeight::SemiBold);
    let radius = Size::new(6.0, 6.0);
    let mut device_lost = false;

    for (offset, path) in params.images[first..last].iter().enumerate() {
        let index = first + offset;
        let tile = metrics.tile_rect(index, params.scroll_y);
        let selected = params.selection.indices.contains(&index);
        let focused = params.selection.focused == Some(index);
        let hovered = params.hovered_index == Some(index);

        let tile_bg = if selected {
            params.palette.selection_fill()
        } else if hovered {
            ui::rgb(0x1f242e)
        } else {
            params.palette.tile_surface()
        };
        ctx.fill_round_rect(SolidColorBrush::new(tile_bg), tile, radius)?;

        let border_color = if selected || focused {
            params.palette.accent()
        } else if hovered {
            ui::rgb(0x404a5c)
        } else {
            params.palette.tile_border()
        };
        let border_w = if selected || focused { 2.0 } else { 1.0 };
        ctx.draw_round_rect(
            BrushPen::new(SolidColorBrush::new(border_color), border_w),
            tile,
            radius,
        )?;

        let img_area = Rect::new(
            Point::new(
                tile.origin.x + TILE_INNER_PAD,
                tile.origin.y + TILE_INNER_PAD,
            ),
            Size::new(
                tile.size.width - TILE_INNER_PAD * 2.0,
                tile.size.width - TILE_INNER_PAD * 2.0,
            ),
        );
        ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::CANVAS)), img_area)?;

        let display_path =
            thumbnail_display_path_for(path, params.developed, params.recipes, params.companions);
        let identity = render_identity_for_path(&display_path, params.developed, params.recipes);

        match params.thumbnails.state_for(&display_path, identity) {
            PreviewState::Loaded(preview) => {
                match params.image_cache.get_or_upload(ctx, &preview.image) {
                    Ok(drawing_img) => {
                        let (iw, ih) = preview.metadata.output_dimensions;
                        let dst = fitted_rect(img_area, iw, ih);
                        if let Err(err) = ctx.draw_image(drawing_img, dst, None)
                            && err.is_device_lost()
                        {
                            device_lost = true;
                        }
                    }
                    Err(err) => {
                        if err.is_device_lost() {
                            device_lost = true;
                        }
                    }
                }
            }
            PreviewState::Error(_) => {
                draw_truncated_text(
                    ctx,
                    ui::rgb(ui::ERROR_TEXT),
                    meta_font.clone(),
                    Point::new(
                        img_area.origin.x + 8.0,
                        img_area.origin.y + img_area.size.height / 2.0 - 6.0,
                    ),
                    img_area.size.width - 16.0,
                    "Cannot decode",
                )?;
            }
            _ => {
                draw_truncated_text(
                    ctx,
                    ui::rgb(ui::TEXT_FAINT),
                    meta_font.clone(),
                    Point::new(
                        img_area.origin.x + 8.0,
                        img_area.origin.y + img_area.size.height / 2.0 - 6.0,
                    ),
                    img_area.size.width - 16.0,
                    "Loading…",
                )?;
            }
        }

        // Developed badge
        if has_develop_recipe(params.recipes, path) {
            let badge = Rect::new(
                Point::new(
                    img_area.origin.x + img_area.size.width - 34.0,
                    img_area.origin.y + 6.0,
                ),
                Size::new(28.0, 18.0),
            );
            draw_badge(
                ctx,
                badge,
                ui::rgba(ui::FLOATING_BAR),
                params.palette.accent(),
                ui::rgb(ui::TEXT_EMPHASIS),
                badge_font.clone(),
                "DEV",
            )?;
        }

        // Selection editor checkbox badge
        if matches!(params.selection_mode, GridSelectionMode::Editor { .. }) {
            let is_member = params.active_selection_members.contains(path);
            let box_rect = Rect::new(
                Point::new(img_area.origin.x + 6.0, img_area.origin.y + 6.0),
                Size::new(20.0, 20.0),
            );
            let bg = if is_member {
                params.palette.accent()
            } else {
                ui::rgba(ui::FLOATING_BAR)
            };
            draw_badge(
                ctx,
                box_rect,
                bg,
                ui::rgb(ui::TEXT_EMPHASIS),
                ui::rgb(ui::TEXT_EMPHASIS),
                badge_font.clone(),
                if is_member { "✓" } else { "" },
            )?;
        }

        // Filename & capture-time caption
        let name = path_display_name(path);
        let cap_y = tile.origin.y + tile.size.width - 2.0;
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_EMPHASIS),
            caption_font.clone(),
            Point::new(tile.origin.x + TILE_INNER_PAD, cap_y),
            tile.size.width - TILE_INNER_PAD * 2.0,
            &name,
        )?;
        if let Some(time) = params.capture_times.get(path) {
            let formatted = format_tooltip_capture_time(*time);
            draw_truncated_text(
                ctx,
                ui::rgb(ui::TEXT_DIM),
                meta_font.clone(),
                Point::new(tile.origin.x + TILE_INNER_PAD, cap_y + 17.0),
                tile.size.width - TILE_INNER_PAD * 2.0,
                &formatted,
            )?;
        }
    }

    // Press-and-hold large preview overlay (takes precedence over hover tooltips).
    if let Some(hold) = params.hold_preview.as_ref() {
        if paint_hold_preview_overlay(
            ctx,
            viewport,
            hold,
            params.thumbnails,
            params.capture_times,
            params.image_cache,
            params.palette,
        )? {
            device_lost = true;
        }
    } else if let Some((anchor, lines)) = params.hover_tooltip
        && !lines.is_empty()
    {
        let tip_title_font = ui::canvas_font(12.0, FontWeight::SemiBold);
        let tip_body_font = ui::canvas_font(11.0, FontWeight::Normal);
        let pad_x = 12.0;
        let pad_y = 9.0;
        let line_h = 17.0;
        let mut max_w = 180.0_f64;
        for (i, line) in lines.iter().enumerate() {
            let f = if i == 0 {
                tip_title_font.clone()
            } else {
                tip_body_font.clone()
            };
            let w = ctx.measure_str(f, line).map(|s| s.width).unwrap_or(120.0);
            max_w = max_w.max(w);
        }
        let box_w = (max_w + pad_x * 2.0).min((viewport.width - 24.0).max(160.0));
        let box_h = pad_y * 2.0 + (lines.len() as f64) * line_h;
        let mut tx = anchor.origin.x + (anchor.size.width - box_w) * 0.5;
        tx = tx.clamp(12.0, (viewport.width - box_w - 12.0).max(12.0));
        let mut ty = anchor.origin.y + anchor.size.height + 6.0;
        if ty + box_h > viewport.height - 12.0 {
            ty = (anchor.origin.y - box_h - 6.0).max(12.0);
        }
        let tip_rect = Rect::new(Point::new(tx, ty), Size::new(box_w, box_h));
        ctx.fill_round_rect(
            SolidColorBrush::new(ui::rgba(0x161a22f2)),
            tip_rect,
            Size::new(7.0, 7.0),
        )?;
        ctx.draw_round_rect(
            BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER_STRONG)), 1.0),
            tip_rect,
            Size::new(7.0, 7.0),
        )?;
        for (i, line) in lines.iter().enumerate() {
            let (font, color) = if i == 0 {
                (tip_title_font.clone(), ui::rgb(ui::TEXT_EMPHASIS))
            } else {
                (tip_body_font.clone(), ui::rgb(ui::TEXT_DIM))
            };
            draw_truncated_text(
                ctx,
                color,
                font,
                Point::new(tx + pad_x, ty + pad_y + (i as f64) * line_h),
                (box_w - pad_x * 2.0).max(40.0),
                line,
            )?;
        }
    }

    Ok((metrics, visible_rows, device_lost))
}

fn paint_hold_preview_overlay(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    hold: &GridHoldPreview<'_>,
    thumbnails: &PreviewCache,
    capture_times: &HashMap<PathBuf, SystemTime>,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
) -> Result<bool> {
    let mut device_lost = false;

    let full_state =
        hold.previews
            .state_for_variant(hold.display_path, hold.identity, RenderVariant::Full);
    let preview_state =
        hold.previews
            .state_for_variant(hold.display_path, hold.identity, hold.preview_variant);
    let loaded_thumb = thumbnails.loaded_full_frame_for(hold.display_path, hold.identity);

    let (resolved, still_loading_high_res, error_msg) = match full_state {
        PreviewState::Loaded(preview) => (Some(preview), false, None),
        _ => match preview_state {
            PreviewState::Loaded(preview) => (Some(preview), false, None),
            PreviewState::Error(err) => match loaded_thumb {
                Some(thumb) => (Some(thumb), false, None),
                None => (None, false, Some(err)),
            },
            PreviewState::Loading(_) | PreviewState::Unloaded => match loaded_thumb {
                Some(thumb) => (Some(thumb), true, None),
                None => (None, true, None),
            },
        },
    };

    let image_dims = resolved.as_ref().map(|p| p.metadata.output_dimensions);
    let layout = hold_preview_card_layout(viewport, image_dims);

    // Dimmed backdrop scrim over the thumbnail grid.
    ctx.fill_rect(
        SolidColorBrush::new(ui::rgba(ui::PREVIEW_SCRIM)),
        Rect::new(Point::zero(), viewport),
    )?;

    // Subtle outer shadow halo behind the elevated card.
    let shadow_rect = Rect::new(
        Point::new(
            layout.card_rect.origin.x - 6.0,
            layout.card_rect.origin.y - 4.0,
        ),
        Size::new(
            layout.card_rect.size.width + 12.0,
            layout.card_rect.size.height + 12.0,
        ),
    );
    ctx.fill_round_rect(
        SolidColorBrush::new(ui::rgba(ui::PREVIEW_SHADOW)),
        shadow_rect,
        Size::new(14.0, 14.0),
    )?;

    // Elevated card frame & dark photo mat.
    let card_radius = Size::new(10.0, 10.0);
    ctx.fill_round_rect(
        SolidColorBrush::new(ui::rgb(ui::PANEL)),
        layout.card_rect,
        card_radius,
    )?;
    ctx.draw_round_rect(
        BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER_STRONG)), 1.5),
        layout.card_rect,
        card_radius,
    )?;
    ctx.fill_rect(
        SolidColorBrush::new(ui::rgb(ui::CANVAS_DEEP)),
        layout.image_area,
    )?;

    let info_font = ui::canvas_font(12.5, FontWeight::Normal);
    let badge_font = ui::canvas_font(11.0, FontWeight::SemiBold);

    if let Some(preview) = resolved.as_ref() {
        ctx.set_interpolation_mode(InterpolationMode::HighQuality);
        match image_cache.get_or_upload(ctx, &preview.image) {
            Ok(drawing_img) => {
                let (iw, ih) = preview.metadata.output_dimensions;
                let dst = fitted_rect(layout.image_area, iw, ih);
                if let Err(err) = ctx.draw_image(drawing_img, dst, None)
                    && err.is_device_lost()
                {
                    device_lost = true;
                }
            }
            Err(err) => {
                if err.is_device_lost() {
                    device_lost = true;
                }
            }
        }
        if still_loading_high_res
            && layout.image_area.size.height >= 34.0
            && layout.image_area.size.width >= 56.0
        {
            let chip_w = 88.0_f64.min((layout.image_area.size.width - 16.0).max(40.0));
            let chip_rect = Rect::new(
                Point::new(
                    layout.image_area.origin.x + layout.image_area.size.width - chip_w - 8.0,
                    layout.image_area.origin.y + 8.0,
                ),
                Size::new(chip_w, 22.0),
            );
            draw_badge(
                ctx,
                chip_rect,
                ui::rgba(ui::FLOATING_BAR),
                ui::rgb(ui::BORDER_STRONG),
                ui::rgb(ui::TEXT_DIM),
                ui::canvas_font(10.5, FontWeight::Normal),
                "Loading…",
            )?;
        }
    } else if let Some(err) = error_msg {
        let msg = format!("Cannot decode {}: {err}", path_display_name(hold.path));
        let measured = ctx
            .measure_str(info_font.clone(), &msg)
            .unwrap_or(Size::new(180.0, 18.0));
        let avail_w = (layout.image_area.size.width - 32.0).max(40.0);
        let draw_w = measured.width.min(avail_w);
        draw_truncated_text(
            ctx,
            ui::rgb(ui::ERROR_TEXT),
            info_font,
            Point::new(
                layout.image_area.origin.x + (layout.image_area.size.width - draw_w) * 0.5,
                layout.image_area.origin.y
                    + (layout.image_area.size.height - measured.height) * 0.5,
            ),
            avail_w,
            &msg,
        )?;
    } else {
        let msg = format!("Loading {}…", path_display_name(hold.path));
        let measured = ctx
            .measure_str(info_font.clone(), &msg)
            .unwrap_or(Size::new(140.0, 18.0));
        let avail_w = (layout.image_area.size.width - 32.0).max(40.0);
        let draw_w = measured.width.min(avail_w);
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_DIM),
            info_font,
            Point::new(
                layout.image_area.origin.x + (layout.image_area.size.width - draw_w) * 0.5,
                layout.image_area.origin.y
                    + (layout.image_area.size.height - measured.height) * 0.5,
            ),
            avail_w,
            &msg,
        )?;
    }

    // Footer: filename + metadata on the left, hint + membership badge on the right.
    let footer = layout.footer_rect;
    if footer.size.height < 14.0 || footer.size.width < 24.0 {
        return Ok(device_lost);
    }
    let badge_label = if hold.is_selected_member {
        "✓ Selected"
    } else {
        "Not selected"
    };
    let badge_m = ctx
        .measure_str(badge_font.clone(), badge_label)
        .unwrap_or(Size::new(76.0, 14.0));
    let badge_w = (badge_m.width + 20.0)
        .clamp(88.0, 140.0)
        .min((footer.size.width * 0.45).max(64.0))
        .min(footer.size.width);
    let badge_h = 24.0_f64.min(footer.size.height);
    let badge_x = footer.origin.x + footer.size.width - badge_w;
    let badge_y = footer.origin.y + (footer.size.height - badge_h) * 0.5;
    let (badge_bg, badge_border, badge_fg) = if hold.is_selected_member {
        (
            palette.accent(),
            palette.accent(),
            palette.system.selection_text,
        )
    } else {
        (
            ui::rgb(ui::PANEL_SUNK),
            ui::rgb(ui::BORDER_STRONG),
            ui::rgb(ui::TEXT_DIM),
        )
    };
    draw_badge(
        ctx,
        Rect::new(Point::new(badge_x, badge_y), Size::new(badge_w, badge_h)),
        badge_bg,
        badge_border,
        badge_fg,
        badge_font,
        badge_label,
    )?;

    let hint_text = "Space to toggle · Release to close";
    let hint_font = ui::canvas_font(11.0, FontWeight::Normal);
    let hint_m = ctx
        .measure_str(hint_font.clone(), hint_text)
        .unwrap_or(Size::new(180.0, 14.0));
    let left_max_w = if footer.size.width - badge_w - hint_m.width - 28.0 >= 150.0 {
        let hint_x = badge_x - 12.0 - hint_m.width;
        let hint_y = footer.origin.y + (footer.size.height - hint_m.height) * 0.5;
        ctx.draw_str(
            SolidColorBrush::new(ui::rgb(ui::TEXT_FAINT)),
            hint_font,
            RelativePoint::zero(),
            Point::new(hint_x, hint_y),
            hint_text,
        )?;
        (hint_x - footer.origin.x - 12.0).max(0.0)
    } else {
        (badge_x - footer.origin.x - 12.0).max(0.0)
    };

    let title_font = ui::canvas_font(12.5, FontWeight::SemiBold);
    let sub_font = ui::canvas_font(10.5, FontWeight::Normal);
    let name = path_display_name(hold.path);
    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(time) = capture_times.get(hold.path) {
        meta_parts.push(format_tooltip_capture_time(*time));
    }
    if let Some(preview) = resolved.as_ref() {
        let (sw, sh) = preview.metadata.display_source_dimensions();
        if sw > 0 && sh > 0 {
            meta_parts.push(format!("{sw}×{sh}"));
        }
    }
    if meta_parts.is_empty() || footer.size.height < 34.0 {
        let title_m = ctx
            .measure_str(title_font.clone(), &name)
            .unwrap_or(Size::new(100.0, 16.0));
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_EMPHASIS),
            title_font,
            Point::new(
                footer.origin.x,
                footer.origin.y + (footer.size.height - title_m.height) * 0.5,
            ),
            left_max_w,
            &name,
        )?;
    } else {
        let subtitle = meta_parts.join(" · ");
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_EMPHASIS),
            title_font,
            Point::new(footer.origin.x, footer.origin.y + 2.0),
            left_max_w,
            &name,
        )?;
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_DIM),
            sub_font,
            Point::new(footer.origin.x, footer.origin.y + 20.0),
            left_max_w,
            &subtitle,
        )?;
    }

    Ok(device_lost)
}

pub use rekesz::controller::render_identity_for_path;

#[cfg(test)]
mod tests {
    use test_r::test;

    use super::*;

    #[test]
    fn hold_preview_card_layout_is_large_centered_and_smaller_than_viewport() {
        let viewport = Size::new(1200.0, 800.0);

        for dims in [
            Some((4000, 3000)),
            Some((3000, 4000)),
            Some((6000, 1500)),
            None,
        ] {
            let layout = hold_preview_card_layout(viewport, dims);
            // Strictly smaller than the grid viewport with visible margins on all sides.
            assert!(layout.card_rect.origin.x >= 24.0);
            assert!(layout.card_rect.origin.y >= 20.0);
            assert!(
                layout.card_rect.origin.x + layout.card_rect.size.width <= viewport.width - 24.0
            );
            assert!(
                layout.card_rect.origin.y + layout.card_rect.size.height <= viewport.height - 20.0
            );

            // Centered horizontally and vertically.
            let center_x = layout.card_rect.origin.x + layout.card_rect.size.width * 0.5;
            let center_y = layout.card_rect.origin.y + layout.card_rect.size.height * 0.5;
            assert!((center_x - viewport.width * 0.5).abs() < 1e-6);
            assert!((center_y - viewport.height * 0.5).abs() < 1e-6);

            // Significantly larger than a standard 216px thumbnail.
            assert!(
                layout
                    .image_area
                    .size
                    .width
                    .max(layout.image_area.size.height)
                    >= 500.0
            );

            // Image area and footer sit inside card_rect without overlap.
            assert!(layout.image_area.origin.y >= layout.card_rect.origin.y);
            assert!(
                layout.image_area.origin.y + layout.image_area.size.height
                    < layout.footer_rect.origin.y
            );
            assert!(
                layout.footer_rect.origin.y + layout.footer_rect.size.height
                    <= layout.card_rect.origin.y + layout.card_rect.size.height
            );
        }

        let landscape = hold_preview_card_layout(viewport, Some((4000, 3000)));
        assert!(landscape.image_area.size.width > landscape.image_area.size.height);

        let portrait = hold_preview_card_layout(viewport, Some((3000, 4000)));
        assert!(portrait.image_area.size.height > portrait.image_area.size.width);

        // Handles compact and tiny viewports, extreme panoramas, and zero dimensions cleanly.
        for (vp, dims) in [
            (Size::new(260.0, 220.0), Some((4000, 3000))),
            (Size::new(100.0, 55.0), Some((4000, 3000))),
            (Size::new(1200.0, 800.0), Some((10_000, 100))),
            (Size::new(1200.0, 800.0), Some((100, 10_000))),
            (Size::new(1200.0, 800.0), Some((0, 0))),
        ] {
            let l = hold_preview_card_layout(vp, dims);
            assert!(l.card_rect.size.width <= vp.width + 1e-6);
            assert!(l.card_rect.size.height <= vp.height + 1e-6);
            assert!(l.image_area.size.width > 0.0);
            assert!(l.image_area.size.height > 0.0);
            assert!(
                l.footer_rect.origin.y + l.footer_rect.size.height
                    <= l.card_rect.origin.y + l.card_rect.size.height + 1e-6,
                "footer must stay inside card_rect for vp={vp:?}, dims={dims:?}"
            );
        }
        // Extreme wide panorama on a normal viewport preserves the full 38px footer.
        let wide_pano = hold_preview_card_layout(Size::new(1200.0, 800.0), Some((10_000, 100)));
        assert!(wide_pano.footer_rect.size.height >= HOLD_PREVIEW_FOOTER_HEIGHT - 1e-6);
    }
}
