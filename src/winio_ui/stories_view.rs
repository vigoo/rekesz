//! Photo Stories Index & Story Studio `Canvas` painters, hit-testing, and
//! external-browser helper.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::{Command, Stdio},
};

use anyhow::{Result, bail};
use winio::prelude::*;

use rekesz::{
    controller::stories::{StoriesIndexState, StoryStudioState},
    preview::{PreviewCache, PreviewState},
    rendering::{RenderIdentity, RenderVariant},
    stories::{
        MapMode, PhotoGroupLayout, StoryBlock, StoryMediaRef, StoryStatus, StorySummary,
        StoryTheme, VideoSource,
    },
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

const CARD_W: f64 = 300.0;
const CARD_H: f64 = 200.0;
const CARD_GAP: f64 = 16.0;
const PAD: f64 = 20.0;

const BLOCK_PAD: f64 = 16.0;
const BLOCK_GAP: f64 = 10.0;
const STRIP_THUMB_SIZE: f64 = 78.0;
const STRIP_THUMB_GAP: f64 = 6.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoriesIndexHit {
    StoryCard(i64),
    NewStoryCta,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StudioBlockHit {
    Block(String),
    PhotoTile { block_id: String, item_index: usize },
    PhotoFullRowBadge { block_id: String, item_index: usize },
    PhotoRemoveBadge { block_id: String, item_index: usize },
}

/// Active drag-and-drop payload in Story Studio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoriesDragKind {
    Photo { block_id: String, item_index: usize },
    Block { block_id: String },
}

/// Interactive drag-and-drop state tracked across MouseDown → MouseMove → MouseUp.
#[derive(Clone, Debug)]
pub struct StoriesDragState {
    pub kind: StoriesDragKind,
    pub start_pos: Point,
    pub current_pos: Point,
    /// Becomes `true` once the pointer moves at least 5px from `start_pos`.
    pub active: bool,
}

/// Painted block geometry used for drag-and-drop hit-testing and indicators.
#[derive(Clone, Debug)]
pub struct PaintedBlockRect {
    pub index: usize,
    pub block_id: String,
    pub rect: Rect,
    pub is_photo_group: bool,
    pub item_count: usize,
}

/// Interactive hit-target table rebuilt on every paint of the Stories canvas.
#[derive(Clone, Debug, Default)]
pub struct StoriesCanvasState {
    pub scroll_y: f64,
    pub total_height: f64,
    pub index_hits: Vec<(Rect, StoriesIndexHit)>,
    pub studio_hits: Vec<(Rect, StudioBlockHit)>,
    /// Painted block cards used for exact drag-and-drop insertion indicators.
    pub block_rects: Vec<PaintedBlockRect>,
    pub asset_paths: HashMap<i64, PathBuf>,
    /// Active drag-and-drop state for reordering blocks or photos.
    pub drag: Option<StoriesDragState>,
}

impl StoriesCanvasState {
    pub fn hit_index(&self, pt: Point) -> Option<&StoriesIndexHit> {
        self.index_hits
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pt))
            .map(|(_, hit)| hit)
    }

    pub fn hit_studio(&self, pt: Point) -> Option<&StudioBlockHit> {
        self.studio_hits
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pt))
            .map(|(_, hit)| hit)
    }

    /// Computes `(insertion_index, indicator_y)` for dragging a block to `y`.
    pub fn compute_block_drop_target(&self, y: f64) -> Option<(usize, f64)> {
        if self.block_rects.is_empty() {
            return None;
        }
        for b in &self.block_rects {
            let mid = b.rect.origin.y + b.rect.size.height * 0.5;
            if y < mid {
                return Some((b.index, b.rect.origin.y - BLOCK_GAP * 0.5));
            }
        }
        let last = self.block_rects.last()?;
        Some((
            last.index + 1,
            last.rect.origin.y + last.rect.size.height + BLOCK_GAP * 0.5,
        ))
    }

    /// Computes `(target_block_id, target_item_index, vertical_indicator_rect)`
    /// for dragging a photo to `pt`. Supports both direct photo-tile hits and
    /// trailing whitespace inside any `PhotoGroup` card.
    pub fn compute_photo_drop_target(&self, pt: Point) -> Option<(String, usize, Rect)> {
        for (rect, hit) in self.studio_hits.iter().rev() {
            if let StudioBlockHit::PhotoTile {
                block_id,
                item_index,
            } = hit
                && rect.contains(pt)
            {
                let after = pt.x >= rect.origin.x + rect.size.width * 0.5;
                let bar_x = if after {
                    rect.origin.x + rect.size.width + 1.0
                } else {
                    rect.origin.x - 4.0
                };
                let bar = Rect::new(
                    Point::new(bar_x, rect.origin.y),
                    Size::new(3.0, rect.size.height),
                );
                let target_idx = if after { item_index + 1 } else { *item_index };
                return Some((block_id.clone(), target_idx, bar));
            }
        }
        // Fallback: pointer is over trailing whitespace of a non-empty PhotoGroup
        // (including the dragged photo's own group → drop at end of group).
        if let Some(group) = self
            .block_rects
            .iter()
            .find(|b| b.is_photo_group && b.item_count > 0 && b.rect.contains(pt))
            && let Some((last_rect, _)) = self.studio_hits.iter().rev().find(|(_, hit)| {
                matches!(
                    hit,
                    StudioBlockHit::PhotoTile { block_id, .. } if block_id == &group.block_id
                )
            })
        {
            let bar = Rect::new(
                Point::new(
                    last_rect.origin.x + last_rect.size.width + 1.0,
                    last_rect.origin.y,
                ),
                Size::new(3.0, last_rect.size.height),
            );
            return Some((group.block_id.clone(), group.item_count, bar));
        }
        None
    }

    /// Returns the painted `PhotoGroup` block rect containing `pt`, if any.
    pub fn hit_photo_group_rect(&self, pt: Point) -> Option<&PaintedBlockRect> {
        self.block_rects
            .iter()
            .find(|b| b.is_photo_group && b.rect.contains(pt))
    }
}

/// Validates a localhost preview URL (`http://127.0.0.1:<port>/<safe-path>`)
/// with strict character filtering so shell metacharacters or userinfo tricks
/// (`http://127.0.0.1:@evil.com`) are always rejected.
fn validate_localhost_preview_url(url: &str) -> Result<()> {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        bail!("refusing to open non-localhost preview URL");
    };
    let Some((port_str, path)) = rest.split_once('/') else {
        bail!("preview URL is missing a path");
    };
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid localhost preview port");
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid localhost preview port"))?;
    if port == 0 {
        bail!("invalid localhost preview port 0");
    }
    if path.is_empty()
        || path.contains("..")
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'))
    {
        bail!("preview URL contains disallowed characters");
    }
    Ok(())
}

