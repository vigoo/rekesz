//! Full-window Import workspace state & center `Canvas` photo-grid / scanner
//! platen painter (`winio` M2 + M3).

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    controller::{ImportListing, format_bytes, path_display_name},
    import::{DestinationPreset, ScannedPhoto},
    preview::{PreviewCache, PreviewState},
    rendering::RenderIdentity,
    sources::SourceBacking,
    ui::{self, ThemePalette},
};

use super::{
    canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect},
    scanner_platen::{PlatenPaintParams, ScannerPlatenState, paint_scanner_platen},
};

const TILE_W: f64 = 172.0;
const TILE_GAP: f64 = 12.0;
const PAD: f64 = 16.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportSourceItem {
    Volume {
        label: String,
        path: PathBuf,
        available: Option<u64>,
        total: Option<u64>,
    },
    Folder {
        path: PathBuf,
        available: Option<u64>,
        total: Option<u64>,
    },
    Scanner {
        label: String,
        model: String,
        key: Option<String>,
    },
}

fn capacity_meter(available: Option<u64>, total: Option<u64>) -> Option<(f64, Color, String)> {
    let (avail, tot) = (available?, total?);
    if tot == 0 {
        return None;
    }
    let used = (1.0 - (avail as f64 / tot as f64)).clamp(0.0, 1.0);
    let color = if used >= 0.88 {
        ui::rgb(0xc85548)
    } else if used >= 0.70 {
        ui::rgb(0xd99b38)
    } else {
        ui::rgb(0x3da86e)
    };
    let subtitle = format!("{} free of {}", format_bytes(avail), format_bytes(tot));
    Some((used, color, subtitle))
}

impl ImportSourceItem {
    pub fn title(&self) -> String {
        match self {
            Self::Volume { label, .. } => label.clone(),
            Self::Folder { path, .. } => path_display_name(path),
            Self::Scanner { label, .. } => label.clone(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Volume { label, .. } => label.clone(),
            Self::Folder { path, .. } => path_display_name(path),
            Self::Scanner { label, .. } => label.clone(),
        }
    }

    pub fn to_rich_list_item(&self) -> ListBoxItem {
        match self {
            Self::Volume {
                label,
                available,
                total,
                ..
            } => {
                let mut item = ListBoxItem::new(label).with_badge("💾", Some(ui::rgb(0x9fb8d8)));
                if let Some((used, color, sub)) = capacity_meter(*available, *total) {
                    item = item.with_meter(used, color).with_subtitle(sub);
                }
                item
            }
            Self::Folder {
                path,
                available,
                total,
            } => {
                let mut item = ListBoxItem::new(path_display_name(path))
                    .with_badge("📁", Some(ui::rgb(0xe3b857)));
                if let Some((used, color, sub)) = capacity_meter(*available, *total) {
                    item = item.with_meter(used, color).with_subtitle(sub);
                }
                item
            }
            Self::Scanner { label, model, .. } => {
                let mut item = ListBoxItem::new(label).with_badge("🖨", Some(ui::rgb(0x88b4e8)));
                if !model.is_empty() {
                    item = item.with_subtitle(model);
                }
                item
            }
        }
    }

    pub fn folder_path(&self) -> Option<&PathBuf> {
        match self {
            Self::Volume { path, .. } | Self::Folder { path, .. } => Some(path),
            Self::Scanner { .. } => None,
        }
    }

    pub fn scanner_key(&self) -> Option<&str> {
        match self {
            Self::Scanner { key, .. } => key.as_deref(),
            _ => None,
        }
    }
}

pub struct ImportViewState {
    pub sources: Vec<ImportSourceItem>,
    pub row_to_source: Vec<Option<usize>>,
    pub active_source: Option<usize>,
    pub listing: ImportListing,
    pub photos: Vec<ScannedPhoto>,
    pub selected_keys: HashSet<String>,
    pub duplicate_keys: HashSet<String>,
    pub include_duplicates: bool,
    pub destination_base: Option<PathBuf>,
    pub preset: DestinationPreset,
    pub library_index_count: usize,
    pub importing: bool,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub scroll_y: f64,
    pub hit_regions: Vec<(Rect, String)>,
    pub platen: ScannerPlatenState,
    pub source_poll_scheduled: bool,
    pub push_poll_scheduled: bool,
}

impl ImportViewState {
    pub fn new(
        recent_sources: &[PathBuf],
        preset: DestinationPreset,
        include_duplicates: bool,
    ) -> Self {
        #[allow(unused_mut)]
        let mut sources: Vec<ImportSourceItem> = recent_sources
            .iter()
            .filter(|p| p.is_dir())
            .cloned()
            .map(|path| ImportSourceItem::Folder {
                path,
                available: None,
                total: None,
            })
            .collect();
        #[cfg(test)]
        sources.push(ImportSourceItem::Scanner {
            label: "Flatbed Scanner (eSCL)".to_owned(),
            model: "Network eSCL scanner".to_owned(),
            key: None,
        });
        Self {
            sources,
            row_to_source: Vec::new(),
            active_source: None,
            listing: ImportListing::Loaded,
            photos: Vec::new(),
            selected_keys: HashSet::new(),
            duplicate_keys: HashSet::new(),
            include_duplicates,
            destination_base: None,
            preset,
            library_index_count: 0,
            importing: false,
            cancel_flag: None,
            scroll_y: 0.0,
            hit_regions: Vec::new(),
            platen: ScannerPlatenState::default(),
            source_poll_scheduled: false,
            push_poll_scheduled: false,
        }
    }

