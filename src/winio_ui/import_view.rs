//! Full-window Import workspace state & center `Canvas` photo-grid / scanner
//! platen painter (`winio` M2 + M3).

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::Result;
use chrono::{Datelike, Days, Local, NaiveDate};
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
const DAY_HEADER_H: f64 = 32.0;
const DAY_GAP: f64 = 14.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImportSortOrder {
    #[default]
    NewestFirst,
    OldestFirst,
}

impl ImportSortOrder {
    pub const LABELS: [&'static str; 2] = ["Newest first", "Oldest first"];

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::OldestFirst,
            _ => Self::NewestFirst,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::NewestFirst => 0,
            Self::OldestFirst => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImportDateFilter {
    #[default]
    All,
    Today,
    Last7Days,
    Last30Days,
    Last90Days,
    ThisYear,
    Custom,
}

impl ImportDateFilter {
    pub const LABELS: [&'static str; 7] = [
        "All dates",
        "Today",
        "Last 7 days",
        "Last 30 days",
        "Last 90 days",
        "This year",
        "From date…",
    ];

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Today,
            2 => Self::Last7Days,
            3 => Self::Last30Days,
            4 => Self::Last90Days,
            5 => Self::ThisYear,
            6 => Self::Custom,
            _ => Self::All,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Today => 1,
            Self::Last7Days => 2,
            Self::Last30Days => 3,
            Self::Last90Days => 4,
            Self::ThisYear => 5,
            Self::Custom => 6,
        }
    }