/// Opens a validated localhost preview URL in the user's system browser.
pub fn open_localhost_url_in_browser(url: &str) -> Result<()> {
    validate_localhost_preview_url(url)?;
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        // Avoid `cmd /C start` shell interpretation; invoke URL handler directly.
        let mut c = Command::new("rundll32.exe");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Paints the Stories Index card grid on `workspace_canvas`.
/// Returns `(device_lost, visible_cover_paths)`.
#[allow(clippy::too_many_arguments)]
pub fn paint_stories_index(
    ctx: &mut DrawingContext<'_>,
    size: Size,
    index: &StoriesIndexState,
    canvas_state: &mut StoriesCanvasState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
    thumb_variant: RenderVariant,
    resolve_thumb: impl Fn(&std::path::Path) -> (PathBuf, RenderIdentity),
) -> Result<(bool, Vec<PathBuf>)> {
    let mut device_lost = false;
    let mut visible_covers = Vec::new();
    let mut seen_covers = HashSet::new();
    canvas_state.index_hits.clear();
    canvas_state.studio_hits.clear();
    canvas_state.block_rects.clear();

    ctx.clear(palette.photo_canvas_bg())?;
    let stories: Vec<&StorySummary> = index.filtered_summaries();
    let text_color = ui::rgb(ui::TEXT_EMPHASIS);
    let muted_color = ui::rgb(ui::TEXT_DIM);
    let badge_font = ui::canvas_font(10.5, FontWeight::Bold);

    let has_banner = index
        .status_banner
        .as_deref()
        .is_some_and(|b| !b.is_empty());
    let top_offset = if has_banner { 36.0 } else { 0.0 };

    if stories.is_empty() {
        canvas_state.scroll_y = 0.0;
        if let Some(banner) = index.status_banner.as_deref()
            && !banner.is_empty()
        {
            let banner_rect = Rect::new(
                Point::new(PAD, PAD * 0.5),
                Size::new((size.width - PAD * 2.0).max(160.0), 28.0),
            );
            ctx.fill_rect(SolidColorBrush::new(palette.tile_surface()), banner_rect)?;
            ctx.draw_rect(
                BrushPen::new(SolidColorBrush::new(palette.accent()), 1.0),
                banner_rect,
            )?;
            let _ = draw_truncated_text(
                ctx,
                text_color,
                ui::canvas_font(12.0, FontWeight::Normal),
                Point::new(PAD + 10.0, PAD * 0.5 + 6.0),
                (banner_rect.size.width - 20.0).max(40.0),
                banner,
            );
        }
        let msg = if index.summaries.is_empty() {
            "No stories yet — create your first photo blog story"
        } else {
            "No stories match the current filter"
        };
        let font = ui::canvas_font(14.5, FontWeight::Normal);
        let _ = draw_truncated_text(
            ctx,
            text_color,
            font,
            Point::new(PAD, PAD + top_offset + 24.0),
            (size.width - PAD * 2.0).max(120.0),
            msg,
        );
        let cta_rect = Rect::new(
            Point::new(PAD, PAD + top_offset + 56.0),
            Size::new(152.0, 32.0),
        );
        let _ = draw_badge(
            ctx,
            cta_rect,
            palette.accent(),
            palette.accent(),
            ui::rgb(0xffffff),
            ui::canvas_font(13.0, FontWeight::Bold),
            "+ New Story",
        );
        canvas_state
            .index_hits
            .push((cta_rect, StoriesIndexHit::NewStoryCta));
        canvas_state.total_height = size.height;
        return Ok((false, visible_covers));
    }

    let usable_w = (size.width - PAD * 2.0).max(CARD_W);
    let cols = ((usable_w + CARD_GAP) / (CARD_W + CARD_GAP))
        .floor()
        .max(1.0) as usize;
    let card_w = (usable_w - CARD_GAP * (cols.saturating_sub(1) as f64)) / (cols as f64);

    let title_font = ui::canvas_font(14.0, FontWeight::Bold);
    let sub_font = ui::canvas_font(11.5, FontWeight::Normal);

    let rows_total = stories.len().div_ceil(cols);
    canvas_state.total_height = PAD * 2.0
        + top_offset
        + rows_total as f64 * CARD_H
        + rows_total.saturating_sub(1) as f64 * CARD_GAP;
    let max_scroll = (canvas_state.total_height - size.height).max(0.0);
    canvas_state.scroll_y = canvas_state.scroll_y.clamp(0.0, max_scroll);

    if let Some(banner) = index.status_banner.as_deref()
        && !banner.is_empty()
    {
        let by = PAD * 0.5 - canvas_state.scroll_y;
        if by + 28.0 >= 0.0 {
            let banner_rect = Rect::new(
                Point::new(PAD, by),
                Size::new((size.width - PAD * 2.0).max(160.0), 28.0),
            );
            ctx.fill_rect(SolidColorBrush::new(palette.tile_surface()), banner_rect)?;
            ctx.draw_rect(
                BrushPen::new(SolidColorBrush::new(palette.accent()), 1.0),
                banner_rect,
            )?;
            let _ = draw_truncated_text(
                ctx,
                text_color,
                ui::canvas_font(12.0, FontWeight::Normal),
                Point::new(PAD + 10.0, by + 6.0),
                (banner_rect.size.width - 20.0).max(40.0),
                banner,
            );
        }
    }

    for (i, story) in stories.iter().enumerate() {
        let col = i % cols;
        let row = i / cols;
        let x = PAD + col as f64 * (card_w + CARD_GAP);
        let y = PAD + top_offset + row as f64 * (CARD_H + CARD_GAP) - canvas_state.scroll_y;
        if y + CARD_H < 0.0 || y > size.height {
            continue;
        }
        let rect = Rect::new(Point::new(x, y), Size::new(card_w, CARD_H));
        let selected = index.selected_story_id == Some(story.id);
        let border_color = if selected {
            palette.accent()
        } else {
            palette.tile_border()
        };
        ctx.fill_rect(SolidColorBrush::new(palette.tile_surface()), rect)?;

        // Cover thumbnail area (top 128px).
        let img_rect = Rect::new(Point::new(x + 1.0, y + 1.0), Size::new(card_w - 2.0, 128.0));
        ctx.fill_rect(SolidColorBrush::new(ui::rgb(0x0d1015)), img_rect)?;
        if let Some(cover_id) = story.cover_asset_id {
            if let Some(path) = canvas_state.asset_paths.get(&cover_id) {
                if seen_covers.insert(path.clone()) {
                    visible_covers.push(path.clone());
                }
                let (display_path, identity) = resolve_thumb(path);
                match thumbnails.state_for_variant(&display_path, identity, thumb_variant) {
                    PreviewState::Loaded(preview) => {
                        match image_cache.get_or_upload(ctx, &preview.image) {
                            Ok(img) => {
                                let (iw, ih) = preview.metadata.output_dimensions;
                                let fit = fitted_rect(img_rect, iw, ih);
                                if let Err(err) = ctx.draw_image(img, fit, None)
                                    && err.is_device_lost()
                                {
                                    device_lost = true;
                                }
                            }
                            Err(err) if err.is_device_lost() => device_lost = true,
                            Err(_) => {}
                        }
                    }
                    PreviewState::Error(_) => {
                        let _ = draw_truncated_text(
                            ctx,
                            ui::rgb(0xf87171),
                            badge_font.clone(),
                            Point::new(img_rect.origin.x + 10.0, img_rect.origin.y + 54.0),
                            img_rect.size.width - 20.0,
                            "Cover unavailable",
                        );
                    }
                    _ => {}
                }
            } else {
                let _ = draw_truncated_text(
                    ctx,
                    ui::rgb(0xf87171),
                    badge_font.clone(),
                    Point::new(img_rect.origin.x + 10.0, img_rect.origin.y + 54.0),
                    img_rect.size.width - 20.0,
                    "Cover missing",
                );
            }
        }

        // Theme & status badges top corners.
        let theme_label = story
            .theme
            .unwrap_or(index.site_config.default_theme)
            .label();
        let status_label = match story.status {
            StoryStatus::Draft => "Draft",
            StoryStatus::Published => "Published",
        };
        let badge_bg = if story.status == StoryStatus::Published {
            ui::rgb(ui::SUCCESS)
        } else {
            ui::rgb(0x374151)
        };
        let _ = draw_badge(
            ctx,
            Rect::new(Point::new(x + 10.0, y + 10.0), Size::new(66.0, 20.0)),
            badge_bg,
            badge_bg,
            ui::rgb(0xffffff),
            badge_font.clone(),
            status_label,
        );
        let _ = draw_badge(
            ctx,
            Rect::new(
                Point::new(x + card_w - 62.0, y + 10.0),
                Size::new(52.0, 20.0),
            ),
            ui::rgb(0x111318),
            palette.tile_border(),
            ui::rgb(0xd8dee9),
            badge_font.clone(),
            theme_label,
        );

        let _ = draw_truncated_text(
            ctx,
            text_color,
            title_font.clone(),
            Point::new(x + 10.0, y + 138.0),
            card_w - 20.0,
            &story.title,
        );
        let meta_line = format!(
            "{} · {} photos{}",
            story.published_at.as_deref().unwrap_or(&story.slug),
            story.photo_count,
            if story.subtitle.is_empty() {
                String::new()
            } else {
                format!(" · {}", story.subtitle)
            }
        );
        let _ = draw_truncated_text(
            ctx,
            muted_color,
            sub_font.clone(),
            Point::new(x + 10.0, y + 164.0),
            card_w - 20.0,
            &meta_line,
        );

        ctx.draw_rect(
            BrushPen::new(
                SolidColorBrush::new(border_color),
                if selected { 2.0 } else { 1.0 },
            ),
            rect,
        )?;
        canvas_state
            .index_hits
            .push((rect, StoriesIndexHit::StoryCard(story.id)));
    }

    Ok((device_lost, visible_covers))
}

/// Paints the Story Studio structured block list & visual `PhotoGroup` strips
/// on `workspace_canvas`. Returns `(device_lost, visible_thumbnail_paths)`.
#[allow(clippy::too_many_arguments)]
pub fn paint_story_editor_canvas(
    ctx: &mut DrawingContext<'_>,
    size: Size,
    studio: &StoryStudioState,
    status_banner: Option<&str>,
    canvas_state: &mut StoriesCanvasState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
    thumb_variant: RenderVariant,
    resolve_thumb: impl Fn(&std::path::Path) -> (PathBuf, RenderIdentity),
) -> Result<(bool, Vec<PathBuf>)> {
    let mut device_lost = false;
    let mut visible_paths = Vec::new();
    let mut seen_paths = HashSet::new();
    canvas_state.index_hits.clear();
    canvas_state.studio_hits.clear();
    canvas_state.block_rects.clear();

    ctx.clear(palette.photo_canvas_bg())?;
    let card_w = (size.width - BLOCK_PAD * 2.0).max(200.0);

    let text_color = ui::rgb(ui::TEXT_EMPHASIS);
    let muted_color = ui::rgb(ui::TEXT_DIM);
    let title_font = ui::canvas_font(13.0, FontWeight::Bold);
    let body_font = ui::canvas_font(12.0, FontWeight::Normal);
    let small_font = ui::canvas_font(10.5, FontWeight::Bold);

    let banner_h = if status_banner.is_some_and(|b| !b.is_empty()) {
        34.0
    } else {
        0.0
    };
    let cover_h = 74.0;
    let blocks_total_h: f64 = if studio.story.blocks.is_empty() {
        60.0
    } else {
        studio
            .story
            .blocks
            .iter()
            .map(|b| measure_block_height(b, card_w) + BLOCK_GAP)
            .sum()
    };
    let pre_total_h =
        (BLOCK_PAD + banner_h + cover_h + BLOCK_GAP + blocks_total_h + BLOCK_PAD).max(size.height);
    let max_scroll = (pre_total_h - size.height).max(0.0);
    canvas_state.scroll_y = canvas_state.scroll_y.clamp(0.0, max_scroll);
    canvas_state.total_height = pre_total_h;

    let mut y_cursor = BLOCK_PAD - canvas_state.scroll_y;
    if let Some(banner) = status_banner
        && !banner.is_empty()
    {
        let brect = Rect::new(Point::new(BLOCK_PAD, y_cursor), Size::new(card_w, 26.0));
        ctx.fill_rect(SolidColorBrush::new(palette.tile_surface()), brect)?;
        ctx.draw_rect(
            BrushPen::new(SolidColorBrush::new(palette.accent()), 1.0),
            brect,
        )?;
        let _ = draw_truncated_text(
            ctx,
            text_color,
            body_font.clone(),
            Point::new(BLOCK_PAD + 10.0, y_cursor + 5.0),
            (card_w - 20.0).max(40.0),
            banner,
        );
        y_cursor += banner_h;
    }

    // ─── Cover Summary Card ──────────────────────────────────────────────────
    if y_cursor + cover_h >= 0.0 && y_cursor <= size.height {
        let rect = Rect::new(Point::new(BLOCK_PAD, y_cursor), Size::new(card_w, cover_h));
        ctx.fill_rect(SolidColorBrush::new(palette.tile_surface()), rect)?;
        ctx.draw_rect(
            BrushPen::new(SolidColorBrush::new(palette.tile_border()), 1.0),
            rect,
        )?;

        let thumb_rect = Rect::new(
            Point::new(BLOCK_PAD + 10.0, y_cursor + 10.0),
            Size::new(84.0, 54.0),
        );
        ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::CANVAS_DEEP)), thumb_rect)?;
        if let Some(cover_id) = studio.story.cover_asset_id {
            if let Some(path) = canvas_state.asset_paths.get(&cover_id) {
                if seen_paths.insert(path.clone()) {
                    visible_paths.push(path.clone());
                }
                let (display_path, identity) = resolve_thumb(path);
                if let PreviewState::Loaded(preview) =
                    thumbnails.state_for_variant(&display_path, identity, thumb_variant)
                {
                    match image_cache.get_or_upload(ctx, &preview.image) {
                        Ok(img) => {
                            let (iw, ih) = preview.metadata.output_dimensions;
                            let fit = fitted_rect(thumb_rect, iw, ih);
                            if let Err(err) = ctx.draw_image(img, fit, None)
                                && err.is_device_lost()
                            {
                                device_lost = true;
                            }
                        }
                        Err(err) if err.is_device_lost() => device_lost = true,
                        Err(_) => {}
                    }
                }
            } else {
                let _ = draw_truncated_text(
                    ctx,
                    ui::rgb(0xf87171),
                    small_font.clone(),
                    Point::new(thumb_rect.origin.x + 6.0, thumb_rect.origin.y + 18.0),
                    thumb_rect.size.width - 12.0,
                    "Missing",
                );
            }
        }
        let theme_name = studio
            .story
            .theme
            .map(StoryTheme::label)
            .unwrap_or("Site default");
        let _ = draw_truncated_text(
            ctx,
            text_color,
            title_font.clone(),
            Point::new(BLOCK_PAD + 106.0, y_cursor + 14.0),
            (card_w - 120.0).max(40.0),
            &format!("COVER · {}", studio.story.title),
        );
        let _ = draw_truncated_text(
            ctx,
            muted_color,
            body_font.clone(),
            Point::new(BLOCK_PAD + 106.0, y_cursor + 38.0),
            (card_w - 120.0).max(40.0),
            &format!(
                "/{}/ · {} · {} · {} photos{}",
                studio.story.slug,
                studio.story.status.label(),
                theme_name,
                studio.story.photo_count(),
                if studio.dirty { " · Unsaved" } else { "" }
            ),
        );
    }
    y_cursor += cover_h + BLOCK_GAP;

    if studio.story.blocks.is_empty() {
        let _ = draw_truncated_text(
            ctx,
            muted_color,
            body_font.clone(),
            Point::new(BLOCK_PAD + 4.0, y_cursor + 12.0),
            card_w,
            "Story has no blocks yet — use + H2, + Text, + Photos, + Map, or + Video above.",
        );
        canvas_state.total_height = y_cursor + canvas_state.scroll_y + 60.0;
        return Ok((device_lost, visible_paths));
    }

    // ─── Story Blocks ────────────────────────────────────────────────────────
    let active_drag = canvas_state.drag.as_ref().filter(|d| d.active).cloned();
    for (block_idx, block) in studio.story.blocks.iter().enumerate() {
        let selected = studio.selected_block_id.as_deref() == Some(block.id());
        let is_dragged_block = matches!(
            &active_drag,
            Some(StoriesDragState {
                kind: StoriesDragKind::Block { block_id },
                ..
            }) if block_id == block.id()
        );
        let block_h = measure_block_height(block, card_w);

        if y_cursor + block_h >= 0.0 && y_cursor <= size.height {
            let rect = Rect::new(Point::new(BLOCK_PAD, y_cursor), Size::new(card_w, block_h));
            let bg = if is_dragged_block {
                ui::rgb(0x252f42)
            } else if selected {
                ui::rgb(0x1d2430)
            } else {
                ui::rgb(0x161a21)
            };
            let border = if selected || is_dragged_block {
                palette.accent()
            } else {
                palette.tile_border()
            };
            ctx.fill_rect(SolidColorBrush::new(bg), rect)?;
            ctx.draw_rect(
                BrushPen::new(
                    SolidColorBrush::new(border),
                    if selected || is_dragged_block {
                        2.0
                    } else {
                        1.0
                    },
                ),
                rect,
            )?;
            // Subtle drag grip indicator on right edge of block header.
            let _ = draw_truncated_text(
                ctx,
                muted_color,
                small_font.clone(),
                Point::new(BLOCK_PAD + card_w - 22.0, y_cursor + 12.0),
                18.0,
                "⋮⋮",
            );
            let (is_photo_group, item_count) = match block {
                StoryBlock::PhotoGroup { items, .. } => (true, items.len()),
                _ => (false, 0),
            };
            canvas_state.block_rects.push(PaintedBlockRect {
                index: block_idx,
                block_id: block.id().to_owned(),
                rect,
                is_photo_group,
                item_count,
            });
            canvas_state
                .studio_hits
                .push((rect, StudioBlockHit::Block(block.id().to_owned())));

            match block {
                StoryBlock::Heading { text, .. } => {
                    let _ = draw_badge(
                        ctx,
                        Rect::new(
                            Point::new(BLOCK_PAD + 10.0, y_cursor + 12.0),
                            Size::new(34.0, 20.0),
                        ),
                        ui::rgb(0x2e3b52),
                        ui::rgb(0x2e3b52),
                        ui::rgb(0xdbeafe),
                        small_font.clone(),
                        "H2",
                    );
                    let display = if text.trim().is_empty() {
                        "(Empty heading)"
                    } else {
                        text.as_str()
                    };
                    let _ = draw_truncated_text(
                        ctx,
                        text_color,
                        title_font.clone(),
                        Point::new(BLOCK_PAD + 52.0, y_cursor + 14.0),
                        (card_w - 78.0).max(40.0),
                        display,
                    );
                }
                StoryBlock::Text { markdown, .. } => {
                    let _ = draw_badge(
                        ctx,
                        Rect::new(
                            Point::new(BLOCK_PAD + 10.0, y_cursor + 12.0),
                            Size::new(46.0, 20.0),
                        ),
                        ui::rgb(0x2a313c),
                        ui::rgb(0x2a313c),
                        ui::rgb(0xd1d5db),
                        small_font.clone(),
                        "TEXT",
                    );
                    let snippet = markdown
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("(Empty text — edit in box below)");
                    let _ = draw_truncated_text(
                        ctx,
                        text_color,
                        body_font.clone(),
                        Point::new(BLOCK_PAD + 64.0, y_cursor + 14.0),
                        (card_w - 90.0).max(40.0),
                        snippet,
                    );
                }
                StoryBlock::PhotoGroup { id, layout, items } => {
                    let _ = draw_badge(
                        ctx,
                        Rect::new(
                            Point::new(BLOCK_PAD + 10.0, y_cursor + 10.0),
                            Size::new(62.0, 20.0),
                        ),
                        ui::rgb(0x284b63),
                        ui::rgb(0x284b63),
                        ui::rgb(0xe0f2fe),
                        small_font.clone(),
                        "PHOTOS",
                    );
                    let _ = draw_truncated_text(
                        ctx,
                        muted_color,
                        body_font.clone(),
                        Point::new(BLOCK_PAD + 80.0, y_cursor + 12.0),
                        (card_w - 106.0).max(40.0),
                        &format!("{} · {} photos", layout.label(), items.len()),
                    );

                    if items.is_empty() {
                        let _ = draw_truncated_text(
                            ctx,
                            muted_color,
                            body_font.clone(),
                            Point::new(BLOCK_PAD + 12.0, y_cursor + 42.0),
                            (card_w - 24.0).max(40.0),
                            "Empty group — add photos from Library or Picker",
                        );
                    } else {
                        let strip_w = (card_w - 20.0).max(STRIP_THUMB_SIZE);
                        let per_row = ((strip_w + STRIP_THUMB_GAP)
                            / (STRIP_THUMB_SIZE + STRIP_THUMB_GAP))
                            .floor()
                            .max(1.0) as usize;
                        for (idx, item) in items.iter().enumerate() {
                            let col = idx % per_row;
                            let row = idx / per_row;
                            let tx = BLOCK_PAD
                                + 10.0
                                + col as f64 * (STRIP_THUMB_SIZE + STRIP_THUMB_GAP);
                            let ty =
                                y_cursor + 38.0 + row as f64 * (STRIP_THUMB_SIZE + STRIP_THUMB_GAP);
                            if ty + STRIP_THUMB_SIZE < 0.0 || ty > size.height {
                                continue;
                            }
                            let trect = Rect::new(
                                Point::new(tx, ty),
                                Size::new(STRIP_THUMB_SIZE, STRIP_THUMB_SIZE),
                            );
                            ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::CANVAS_DEEP)), trect)?;

                            if let StoryMediaRef::LibraryAsset { asset_id } = item.media {
                                if let Some(path) = canvas_state.asset_paths.get(&asset_id) {
                                    if seen_paths.insert(path.clone()) {
                                        visible_paths.push(path.clone());
                                    }
                                    let (display_path, identity) = resolve_thumb(path);
                                    match thumbnails.state_for_variant(
                                        &display_path,
                                        identity,
                                        thumb_variant,
                                    ) {
                                        PreviewState::Loaded(preview) => {
                                            match image_cache.get_or_upload(ctx, &preview.image) {
                                                Ok(img) => {
                                                    let (iw, ih) =
                                                        preview.metadata.output_dimensions;
                                                    let fit = fitted_rect(trect, iw, ih);
                                                    if let Err(err) = ctx.draw_image(img, fit, None)
                                                        && err.is_device_lost()
                                                    {
                                                        device_lost = true;
                                                    }
                                                }
                                                Err(err) if err.is_device_lost() => {
                                                    device_lost = true;
                                                }
                                                Err(_) => {}
                                            }
                                        }
                                        PreviewState::Error(_) => {
                                            let _ = draw_truncated_text(
                                                ctx,
                                                ui::rgb(0xf87171),
                                                small_font.clone(),
                                                Point::new(tx + 6.0, ty + 32.0),
                                                STRIP_THUMB_SIZE - 12.0,
                                                "Error",
                                            );
                                        }
                                        _ => {}
                                    }
                                } else {
                                    let _ = draw_truncated_text(
                                        ctx,
                                        ui::rgb(0xf87171),
                                        small_font.clone(),
                                        Point::new(tx + 6.0, ty + 32.0),
                                        STRIP_THUMB_SIZE - 12.0,
                                        "Missing",
                                    );
                                }
                            }

                            let photo_selected =
                                selected && studio.selected_photo_index == Some(idx);
                            if photo_selected || item.full_row {
                                let pen_color = if photo_selected {
                                    palette.accent()
                                } else {
                                    ui::rgb(0xd97706)
                                };
                                ctx.draw_rect(
                                    BrushPen::new(SolidColorBrush::new(pen_color), 2.0),
                                    trect,
                                )?;
                            }

                            canvas_state.studio_hits.push((
                                trect,
                                StudioBlockHit::PhotoTile {
                                    block_id: id.clone(),
                                    item_index: idx,
                                },
                            ));

                            let fr_rect = Rect::new(
                                Point::new(tx + 3.0, ty + STRIP_THUMB_SIZE - 20.0),
                                Size::new(38.0, 17.0),
                            );
                            let fr_bg = if item.full_row {
                                ui::rgb(0xd97706)
                            } else {
                                ui::rgb(0x1f2937)
                            };
                            let _ = draw_badge(
                                ctx,
                                fr_rect,
                                fr_bg,
                                fr_bg,
                                ui::rgb(0xffffff),
                                small_font.clone(),
                                if item.full_row { "FULL" } else { "row" },
                            );
                            canvas_state.studio_hits.push((
                                fr_rect,
                                StudioBlockHit::PhotoFullRowBadge {
                                    block_id: id.clone(),
                                    item_index: idx,
                                },
                            ));

                            let rm_rect = Rect::new(
                                Point::new(tx + STRIP_THUMB_SIZE - 18.0, ty + 2.0),
                                Size::new(16.0, 16.0),
                            );
                            let _ = draw_badge(
                                ctx,
                                rm_rect,
                                ui::rgb(0x7f1d1d),
                                ui::rgb(0x7f1d1d),
                                ui::rgb(0xffffff),
                                small_font.clone(),
                                "×",
                            );
                            canvas_state.studio_hits.push((
                                rm_rect,
                                StudioBlockHit::PhotoRemoveBadge {
                                    block_id: id.clone(),
                                    item_index: idx,
                                },
                            ));
                        }
                    }
                }
                StoryBlock::Map {
                    mode, cached_route, ..
                } => {
                    let _ = draw_badge(
                        ctx,
                        Rect::new(
                            Point::new(BLOCK_PAD + 10.0, y_cursor + 12.0),
                            Size::new(40.0, 20.0),
                        ),
                        ui::rgb(0x1e4620),
                        ui::rgb(0x1e4620),
                        ui::rgb(0xdcfce7),
                        small_font.clone(),
                        "MAP",
                    );
                    let desc = match mode {
                        MapMode::RoadRoute { stops, profile } => {
                            let names: Vec<&str> = stops
                                .iter()
                                .map(|s| s.label.trim())
                                .filter(|s| !s.is_empty())
                                .collect();
                            let route_str = if names.is_empty() {
                                "(Enter destinations below, one per line)".to_owned()
                            } else {
                                names.join(" → ")
                            };
                            if let Some(cr) = cached_route {
                                format!(
                                    "{} · {:.0} km ({})",
                                    route_str,
                                    cr.distance_meters / 1000.0,
                                    profile.label()
                                )
                            } else {
                                format!("{route_str} ({} · not computed)", profile.label())
                            }
                        }
                        MapMode::AreaPins { pins, .. } => {
                            format!("Area map · {} pins", pins.len())
                        }
                        MapMode::GpxTrack {
                            relative_path,
                            label,
                        } => {
                            let name = label.as_deref().unwrap_or(relative_path.as_str());
                            if let Some(cr) = cached_route {
                                format!("GPX · {} · {:.1} km", name, cr.distance_meters / 1000.0)
                            } else {
                                format!("GPX · {name}")
                            }
                        }
                    };
                    let _ = draw_truncated_text(
                        ctx,
                        text_color,
                        body_font.clone(),
                        Point::new(BLOCK_PAD + 58.0, y_cursor + 14.0),
                        (card_w - 84.0).max(40.0),
                        &desc,
                    );
                }
                StoryBlock::Video {
                    source, caption, ..
                } => {
                    let _ = draw_badge(
                        ctx,
                        Rect::new(
                            Point::new(BLOCK_PAD + 10.0, y_cursor + 12.0),
                            Size::new(54.0, 20.0),
                        ),
                        ui::rgb(0x581c87),
                        ui::rgb(0x581c87),
                        ui::rgb(0xf3e8ff),
                        small_font.clone(),
                        "VIDEO",
                    );
                    let desc = match source {
                        VideoSource::Local { media, .. } => match media {
                            StoryMediaRef::StoryFile { relative_path } => {
                                format!("Local video: {relative_path}")
                            }
                            StoryMediaRef::LibraryAsset { asset_id } => {
                                format!("Library video #{asset_id}")
                            }
                        },
                        VideoSource::External { url, .. } => {
                            if url.trim().is_empty() {
                                "Embed: (paste YouTube or Vimeo URL below)".to_owned()
                            } else {
                                format!("Embed: {url}")
                            }
                        }
                    };
                    let full_desc = match caption {
                        Some(cap) if !cap.trim().is_empty() => format!("{desc} · {cap}"),
                        _ => desc,
                    };
                    let _ = draw_truncated_text(
                        ctx,
                        text_color,
                        body_font.clone(),
                        Point::new(BLOCK_PAD + 72.0, y_cursor + 14.0),
                        (card_w - 98.0).max(40.0),
                        &full_desc,
                    );
                }
            }
        }

        y_cursor += block_h + BLOCK_GAP;
    }

    // ─── Active Drag-and-Drop Visual Insertion Indicator ─────────────────────
    if let Some(drag) = &active_drag {
        match &drag.kind {
            StoriesDragKind::Block { .. } => {
                if let Some((_, line_y)) =
                    canvas_state.compute_block_drop_target(drag.current_pos.y)
                {
                    let max_y = (size.height - 4.0).max(2.0);
                    let line_rect = Rect::new(
                        Point::new(BLOCK_PAD, (line_y - 1.5).clamp(2.0, max_y)),
                        Size::new(card_w, 3.0),
                    );
                    ctx.fill_rect(SolidColorBrush::new(palette.accent()), line_rect)?;
                }
            }
            StoriesDragKind::Photo { block_id, .. } => {
                if let Some((_, _, bar)) = canvas_state.compute_photo_drop_target(drag.current_pos)
                {
                    ctx.fill_rect(SolidColorBrush::new(palette.accent()), bar)?;
                } else if let Some(target_group) =
                    canvas_state.hit_photo_group_rect(drag.current_pos)
                    && target_group.block_id != *block_id
                {
                    ctx.draw_rect(
                        BrushPen::new(SolidColorBrush::new(palette.accent()), 2.5),
                        target_group.rect,
                    )?;
                }
            }
        }
    }

    canvas_state.total_height = (y_cursor + canvas_state.scroll_y + BLOCK_PAD).max(size.height);
    let max_scroll = (canvas_state.total_height - size.height).max(0.0);
    canvas_state.scroll_y = canvas_state.scroll_y.clamp(0.0, max_scroll);
    Ok((device_lost, visible_paths))
}