    pub fn is_scanner_active(&self) -> bool {
        self.active_source
            .and_then(|idx| self.sources.get(idx))
            .is_some_and(|s| matches!(s, ImportSourceItem::Scanner { .. }))
    }

    pub fn selected_bytes(&self) -> u64 {
        self.selected_photos().iter().fold(0u64, |acc, p| {
            acc.saturating_add(p.primary.size)
                .saturating_add(p.companion.as_ref().map_or(0, |c| c.size))
        })
    }

    pub fn total_content_height(&self, viewport: Size) -> f64 {
        if self.is_scanner_active() || self.photos.is_empty() {
            return 0.0;
        }
        let avail_w = (viewport.width - PAD * 2.0).max(TILE_W);
        let cols = ((avail_w + TILE_GAP) / (TILE_W + TILE_GAP))
            .floor()
            .max(1.0) as usize;
        let tile_h = TILE_W + 38.0;
        let rows = self.photos.len().div_ceil(cols);
        PAD * 2.0 + (rows as f64) * (tile_h + TILE_GAP)
    }

    pub fn select_all(&mut self) {
        self.selected_keys = self.photos.iter().map(ScannedPhoto::key).collect();
    }

    pub fn select_new_only(&mut self) {
        self.selected_keys = self
            .photos
            .iter()
            .map(ScannedPhoto::key)
            .filter(|k| !self.duplicate_keys.contains(k))
            .collect();
    }

    pub fn select_none(&mut self) {
        self.selected_keys.clear();
    }

    pub fn selected_photos(&self) -> Vec<ScannedPhoto> {
        self.photos
            .iter()
            .filter(|p| {
                let key = p.key();
                self.selected_keys.contains(&key)
                    && (self.include_duplicates || !self.duplicate_keys.contains(&key))
            })
            .cloned()
            .collect()
    }

    pub fn hit_test_photo(&self, pos: Point) -> Option<String> {
        self.hit_regions
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pos))
            .map(|(_, key)| key.clone())
    }
}

