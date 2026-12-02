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
    rendering::{RenderIdentity, RenderMode},
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

pub const GRID_PADDING: f64 = 16.0;
pub const TILE_CAPTION_HEIGHT: f64 = 40.0;
pub const TILE_INNER_PAD: f64 = 8.0;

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

    // Crisp elevated hover tooltip card painted directly on canvas (works reliably
    // across Wayland, X11, Windows, and macOS without popup-grab issues).
    if let Some((anchor, lines)) = params.hover_tooltip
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

pub fn render_identity_for_path(
    path: &Path,
    developed: bool,
    recipes: Option<&HashMap<PathBuf, catalog::RecipeEntry>>,
) -> RenderIdentity {
    if developed && let Some(entry) = recipes.and_then(|map| map.get(path)) {
        return RenderIdentity {
            mode: RenderMode::Developed,
            recipe_digest: entry.digest,
            renderer_model: catalog::RENDERER_MODEL_VERSION,
        };
    }
    RenderIdentity::default()
}