fn measure_block_height(block: &StoryBlock, card_w: f64) -> f64 {
    match block {
        StoryBlock::Heading { .. }
        | StoryBlock::Text { .. }
        | StoryBlock::Map { .. }
        | StoryBlock::Video { .. } => 48.0,
        StoryBlock::PhotoGroup { items, .. } => {
            if items.is_empty() {
                72.0
            } else {
                let strip_w = (card_w - 20.0).max(STRIP_THUMB_SIZE);
                let per_row = ((strip_w + STRIP_THUMB_GAP) / (STRIP_THUMB_SIZE + STRIP_THUMB_GAP))
                    .floor()
                    .max(1.0) as usize;
                let rows = items.len().div_ceil(per_row);
                38.0 + rows as f64 * (STRIP_THUMB_SIZE + STRIP_THUMB_GAP) + 8.0
            }
        }
    }
}

/// Preferred size of the anchored visual `PhotoGroupLayout` selector popover.
pub const STORY_LAYOUT_POPOVER_SIZE: Size = Size::new(436.0, 248.0);

/// Interactive hover, live-preview, and hit-target state for the visual
/// `PhotoGroupLayout` selector popover.
#[derive(Clone, Debug, Default)]
pub struct StoryLayoutPopoverState {
    /// Block ID whose layout the popover was opened for.
    pub target_block_id: Option<String>,
    /// Layout card currently under the cursor, if any.
    pub hovered_layout: Option<PhotoGroupLayout>,
    /// Temporary layout currently pushed to the live WebView preview (when
    /// hovering a card different from the committed layout).
    pub previewed_layout: Option<PhotoGroupLayout>,
    /// Painted card rectangles rebuilt on every paint for exact hit-testing.
    pub hits: Vec<(Rect, PhotoGroupLayout)>,
}