pub fn paint_import_canvas(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    state: &mut ImportViewState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
) -> Result<bool> {
    if state.is_scanner_active() {
        let mut params = PlatenPaintParams {
            state: &state.platen,
            batch_photos: &state.photos,
            selected_keys: &state.selected_keys,
            thumbnails,
            hit_regions: &mut state.hit_regions,
            image_cache,
            palette,
        };
        return paint_scanner_platen(ctx, viewport, &mut params);
    }

    ctx.clear(palette.photo_canvas_bg())?;
    ctx.set_interpolation_mode(InterpolationMode::Linear);
    state.hit_regions.clear();

    let heading_font = ui::canvas_font(13.5, FontWeight::SemiBold);
    let caption_font = ui::canvas_font(11.5, FontWeight::Normal);
    let badge_font = ui::canvas_font(10.0, FontWeight::SemiBold);

    match &state.listing {
        ImportListing::Loading => {
            draw_truncated_text(
                ctx,
                ui::rgb(ui::TEXT_DIM),
                heading_font,
                Point::new(24.0, 24.0),
                (viewport.width - 48.0).max(40.0),
                "Scanning source folder for photos…",
            )?;
            return Ok(false);
        }
        ImportListing::Error(err) => {
            draw_truncated_text(
                ctx,
                ui::rgb(ui::ERROR_TEXT),
                heading_font,
                Point::new(24.0, 24.0),
                (viewport.width - 48.0).max(40.0),
                &format!("Cannot scan source: {err}"),
            )?;
            return Ok(false);
        }
        ImportListing::Loaded if state.photos.is_empty() => {
            draw_truncated_text(
                ctx,
                ui::rgb(ui::TEXT_DIM),
                heading_font,
                Point::new(24.0, 24.0),
                (viewport.width - 48.0).max(40.0),
                if state.active_source.is_none() {
                    "Choose a source folder on the left or click “+ Browse folder…” to import photos."
                } else {
                    "No supported photos found in this source."
                },
            )?;
            return Ok(false);
        }
        ImportListing::Loaded => {}
    }

    let mut device_lost = false;
    let avail_w = (viewport.width - PAD * 2.0).max(TILE_W);
    let cols = ((avail_w + TILE_GAP) / (TILE_W + TILE_GAP))
        .floor()
        .max(1.0) as usize;
    let total_w = (cols as f64) * TILE_W + ((cols.saturating_sub(1)) as f64) * TILE_GAP;
    let start_x = ((viewport.width - total_w) * 0.5).max(PAD);
    let tile_h = TILE_W + 38.0;
    let radius = Size::new(6.0, 6.0);

    for (idx, photo) in state.photos.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let x = start_x + (col as f64) * (TILE_W + TILE_GAP);
        let y = PAD + (row as f64) * (tile_h + TILE_GAP) - state.scroll_y;
        if y + tile_h < 0.0 || y > viewport.height {
            continue;
        }
        let key = photo.key();
        let selected = state.selected_keys.contains(&key);
        let duplicate = state.duplicate_keys.contains(&key);
        let rect = Rect::new(Point::new(x, y), Size::new(TILE_W, tile_h));
        ctx.fill_round_rect(
            SolidColorBrush::new(if selected {
                palette.selection_fill()
            } else {
                palette.tile_surface()
            }),
            rect,
            radius,
        )?;
        ctx.draw_round_rect(
            BrushPen::new(
                SolidColorBrush::new(if selected {
                    palette.accent()
                } else {
                    palette.tile_border()
                }),
                if selected { 2.0 } else { 1.0 },
            ),
            rect,
            radius,
        )?;

        let img_area = Rect::new(
            Point::new(x + 6.0, y + 6.0),
            Size::new(TILE_W - 12.0, TILE_W - 12.0),
        );
        ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::CANVAS)), img_area)?;
        if let SourceBacking::Path(path) = &photo.primary.backing
            && let PreviewState::Loaded(preview) =
                thumbnails.state_for(path, RenderIdentity::default())
        {
            match image_cache.get_or_upload(ctx, &preview.image) {
                Ok(img) => {
                    let (iw, ih) = preview.metadata.output_dimensions;
                    let dst = fitted_rect(img_area, iw, ih);
                    if let Err(err) = ctx.draw_image(img, dst, None)
                        && err.is_device_lost()
                    {
                        device_lost = true;
                    }
                }
                Err(err) if err.is_device_lost() => device_lost = true,
                Err(_) => {}
            }
        }

        // Check badge
        draw_badge(
            ctx,
            Rect::new(
                Point::new(img_area.origin.x + 6.0, img_area.origin.y + 6.0),
                Size::new(20.0, 20.0),
            ),
            if selected {
                palette.accent()
            } else {
                ui::rgba(ui::FLOATING_BAR)
            },
            ui::rgb(ui::TEXT_EMPHASIS),
            ui::rgb(ui::TEXT_EMPHASIS),
            badge_font.clone(),
            if selected { "✓" } else { "" },
        )?;

        if duplicate {
            draw_badge(
                ctx,
                Rect::new(
                    Point::new(
                        img_area.origin.x + img_area.size.width - 38.0,
                        img_area.origin.y + 6.0,
                    ),
                    Size::new(32.0, 18.0),
                ),
                ui::rgba(ui::FLOATING_BAR),
                ui::rgb(ui::CAPACITY_WARN),
                ui::rgb(ui::CAPACITY_WARN),
                badge_font.clone(),
                "DUP",
            )?;
        }

        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_EMPHASIS),
            caption_font.clone(),
            Point::new(x + 8.0, y + TILE_W + 2.0),
            TILE_W - 16.0,
            &photo.primary.name,
        )?;
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_DIM),
            badge_font.clone(),
            Point::new(x + 8.0, y + TILE_W + 19.0),
            TILE_W - 16.0,
            &format_bytes(photo.primary.size),
        )?;

        state.hit_regions.push((rect, key));
    }

    Ok(device_lost)
}