    pub fn cutoff_date(self, today: NaiveDate, custom_text: &str) -> Option<NaiveDate> {
        match self {
            Self::All => None,
            Self::Today => Some(today),
            Self::Last7Days => today.checked_sub_days(Days::new(6)),
            Self::Last30Days => today.checked_sub_days(Days::new(29)),
            Self::Last90Days => today.checked_sub_days(Days::new(89)),
            Self::ThisYear => NaiveDate::from_ymd_opt(today.year(), 1, 1),
            Self::Custom => NaiveDate::parse_from_str(custom_text.trim(), "%Y-%m-%d").ok(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImportDayGroup {
    pub date: Option<NaiveDate>,
    pub label: String,
    pub photo_indices: Vec<usize>,
}

pub fn photo_local_date(photo: &ScannedPhoto) -> Option<NaiveDate> {
    photo
        .primary
        .modified
        .map(|t| chrono::DateTime::<Local>::from(t).date_naive())
}

fn format_day_label(date: Option<NaiveDate>, today: NaiveDate) -> String {
    let Some(date) = date else {
        return "Unknown date".to_owned();
    };
    let formatted = date.format("%b %-d, %Y").to_string();
    if date == today {
        format!("Today · {formatted}")
    } else if today.checked_sub_days(Days::new(1)) == Some(date) {
        format!("Yesterday · {formatted}")
    } else {
        formatted
    }
}

fn grid_columns(viewport: Size) -> usize {
    let avail_w = (viewport.width - PAD * 2.0).max(TILE_W);
    ((avail_w + TILE_GAP) / (TILE_W + TILE_GAP))
        .floor()
        .max(1.0) as usize
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportSourceItem {
    Volume {
        label: String,
        path: PathBuf,
        available: Option<u64>,
        total: Option<u64>,
    },
    Device {
        id: String,
        label: String,
        model: String,
        backing: SourceBacking,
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
            Self::Volume { label, .. }
            | Self::Device { label, .. }
            | Self::Scanner { label, .. } => label.clone(),
            Self::Folder { path, .. } => path_display_name(path),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Volume { label, .. }
            | Self::Device { label, .. }
            | Self::Scanner { label, .. } => label.clone(),
            Self::Folder { path, .. } => path_display_name(path),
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
            Self::Device {
                label,
                model,
                available,
                total,
                ..
            } => {
                let mut item = ListBoxItem::new(label).with_badge("📱", Some(ui::rgb(0x7cc8a8)));
                if let Some((used, color, sub)) = capacity_meter(*available, *total) {
                    item = item.with_meter(used, color).with_subtitle(sub);
                } else if !model.is_empty() {
                    item = item.with_subtitle(model);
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
            Self::Device { .. } | Self::Scanner { .. } => None,
        }
    }

    pub fn device_id(&self) -> Option<&str> {
        match self {
            Self::Device { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    pub fn source_backing(&self) -> Option<SourceBacking> {
        match self {
            Self::Volume { path, .. } | Self::Folder { path, .. } => {
                Some(SourceBacking::Path(path.clone()))
            }
            Self::Device { backing, .. } => Some(backing.clone()),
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
    pub day_groups: Vec<ImportDayGroup>,
    pub date_filter: ImportDateFilter,
    pub custom_since_date: String,
    pub sort_order: ImportSortOrder,
    pub selected_keys: HashSet<String>,
    pub duplicate_keys: HashSet<String>,
    pub include_duplicates: bool,
    pub destination_base: Option<PathBuf>,
    pub preset: DestinationPreset,
    pub library_index_count: usize,
    pub importing: bool,
    pub scan_generation: u64,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub staging_cancel: Option<Arc<AtomicBool>>,
    pub staging_keys: Vec<String>,
    pub staging_debounce_scheduled: bool,
    pub scroll_y: f64,
    pub hit_regions: Vec<(Rect, String)>,
    pub day_hit_regions: Vec<(Rect, usize)>,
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
            day_groups: Vec::new(),
            date_filter: ImportDateFilter::All,
            custom_since_date: String::new(),
            sort_order: ImportSortOrder::NewestFirst,
            selected_keys: HashSet::new(),
            duplicate_keys: HashSet::new(),
            include_duplicates,
            destination_base: None,
            preset,
            library_index_count: 0,
            importing: false,
            scan_generation: 0,
            cancel_flag: None,
            staging_cancel: None,
            staging_keys: Vec::new(),
            staging_debounce_scheduled: false,
            scroll_y: 0.0,
            hit_regions: Vec::new(),
            day_hit_regions: Vec::new(),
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

    pub fn rebuild_day_groups(&mut self) {
        self.rebuild_day_groups_for_today(Local::now().date_naive());
    }

    pub fn rebuild_day_groups_for_today(&mut self, today: NaiveDate) {
        let cutoff = self.date_filter.cutoff_date(today, &self.custom_since_date);
        let mut indexed: Vec<(usize, Option<NaiveDate>)> = self
            .photos
            .iter()
            .enumerate()
            .filter_map(|(idx, photo)| {
                let date = photo_local_date(photo);
                if let Some(min_date) = cutoff {
                    let photo_date = date?;
                    if photo_date < min_date {
                        return None;
                    }
                }
                Some((idx, date))
            })
            .collect();

        let sort_order = self.sort_order;
        indexed.sort_by(|&(a_idx, _), &(b_idx, _)| {
            let a = &self.photos[a_idx];
            let b = &self.photos[b_idx];
            let time_cmp = match (a.primary.modified, b.primary.modified) {
                (Some(ta), Some(tb)) => match sort_order {
                    ImportSortOrder::NewestFirst => tb.cmp(&ta),
                    ImportSortOrder::OldestFirst => ta.cmp(&tb),
                },
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            };
            time_cmp.then_with(|| match sort_order {
                ImportSortOrder::NewestFirst => b
                    .directory
                    .cmp(&a.directory)
                    .then_with(|| b.primary.name.cmp(&a.primary.name)),
                ImportSortOrder::OldestFirst => a
                    .directory
                    .cmp(&b.directory)
                    .then_with(|| a.primary.name.cmp(&b.primary.name)),
            })
        });

        let mut groups: Vec<ImportDayGroup> = Vec::new();
        for (idx, date) in indexed {
            if let Some(last) = groups.last_mut()
                && last.date == date
            {
                last.photo_indices.push(idx);
            } else {
                groups.push(ImportDayGroup {
                    date,
                    label: format_day_label(date, today),
                    photo_indices: vec![idx],
                });
            }
        }
        self.day_groups = groups;
    }

    pub fn filtered_photo_count(&self) -> usize {
        self.day_groups.iter().map(|g| g.photo_indices.len()).sum()
    }

    pub fn selected_bytes(&self) -> u64 {
        self.selected_photos().iter().fold(0u64, |acc, p| {
            acc.saturating_add(p.primary.size)
                .saturating_add(p.companion.as_ref().map_or(0, |c| c.size))
        })
    }

    pub fn total_content_height(&self, viewport: Size) -> f64 {
        if self.is_scanner_active() || self.day_groups.is_empty() {
            return 0.0;
        }
        let cols = grid_columns(viewport);
        let tile_h = TILE_W + 38.0;
        let mut y = PAD;
        for group in &self.day_groups {
            y += DAY_HEADER_H;
            let rows = group.photo_indices.len().div_ceil(cols);
            y += (rows as f64) * (tile_h + TILE_GAP);
            y += DAY_GAP;
        }
        y + PAD
    }

    /// Indices into `self.photos` for tiles intersecting the viewport (ordered
    /// first) followed by tiles within `buffer_px` above/below the viewport.
    pub fn visible_photo_indices(&self, viewport: Size, buffer_px: f64) -> Vec<usize> {
        if self.is_scanner_active() || self.day_groups.is_empty() {
            return Vec::new();
        }
        let vp_h = if viewport.height > 1.0 {
            viewport.height
        } else {
            720.0
        };
        let cols = grid_columns(viewport);
        let tile_h = TILE_W + 38.0;
        let row_step = tile_h + TILE_GAP;

        let mut on_screen = Vec::new();
        let mut buffered = Vec::new();
        let mut group_y = PAD;

        for group in &self.day_groups {
            let tiles_top = group_y + DAY_HEADER_H;
            let rows = group.photo_indices.len().div_ceil(cols);
            let group_bottom = tiles_top + (rows as f64) * row_step;

            let rel_top = tiles_top - self.scroll_y;
            let rel_bottom = group_bottom - self.scroll_y;
            if rel_bottom >= -buffer_px && rel_top <= vp_h + buffer_px {
                for (pos, &photo_idx) in group.photo_indices.iter().enumerate() {
                    let row = pos / cols;
                    let y = tiles_top + (row as f64) * row_step - self.scroll_y;
                    if y + tile_h >= 0.0 && y <= vp_h {
                        on_screen.push(photo_idx);
                    } else if y + tile_h >= -buffer_px && y <= vp_h + buffer_px {
                        buffered.push(photo_idx);
                    }
                }
            }
            group_y = group_bottom + DAY_GAP;
        }
        on_screen.extend(buffered);
        on_screen
    }

    pub fn select_all(&mut self) {
        self.selected_keys = self
            .day_groups
            .iter()
            .flat_map(|g| g.photo_indices.iter())
            .map(|&idx| self.photos[idx].key())
            .collect();
    }

    pub fn select_new_only(&mut self) {
        self.selected_keys = self
            .day_groups
            .iter()
            .flat_map(|g| g.photo_indices.iter())
            .map(|&idx| self.photos[idx].key())
            .filter(|k| !self.duplicate_keys.contains(k))
            .collect();
    }

    pub fn select_none(&mut self) {
        self.selected_keys.clear();
    }

    pub fn toggle_day_selection(&mut self, group_idx: usize) {
        let Some(group) = self.day_groups.get(group_idx) else {
            return;
        };
        let keys: Vec<String> = group
            .photo_indices
            .iter()
            .map(|&idx| self.photos[idx].key())
            .collect();
        let all_selected = !keys.is_empty() && keys.iter().all(|k| self.selected_keys.contains(k));
        if all_selected {
            for key in keys {
                self.selected_keys.remove(&key);
            }
        } else {
            for key in keys {
                self.selected_keys.insert(key);
            }
        }
    }

    pub fn selected_photos(&self) -> Vec<ScannedPhoto> {
        if self.is_scanner_active() {
            return self
                .photos
                .iter()
                .filter(|p| {
                    let key = p.key();
                    self.selected_keys.contains(&key)
                        && (self.include_duplicates || !self.duplicate_keys.contains(&key))
                })
                .cloned()
                .collect();
        }
        self.day_groups
            .iter()
            .flat_map(|g| g.photo_indices.iter())
            .filter_map(|&idx| {
                let p = &self.photos[idx];
                let key = p.key();
                (self.selected_keys.contains(&key)
                    && (self.include_duplicates || !self.duplicate_keys.contains(&key)))
                .then(|| p.clone())
            })
            .collect()
    }

    pub fn hit_test_photo(&self, pos: Point) -> Option<String> {
        self.hit_regions
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pos))
            .map(|(_, key)| key.clone())
    }

    pub fn hit_test_day_header(&self, pos: Point) -> Option<usize> {
        self.day_hit_regions
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pos))
            .map(|(_, group_idx)| *group_idx)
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
        state.day_hit_regions.clear();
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
    state.day_hit_regions.clear();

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
        ImportListing::Loaded if state.day_groups.is_empty() => {
            draw_truncated_text(
                ctx,
                ui::rgb(ui::TEXT_DIM),
                heading_font,
                Point::new(24.0, 24.0),
                (viewport.width - 48.0).max(40.0),
                if state.active_source.is_none() {
                    "Choose a source on the left or click “+ Browse folder…” to import photos."
                } else if !state.photos.is_empty() {
                    "No photos match the selected date filter."
                } else {
                    "No supported photos found in this source."
                },
            )?;
            return Ok(false);
        }
        ImportListing::Loaded => {}
    }

    let mut device_lost = false;
    let cols = grid_columns(viewport);
    let total_w = (cols as f64) * TILE_W + ((cols.saturating_sub(1)) as f64) * TILE_GAP;
    let start_x = ((viewport.width - total_w) * 0.5).max(PAD);
    let tile_h = TILE_W + 38.0;
    let row_step = tile_h + TILE_GAP;
    let radius = Size::new(6.0, 6.0);

    let mut group_y = PAD;
    for (group_idx, group) in state.day_groups.iter().enumerate() {
        let header_y = group_y - state.scroll_y;
        let tiles_top = group_y + DAY_HEADER_H;
        let rows = group.photo_indices.len().div_ceil(cols);
        let group_bottom = tiles_top + (rows as f64) * row_step;

        if header_y + DAY_HEADER_H >= 0.0 && header_y <= viewport.height {
            let selected_in_day = group
                .photo_indices
                .iter()
                .filter(|&&idx| state.selected_keys.contains(&state.photos[idx].key()))
                .count();
            let total_in_day = group.photo_indices.len();
            let all_selected = total_in_day > 0 && selected_in_day == total_in_day;
            let some_selected = selected_in_day > 0 && !all_selected;

            let check_rect = Rect::new(Point::new(start_x, header_y + 4.0), Size::new(18.0, 18.0));
            draw_badge(
                ctx,
                check_rect,
                if all_selected || some_selected {
                    palette.accent()
                } else {
                    ui::rgba(ui::FLOATING_BAR)
                },
                ui::rgb(ui::TEXT_EMPHASIS),
                ui::rgb(ui::TEXT_EMPHASIS),
                badge_font.clone(),
                if all_selected {
                    "✓"
                } else if some_selected {
                    "−"
                } else {
                    ""
                },
            )?;

            let header_text = format!("{}  ({total_in_day})", group.label);
            draw_truncated_text(
                ctx,
                ui::rgb(ui::TEXT_EMPHASIS),
                heading_font.clone(),
                Point::new(start_x + 26.0, header_y + 4.0),
                (total_w - 26.0).max(40.0),
                &header_text,
            )?;

            let rule_y = header_y + DAY_HEADER_H - 5.0;
            ctx.draw_line(
                BrushPen::new(SolidColorBrush::new(palette.tile_border()), 1.0),
                Point::new(start_x, rule_y),
                Point::new(start_x + total_w, rule_y),
            )?;

            state.day_hit_regions.push((
                Rect::new(
                    Point::new(start_x, header_y),
                    Size::new(total_w, DAY_HEADER_H),
                ),
                group_idx,
            ));
        }

        if group_bottom - state.scroll_y >= 0.0 && tiles_top - state.scroll_y <= viewport.height {
            for (pos, &photo_idx) in group.photo_indices.iter().enumerate() {
                let row = pos / cols;
                let col = pos % cols;
                let x = start_x + (col as f64) * (TILE_W + TILE_GAP);
                let y = tiles_top + (row as f64) * row_step - state.scroll_y;
                if y + tile_h < 0.0 || y > viewport.height {
                    continue;
                }
                let photo = &state.photos[photo_idx];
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
        }
        group_y = group_bottom + DAY_GAP;
    }

    Ok(device_lost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rekesz::import::ScannedFile;
    use test_r::test;

    fn photo_on(name: &str, year: i32, month: u32, day: u32, hour: u32) -> ScannedPhoto {
        let local = Local
            .with_ymd_and_hms(year, month, day, hour, 0, 0)
            .single()
            .expect("valid local datetime");
        let modified = std::time::SystemTime::from(local);
        ScannedPhoto {
            directory: "100APPLE".to_owned(),
            primary: ScannedFile {
                backing: SourceBacking::Path(PathBuf::from(format!("/mock/{name}"))),
                name: name.to_owned(),
                size: 1024,
                modified: Some(modified),
            },
            companion: None,
        }
    }

    #[test]
    fn day_groups_sort_newest_first_and_filter_by_cutoff() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let mut state = ImportViewState::new(&[], DestinationPreset::default(), false);
        state.photos = vec![
            photo_on("OLD.JPG", 2025, 6, 1, 10),
            photo_on("YEST_A.JPG", 2026, 12, 21, 9),
            photo_on("TODAY.JPG", 2026, 12, 22, 12),
            photo_on("YEST_B.JPG", 2026, 12, 21, 15),
        ];
        state.rebuild_day_groups_for_today(today);

        assert_eq!(state.day_groups.len(), 3);
        assert!(state.day_groups[0].label.starts_with("Today · "));
        assert_eq!(state.day_groups[0].photo_indices, vec![2]);
        assert!(state.day_groups[1].label.starts_with("Yesterday · "));
        assert_eq!(state.day_groups[1].photo_indices, vec![3, 1]);
        assert_eq!(state.day_groups[2].label, "Jun 1, 2025");

        // Filter to Last 7 days drops the 2025 photo.
        state.date_filter = ImportDateFilter::Last7Days;
        state.rebuild_day_groups_for_today(today);
        assert_eq!(state.day_groups.len(), 2);
        assert_eq!(state.filtered_photo_count(), 3);

        // Custom cutoff excludes everything before Dec 22.
        state.date_filter = ImportDateFilter::Custom;
        state.custom_since_date = "2026-12-22".to_owned();
        state.rebuild_day_groups_for_today(today);
        assert_eq!(state.day_groups.len(), 1);
        assert_eq!(state.filtered_photo_count(), 1);

        // Selection and selected_photos respect the active filter.
        state.select_all();
        assert_eq!(state.selected_photos().len(), 1);
        assert_eq!(state.selected_photos()[0].primary.name, "TODAY.JPG");

        // Oldest-first reverses order across all dates.
        state.date_filter = ImportDateFilter::All;
        state.sort_order = ImportSortOrder::OldestFirst;
        state.rebuild_day_groups_for_today(today);
        assert_eq!(state.day_groups[0].label, "Jun 1, 2025");
        assert!(state.day_groups[2].label.starts_with("Today · "));
    }

    #[test]
    fn toggle_day_selection_selects_and_deselects_whole_day() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let mut state = ImportViewState::new(&[], DestinationPreset::default(), false);
        state.photos = vec![
            photo_on("A.JPG", 2026, 12, 22, 10),
            photo_on("B.JPG", 2026, 12, 22, 11),
            photo_on("C.JPG", 2026, 12, 20, 10),
        ];
        state.rebuild_day_groups_for_today(today);
        state.select_none();

        state.toggle_day_selection(0);
        assert_eq!(state.selected_photos().len(), 2);
        state.toggle_day_selection(0);
        assert_eq!(state.selected_photos().len(), 0);
    }

    #[test]
    fn visible_photo_indices_tracks_scroll_position_and_prioritizes_on_screen() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let mut state = ImportViewState::new(&[], DestinationPreset::default(), false);
        for i in 0..40 {
            let day = 1 + (i % 20);
            state
                .photos
                .push(photo_on(&format!("IMG_{i:04}.JPG"), 2026, 12, day, 12));
        }
        state.rebuild_day_groups_for_today(today);

        let viewport = Size::new(800.0, 500.0);
        let top_visible = state.visible_photo_indices(viewport, 200.0);
        assert!(!top_visible.is_empty());
        assert!(top_visible.len() < state.photos.len());

        let total_h = state.total_content_height(viewport);
        state.scroll_y = (total_h - viewport.height).max(0.0);
        let bottom_visible = state.visible_photo_indices(viewport, 200.0);
        assert!(!bottom_visible.is_empty());
        assert_ne!(top_visible[0], bottom_visible[0]);
    }
}