impl StoryLayoutPopoverState {
    pub fn hit(&self, pt: Point) -> Option<PhotoGroupLayout> {
        self.hits
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pt))
            .map(|(_, layout)| *layout)
    }
}

/// Paints the anchored visual `PhotoGroupLayout` picker canvas with miniature
/// page-wireframe cards for all 5 layouts (`Justified`, `Full Bleed`,
/// `Inset Center`, `Inset Left`, `Inset Right`) and a dynamic hint footer.
pub fn paint_story_layout_popover(
    ctx: &mut DrawingContext<'_>,
    size: Size,
    current_layout: PhotoGroupLayout,
    state: &mut StoryLayoutPopoverState,
    palette: ThemePalette,
) -> Result<()> {
    state.hits.clear();

    let bg = palette.system.window_background;
    let card_bg = palette.system.control_background;
    let page_bg = if palette.dark {
        ui::rgb(0x14171d)
    } else {
        ui::rgb(0xf4f5f7)
    };
    let guide_color = if palette.dark {
        ui::rgba(0xffffff24)
    } else {
        ui::rgba(0x0000001e)
    };
    let prose_color = if palette.dark {
        ui::rgba(0xffffff38)
    } else {
        ui::rgba(0x0000002c)
    };
    let photo_idle = if palette.dark {
        ui::rgb(0x5b6b82)
    } else {
        ui::rgb(0x7c8ca3)
    };
    let accent = palette.accent();
    let text_color = palette.system.text;
    let muted_color = palette.system.secondary_text;

    ctx.clear(bg)?;

    // Header row
    let header_font = ui::canvas_font(11.5, FontWeight::SemiBold);
    let hint_font = ui::canvas_font(10.5, FontWeight::Normal);
    let label_font = ui::canvas_font(11.0, FontWeight::Normal);
    let label_bold_font = ui::canvas_font(11.0, FontWeight::SemiBold);
    let badge_font = ui::canvas_font(9.5, FontWeight::Bold);

    let pad_x = 12.0;
    let header_y = 10.0;
    let _ = draw_truncated_text(
        ctx,
        text_color,
        header_font,
        Point::new(pad_x, header_y),
        220.0,
        "Photo Group Layout",
    );
    let _ = draw_truncated_text(
        ctx,
        muted_color,
        hint_font.clone(),
        Point::new(
            (size.width - pad_x - 108.0).max(pad_x + 150.0),
            header_y + 1.0,
        ),
        108.0,
        "Hover to preview",
    );

    // 3×2 grid of miniature layout wireframe cards
    let cols = 3usize;
    let gap = 10.0;
    let grid_top = 34.0;
    let card_w = ((size.width - pad_x * 2.0 - gap * (cols as f64 - 1.0)) / cols as f64).max(90.0);
    let card_h = 84.0;

    for (idx, &layout) in PhotoGroupLayout::ALL.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let x = pad_x + col as f64 * (card_w + gap);
        let y = grid_top + row as f64 * (card_h + gap);
        let card_rect = Rect::new(Point::new(x, y), Size::new(card_w, card_h));

        let is_active = layout == current_layout;
        let is_hovered = state.hovered_layout == Some(layout);

        ctx.fill_rect(SolidColorBrush::new(card_bg), card_rect)?;
        if is_active || is_hovered {
            ctx.fill_rect(SolidColorBrush::new(palette.selection_fill()), card_rect)?;
        }

        // Miniature page viewport inside the card
        let vp_rect = Rect::new(
            Point::new(x + 8.0, y + 8.0),
            Size::new((card_w - 16.0).max(40.0), 48.0),
        );
        ctx.fill_rect(SolidColorBrush::new(page_bg), vp_rect)?;

        // Subtle vertical column guides representing the 1054px grid column
        let gx = vp_rect.origin.x + 13.0;
        let gw = (vp_rect.size.width - 26.0).max(24.0);
        let gx_right = gx + gw;
        let guide_pen = BrushPen::new(SolidColorBrush::new(guide_color), 1.0);
        ctx.draw_line(
            &guide_pen,
            Point::new(gx, vp_rect.origin.y + 1.0),
            Point::new(gx, vp_rect.origin.y + vp_rect.size.height - 1.0),
        )?;
        ctx.draw_line(
            &guide_pen,
            Point::new(gx_right, vp_rect.origin.y + 1.0),
            Point::new(gx_right, vp_rect.origin.y + vp_rect.size.height - 1.0),
        )?;

        // Miniature centered prose lines above and below the photo group
        let prose_w = (gw * 0.64).round();
        let prose_x = vp_rect.origin.x + (vp_rect.size.width - prose_w) * 0.5;
        let prose_brush = SolidColorBrush::new(prose_color);
        ctx.fill_rect(
            &prose_brush,
            Rect::new(
                Point::new(prose_x, vp_rect.origin.y + 4.0),
                Size::new(prose_w, 3.0),
            ),
        )?;
        ctx.fill_rect(
            &prose_brush,
            Rect::new(
                Point::new(prose_x, vp_rect.origin.y + vp_rect.size.height - 7.0),
                Size::new(prose_w * 0.82, 3.0),
            ),
        )?;

        // Miniature photo block wireframe
        let photo_fill = if is_active || is_hovered {
            accent
        } else {
            photo_idle
        };
        let photo_brush = SolidColorBrush::new(photo_fill);
        let py = vp_rect.origin.y + 10.0;
        let ph = vp_rect.size.height - 20.0; // 28px tall
        let inset_w = (gw * 0.64).round();

        match layout {
            PhotoGroupLayout::Justified => {
                let g = 2.5;
                let row1_h = (ph - g) * 0.52;
                let row2_h = ph - g - row1_h;
                // Row 1: 2 asymmetric photos spanning full grid column
                let r1_w1 = ((gw - g) * 0.58).round();
                let r1_w2 = gw - g - r1_w1;
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(Point::new(gx, py), Size::new(r1_w1, row1_h)),
                )?;
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(Point::new(gx + r1_w1 + g, py), Size::new(r1_w2, row1_h)),
                )?;
                // Row 2: 3 photos spanning full grid column
                let r2_y = py + row1_h + g;
                let r2_w1 = ((gw - g * 2.0) * 0.30).round();
                let r2_w2 = ((gw - g * 2.0) * 0.40).round();
                let r2_w3 = gw - g * 2.0 - r2_w1 - r2_w2;
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(Point::new(gx, r2_y), Size::new(r2_w1, row2_h)),
                )?;
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(Point::new(gx + r2_w1 + g, r2_y), Size::new(r2_w2, row2_h)),
                )?;
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(
                        Point::new(gx + r2_w1 + r2_w2 + g * 2.0, r2_y),
                        Size::new(r2_w3, row2_h),
                    ),
                )?;
            }
            PhotoGroupLayout::FullBleed => {
                // Edge-to-edge across the entire miniature viewport
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(
                        Point::new(vp_rect.origin.x + 1.0, py),
                        Size::new(vp_rect.size.width - 2.0, ph),
                    ),
                )?;
            }
            PhotoGroupLayout::InsetCenter => {
                let ix = gx + (gw - inset_w) * 0.5;
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(Point::new(ix, py), Size::new(inset_w, ph)),
                )?;
            }
            PhotoGroupLayout::InsetLeft => {
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(Point::new(gx, py), Size::new(inset_w, ph)),
                )?;
            }
            PhotoGroupLayout::InsetRight => {
                let ix = gx + gw - inset_w;
                ctx.fill_rect(
                    &photo_brush,
                    Rect::new(Point::new(ix, py), Size::new(inset_w, ph)),
                )?;
            }
        }

        // Crisp viewport border
        ctx.draw_rect(
            BrushPen::new(SolidColorBrush::new(palette.system.border), 1.0),
            vp_rect,
        )?;

        // Card label & active check badge
        let label_y = y + 62.0;
        let label_w = if is_active {
            card_w - 34.0
        } else {
            card_w - 16.0
        };
        let _ = draw_truncated_text(
            ctx,
            if is_active || is_hovered {
                text_color
            } else {
                muted_color
            },
            if is_active || is_hovered {
                label_bold_font.clone()
            } else {
                label_font.clone()
            },
            Point::new(x + 8.0, label_y),
            label_w.max(40.0),
            layout.short_label(),
        );
        if is_active {
            let badge_rect = Rect::new(
                Point::new(x + card_w - 22.0, label_y - 1.0),
                Size::new(14.0, 14.0),
            );
            let _ = draw_badge(
                ctx,
                badge_rect,
                accent,
                accent,
                palette.system.selection_text,
                badge_font.clone(),
                "✓",
            );
        }

        // Card border
        let border_color = if is_active || is_hovered {
            accent
        } else {
            palette.system.border
        };
        let border_w = if is_active || is_hovered { 1.5 } else { 1.0 };
        ctx.draw_rect(
            BrushPen::new(SolidColorBrush::new(border_color), border_w),
            card_rect,
        )?;

        state.hits.push((card_rect, layout));
    }

    // Bottom hint strip
    let footer_y = (size.height - 26.0).max(grid_top + card_h * 2.0 + gap + 4.0);
    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
        Point::new(pad_x, footer_y),
        Point::new(size.width - pad_x, footer_y),
    )?;
    let hint_layout = state.hovered_layout.unwrap_or(current_layout);
    let _ = draw_truncated_text(
        ctx,
        muted_color,
        hint_font,
        Point::new(pad_x, footer_y + 6.0),
        (size.width - pad_x * 2.0).max(80.0),
        hint_layout.hint(),
    );

    Ok(())
}

/// A subfolder group inside the Story Picker canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoryPickerGroup {
    /// Platform-independent relative subfolder key (`""` for files directly in `active_dir`).
    pub key: String,
    /// Human-readable header label (e.g. `"2023-08-16"`, `"2023-08-17 / mobil"`).
    pub label: String,
    /// Visible candidate photos inside this subfolder, in capture order.
    pub paths: Vec<PathBuf>,
}

/// Hit-test target inside the Story Picker canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoryPickerHit {
    Photo(PathBuf),
    GroupHeader(String),
}

/// UI state for the Multi-Directory Story Picker Drawer (`splitter.first()`).
#[derive(Default)]
pub struct StoryPickerCanvasState {
    /// Absolute directory currently browsed in the picker.
    pub active_dir: Option<PathBuf>,
    /// All scanned candidate image paths in `active_dir` (unfiltered).
    pub dir_images: Vec<PathBuf>,
    /// Filtered candidate image paths currently displayed.
    pub visible_candidates: Vec<PathBuf>,
    /// Multi-selected photo paths ready for `+ Add` or `Set Cover`.
    pub selected_paths: HashSet<PathBuf>,
    /// Photo paths already placed inside the currently open story.
    pub used_paths: HashSet<PathBuf>,
    /// Relative subfolder keys currently collapsed by the user.
    pub collapsed_groups: HashSet<String>,
    pub scroll_y: f64,
    pub total_height: f64,
    pub hits: Vec<(Rect, StoryPickerHit)>,
    pub last_click: Option<(PathBuf, std::time::Instant)>,
}

impl StoryPickerCanvasState {
    pub fn hit(&self, pt: Point) -> Option<&StoryPickerHit> {
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| r.contains(pt))
            .map(|(_, h)| h)
    }

    /// Groups `visible_candidates` by their subfolder relative to `active_dir`,
    /// preserving first-seen chronological order across subfolders and capture order
    /// within each subfolder. Returns `(show_headers, groups)`.
    pub fn grouped_candidates(&self) -> (bool, Vec<StoryPickerGroup>) {
        let root_label = self
            .active_dir
            .as_ref()
            .and_then(|d| d.file_name())
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Folder")
            .to_owned();

        let mut groups: Vec<StoryPickerGroup> = Vec::new();
        let mut group_idx_by_key: HashMap<String, usize> = HashMap::new();

        for path in &self.visible_candidates {
            let (key, label) = self.subfolder_key_and_label(path, &root_label);
            if let Some(&idx) = group_idx_by_key.get(&key) {
                groups[idx].paths.push(path.clone());
            } else {
                let idx = groups.len();
                group_idx_by_key.insert(key.clone(), idx);
                groups.push(StoryPickerGroup {
                    key,
                    label,
                    paths: vec![path.clone()],
                });
            }
        }

        let show_headers = groups.len() > 1 || groups.first().is_some_and(|g| !g.key.is_empty());
        (show_headers, groups)
    }

    fn subfolder_key_and_label(
        &self,
        path: &std::path::Path,
        root_label: &str,
    ) -> (String, String) {
        let Some(active_dir) = self.active_dir.as_ref() else {
            return (String::new(), root_label.to_owned());
        };
        let Some(parent) = path.parent() else {
            return (String::new(), root_label.to_owned());
        };
        let Ok(rel) = parent.strip_prefix(active_dir) else {
            return (String::new(), root_label.to_owned());
        };
        let comps: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if comps.is_empty() {
            (String::new(), root_label.to_owned())
        } else {
            (comps.join("/"), comps.join(" / "))
        }
    }

    pub fn paths_in_group(&self, key: &str) -> Vec<PathBuf> {
        self.grouped_candidates()
            .1
            .into_iter()
            .find(|g| g.key == key)
            .map(|g| g.paths)
            .unwrap_or_default()
    }

    pub fn ordered_selected(&self) -> Vec<PathBuf> {
        let (_, groups) = self.grouped_candidates();
        groups
            .into_iter()
            .flat_map(|g| g.paths)
            .filter(|p| self.selected_paths.contains(p))
            .collect()
    }
}

/// Paints the Story Picker thumbnail grid inside `splitter.first()`, grouping
/// photos under collapsible subfolder headers whenever nested subdirectories
/// are present.
/// Returns `(device_lost, visible_paths_to_schedule)`.
#[allow(clippy::too_many_arguments)]
pub fn paint_story_picker_canvas(
    ctx: &mut DrawingContext<'_>,
    size: Size,
    picker: &mut StoryPickerCanvasState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
    thumb_variant: RenderVariant,
    resolve_thumb: impl Fn(&std::path::Path) -> (PathBuf, RenderIdentity),
) -> Result<(bool, Vec<PathBuf>)> {
    let mut device_lost = false;
    let mut visible_paths = Vec::new();
    picker.hits.clear();

    ctx.clear(palette.photo_canvas_bg())?;
    let pad = 8.0;
    let gap = 6.0;
    let header_h = 26.0;
    let header_gap = 6.0;
    let section_gap = 12.0;
    let collapsed_gap = 4.0;
    let text_color = ui::rgb(ui::TEXT_EMPHASIS);
    let muted_color = ui::rgb(ui::TEXT_DIM);
    let caption_font = ui::canvas_font(10.0, FontWeight::Normal);
    let badge_font = ui::canvas_font(10.0, FontWeight::Bold);
    let header_font = ui::canvas_font(11.5, FontWeight::SemiBold);
    let count_font = ui::canvas_font(10.0, FontWeight::SemiBold);

    if picker.visible_candidates.is_empty() {
        picker.scroll_y = 0.0;
        picker.total_height = size.height;
        let msg = if picker.dir_images.is_empty() {
            "No photos in folder — pin or pick another album above."
        } else {
            "No photos match the current selection / Unused filter."
        };
        let _ = draw_truncated_text(
            ctx,
            muted_color,
            ui::canvas_font(11.5, FontWeight::Normal),
            Point::new(pad, pad + 12.0),
            (size.width - pad * 2.0).max(40.0),
            msg,
        );
        return Ok((false, visible_paths));
    }

    let usable_w = (size.width - pad * 2.0).max(80.0);
    let cols = if usable_w >= 190.0 { 2 } else { 1 };
    let cell_w = ((usable_w - gap * (cols - 1) as f64) / cols as f64).max(60.0);
    let cell_h = cell_w * 0.78 + 18.0;

    let (show_headers, groups) = picker.grouped_candidates();

    // First pass: compute exact content height so scroll clamping is stable.
    let mut content_h = pad;
    for (gi, group) in groups.iter().enumerate() {
        if show_headers {
            if gi > 0 {
                let prev_collapsed = picker.collapsed_groups.contains(&groups[gi - 1].key);
                content_h += if prev_collapsed {
                    collapsed_gap
                } else {
                    section_gap
                };
            }
            content_h += header_h;
            if picker.collapsed_groups.contains(&group.key) {
                continue;
            }
            content_h += header_gap;
        }
        let rows = group.paths.len().div_ceil(cols);
        content_h += rows as f64 * cell_h + rows.saturating_sub(1) as f64 * gap;
    }
    content_h += pad;

    picker.total_height = content_h.max(size.height);
    let max_scroll = (picker.total_height - size.height).max(0.0);
    picker.scroll_y = picker.scroll_y.clamp(0.0, max_scroll);

    // Second pass: paint visible headers and thumbnail cells.
    let mut cur_y = pad;
    for (gi, group) in groups.iter().enumerate() {
        let collapsed = show_headers && picker.collapsed_groups.contains(&group.key);
        if show_headers {
            if gi > 0 {
                let prev_collapsed = picker.collapsed_groups.contains(&groups[gi - 1].key);
                cur_y += if prev_collapsed {
                    collapsed_gap
                } else {
                    section_gap
                };
            }
            let hy = cur_y - picker.scroll_y;
            if hy + header_h >= 0.0 && hy <= size.height {
                let header_rect = Rect::new(Point::new(pad, hy), Size::new(usable_w, header_h));
                ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::PANEL)), header_rect)?;
                ctx.draw_rect(
                    BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER)), 1.0),
                    header_rect,
                )?;

                let used_in_group = group
                    .paths
                    .iter()
                    .filter(|p| picker.used_paths.contains(*p))
                    .count();
                let total_in_group = group.paths.len();
                let count_text = if used_in_group > 0 {
                    format!("{used_in_group}/{total_in_group}")
                } else {
                    format!("{total_in_group}")
                };
                let badge_w = (count_text.len() as f64 * 6.5 + 12.0).clamp(24.0, 64.0);
                let badge_rect = Rect::new(
                    Point::new(pad + usable_w - badge_w - 5.0, hy + 5.0),
                    Size::new(badge_w, 16.0),
                );
                let (badge_fill, badge_border, badge_fg) = if used_in_group == total_in_group {
                    (ui::rgb(ui::SUCCESS), ui::rgb(ui::SUCCESS), text_color)
                } else if used_in_group > 0 {
                    (
                        ui::rgb(ui::PANEL_SUNK),
                        ui::rgb(ui::SUCCESS),
                        ui::rgb(ui::TEXT),
                    )
                } else {
                    (
                        ui::rgb(ui::PANEL_SUNK),
                        ui::rgb(ui::BORDER_STRONG),
                        muted_color,
                    )
                };
                let _ = draw_badge(
                    ctx,
                    badge_rect,
                    badge_fill,
                    badge_border,
                    badge_fg,
                    count_font.clone(),
                    &count_text,
                );

                let chevron = if collapsed { "▸" } else { "▾" };
                let heading = format!("{chevron} {}", group.label);
                let title_max_w = (usable_w - badge_w - 18.0).max(24.0);
                let _ = draw_truncated_text(
                    ctx,
                    text_color,
                    header_font.clone(),
                    Point::new(pad + 6.0, hy + 6.0),
                    title_max_w,
                    &heading,
                );

                picker
                    .hits
                    .push((header_rect, StoryPickerHit::GroupHeader(group.key.clone())));
            }
            cur_y += header_h;
            if collapsed {
                continue;
            }
            cur_y += header_gap;
        }

        for (idx, path) in group.paths.iter().enumerate() {
            let col = idx % cols;
            let row = idx / cols;
            let x = pad + col as f64 * (cell_w + gap);
            let y = cur_y + row as f64 * (cell_h + gap) - picker.scroll_y;
            if y + cell_h < 0.0 || y > size.height {
                continue;
            }
            visible_paths.push(path.clone());
            let cell_rect = Rect::new(Point::new(x, y), Size::new(cell_w, cell_h));
            let img_rect = Rect::new(
                Point::new(x + 2.0, y + 2.0),
                Size::new((cell_w - 4.0).max(1.0), (cell_h - 20.0).max(1.0)),
            );
            let selected = picker.selected_paths.contains(path);
            let used = picker.used_paths.contains(path);

            ctx.fill_rect(SolidColorBrush::new(palette.tile_surface()), cell_rect)?;
            ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::CANVAS_DEEP)), img_rect)?;

            let (display_path, identity) = resolve_thumb(path);
            match thumbnails.state_for_variant(&display_path, identity, thumb_variant) {
                PreviewState::Loaded(preview) => {
                    match image_cache.get_or_upload(ctx, &preview.image) {
                        Ok(img) => {
                            let (iw, ih) = preview.metadata.output_dimensions;
                            let fit = fitted_rect(img_rect, iw, ih);
                            if let Err(err) = ctx.draw_image(img, fit, None)
                                && err.is_device_lost()
                            {
                                device_lost = true;
                            }
                        }
                        Err(err) if err.is_device_lost() => device_lost = true,
                        Err(_) => {}
                    }
                }
                PreviewState::Error(_) => {
                    let _ = draw_truncated_text(
                        ctx,
                        ui::rgb(ui::ERROR_TEXT),
                        badge_font.clone(),
                        Point::new(img_rect.origin.x + 6.0, img_rect.origin.y + 18.0),
                        (img_rect.size.width - 12.0).max(20.0),
                        "Error",
                    );
                }
                _ => {}
            }

            let border = if selected {
                palette.accent()
            } else {
                palette.tile_border()
            };
            let thickness = if selected { 2.0 } else { 1.0 };
            ctx.draw_rect(
                BrushPen::new(SolidColorBrush::new(border), thickness),
                cell_rect,
            )?;

            if used {
                let badge_rect = Rect::new(
                    Point::new(x + cell_w - 24.0, y + 4.0),
                    Size::new(20.0, 16.0),
                );
                let _ = draw_badge(
                    ctx,
                    badge_rect,
                    ui::rgb(ui::SUCCESS),
                    ui::rgb(ui::SUCCESS),
                    text_color,
                    badge_font.clone(),
                    "✓",
                );
            }

            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("photo");
            let _ = draw_truncated_text(
                ctx,
                if selected { text_color } else { muted_color },
                caption_font.clone(),
                Point::new(x + 4.0, y + cell_h - 16.0),
                (cell_w - 8.0).max(20.0),
                fname,
            );

            picker
                .hits
                .push((cell_rect, StoryPickerHit::Photo(path.clone())));
        }

        let rows = group.paths.len().div_ceil(cols);
        cur_y += rows as f64 * cell_h + rows.saturating_sub(1) as f64 * gap;
    }

    Ok((device_lost, visible_paths))
}

#[cfg(test)]
mod tests {
    use test_r::test;

    use super::*;

    #[test]
    fn story_picker_flat_folder_stays_ungrouped() {
        let root = PathBuf::from("/photos/2025/Beach");
        let mut picker = StoryPickerCanvasState {
            active_dir: Some(root.clone()),
            visible_candidates: vec![root.join("a.jpg"), root.join("b.jpg")],
            ..Default::default()
        };
        let (show_headers, groups) = picker.grouped_candidates();
        assert!(!show_headers);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].key, "");
        assert_eq!(groups[0].paths.len(), 2);

        picker.selected_paths.insert(root.join("b.jpg"));
        assert_eq!(picker.ordered_selected(), vec![root.join("b.jpg")]);
    }

    #[test]
    fn story_picker_nested_folders_group_by_subfolder_in_chronological_order() {
        let root = PathBuf::from("/photos/2023/Motorozás");
        let day1_a = root.join("2023-08-16").join("IMG_001.JPG");
        let day2_mob = root.join("2023-08-17").join("mobil").join("IMG_002.HEIC");
        let day1_b = root.join("2023-08-16").join("IMG_003.JPG");
        let direct = root.join("overview.jpg");

        let mut picker = StoryPickerCanvasState {
            active_dir: Some(root),
            visible_candidates: vec![
                day1_a.clone(),
                day2_mob.clone(),
                day1_b.clone(),
                direct.clone(),
            ],
            ..Default::default()
        };

        let (show_headers, groups) = picker.grouped_candidates();
        assert!(show_headers);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].key, "2023-08-16");
        assert_eq!(groups[0].label, "2023-08-16");
        assert_eq!(groups[0].paths, vec![day1_a.clone(), day1_b.clone()]);
        assert_eq!(groups[1].key, "2023-08-17/mobil");
        assert_eq!(groups[1].label, "2023-08-17 / mobil");
        assert_eq!(groups[1].paths, vec![day2_mob.clone()]);
        assert_eq!(groups[2].key, "");
        assert_eq!(groups[2].label, "Motorozás");
        assert_eq!(groups[2].paths, vec![direct.clone()]);

        // `ordered_selected()` follows visual grouped order (day1_a, day1_b before day2_mob).
        picker.selected_paths.insert(day2_mob.clone());
        picker.selected_paths.insert(day1_b.clone());
        picker.selected_paths.insert(day1_a.clone());
        assert_eq!(picker.ordered_selected(), vec![day1_a, day1_b, day2_mob]);
    }
}
