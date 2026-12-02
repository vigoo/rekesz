//! Thumbnail grid & single-image viewer pure state machines, selection math,
//! demand scheduling helpers, and scroll velocity/overscan prediction.

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{catalog, discovery::NodeId, rendering::RenderVariant, scheduler::JobPriority};

pub const DEFAULT_THUMBNAIL_WIDTH: u32 = 216;
pub const THUMBNAIL_GAP: f32 = 12.0;
pub const IDLE_PREFETCH_DELAY: Duration = Duration::from_millis(400);
pub const NEAR_OVERSCAN_SETTLE_DELAY: Duration = Duration::from_millis(160);
pub const FAST_SCROLL_FLING_ROWS_PER_SEC: f32 = 25.0;
pub const STEADY_SCROLL_ROWS_PER_SEC: f32 = 4.0;
pub const IDLE_PREFETCH_BATCH: usize = 64;
pub const IMAGE_PREFETCH_COUNT: usize = 4;
pub const IMAGE_WHEEL_THRESHOLD_PX: f32 = 30.0;

/// Whole tiles that fit into `available` width at `thumbnail_width` + gap.
pub fn grid_columns_for(available: f32, thumbnail_width: u32) -> usize {
    ((available + THUMBNAIL_GAP) / (thumbnail_width as f32 + THUMBNAIL_GAP))
        .floor()
        .max(1.0) as usize
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ImageSelection {
    pub indices: BTreeSet<usize>,
    pub anchor: Option<usize>,
    pub focused: Option<usize>,
}

impl ImageSelection {
    pub fn select(&mut self, index: usize, extend: bool, toggle: bool) {
        if extend {
            let anchor = self.anchor.unwrap_or(index);
            self.indices = (anchor.min(index)..=anchor.max(index)).collect();
        } else if toggle {
            if !self.indices.remove(&index) {
                self.indices.insert(index);
            }
            self.anchor = Some(index);
        } else {
            self.indices.clear();
            self.indices.insert(index);
            self.anchor = Some(index);
        }
        self.focused = Some(index);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ZoomLevel {
    FitWindow,
    ActualSize,
}

/// Maps a selection from one listing index space onto another by path;
/// indices whose image is missing from `to` are dropped.
pub fn remap_image_selection_to_paths(
    selection: &ImageSelection,
    from: &[PathBuf],
    to: &[PathBuf],
) -> ImageSelection {
    let index_of: HashMap<&PathBuf, usize> = to
        .iter()
        .enumerate()
        .map(|(index, path)| (path, index))
        .collect();
    ImageSelection {
        indices: selection
            .indices
            .iter()
            .filter_map(|index| {
                from.get(*index)
                    .and_then(|path| index_of.get(path))
                    .copied()
            })
            .collect(),
        anchor: selection
            .anchor
            .and_then(|index| from.get(index))
            .and_then(|path| index_of.get(path))
            .copied(),
        focused: selection
            .focused
            .and_then(|index| from.get(index))
            .and_then(|path| index_of.get(path))
            .copied(),
    }
}

#[derive(Clone, Debug)]
pub struct ImageViewState {
    pub path: PathBuf,
    pub zoom: ZoomLevel,
    pub pan: (f32, f32),
    pub drag_last: Option<(f32, f32)>,
    pub wheel_delta_y: f32,
}

impl ImageViewState {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            zoom: ZoomLevel::FitWindow,
            pan: (0.0, 0.0),
            drag_last: None,
            wheel_delta_y: 0.0,
        }
    }

    pub fn toggle_zoom(&mut self) {
        self.zoom = match self.zoom {
            ZoomLevel::FitWindow => ZoomLevel::ActualSize,
            ZoomLevel::ActualSize => ZoomLevel::FitWindow,
        };
        self.pan = (0.0, 0.0);
        self.drag_last = None;
    }

    pub fn clamped_pan(
        pan: (f32, f32),
        image_dimensions: (u32, u32),
        viewport: (f32, f32),
    ) -> (f32, f32) {
        let max_x = ((image_dimensions.0 as f32 - viewport.0) / 2.0).max(0.0);
        let max_y = ((image_dimensions.1 as f32 - viewport.1) / 2.0).max(0.0);
        (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GridPredictionState {
    pub visible_rows: Range<usize>,
    pub columns: usize,
    pub thumbnail_width: u32,
    pub preview_variant: RenderVariant,
    pub developed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingGridDemand {
    pub node: NodeId,
    pub visible_rows: Range<usize>,
    pub columns: usize,
    pub thumbnail_width: u32,
    pub preview_variant: RenderVariant,
    pub developed: bool,
}

pub fn merge_grid_demand(slot: &mut Option<PendingGridDemand>, next: PendingGridDemand) {
    match slot {
        Some(pending)
            if pending.node == next.node
                && pending.columns == next.columns
                && pending.thumbnail_width == next.thumbnail_width
                && pending.preview_variant == next.preview_variant
                && pending.developed == next.developed
                && pending.visible_rows.start <= next.visible_rows.end
                && next.visible_rows.start <= pending.visible_rows.end =>
        {
            pending.visible_rows.start = pending.visible_rows.start.min(next.visible_rows.start);
            pending.visible_rows.end = pending.visible_rows.end.max(next.visible_rows.end);
        }
        _ => *slot = Some(next),
    }
}

pub fn adjacent_image_index(current: usize, image_count: usize, delta: isize) -> Option<usize> {
    if image_count == 0 {
        return None;
    }
    let target = current
        .saturating_add_signed(delta)
        .min(image_count.saturating_sub(1));
    (target != current).then_some(target)
}

pub fn directional_adjacent_indices(
    current: usize,
    image_count: usize,
    direction: isize,
    count: usize,
) -> Vec<usize> {
    if direction == 0 {
        return initial_adjacent_indices(current, image_count, count);
    }
    let mut indices = Vec::with_capacity(count);
    let mut index = current;
    for _ in 0..count {
        let Some(next) = adjacent_image_index(index, image_count, direction) else {
            break;
        };
        indices.push(next);
        index = next;
    }
    indices
}

/// Bidirectional adjacent order when an image is opened without a known scroll
/// direction (`+1, -1, +2, -2, ...`), capped at `count`.
pub fn initial_adjacent_indices(current: usize, image_count: usize, count: usize) -> Vec<usize> {
    let mut indices = Vec::with_capacity(count);
    for step in 1..=count {
        let mut added = false;
        if let Some(forward) = current.checked_add(step).filter(|&i| i < image_count) {
            indices.push(forward);
            added = true;
            if indices.len() == count {
                break;
            }
        }
        if let Some(backward) = current.checked_sub(step) {
            indices.push(backward);
            added = true;
            if indices.len() == count {
                break;
            }
        }
        if !added {
            break;
        }
    }
    indices
}

/// Pure core of thumbnail companion resolution: the JPEG companion for a paired
/// raw unless the raw renders as Developed (its recipe must stay visible).
pub fn thumbnail_display_path_for(
    path: &Path,
    developed: bool,
    recipes: Option<&HashMap<PathBuf, catalog::RecipeEntry>>,
    companions: &HashMap<PathBuf, PathBuf>,
) -> PathBuf {
    let has_recipe = developed && recipes.is_some_and(|recipes| recipes.contains_key(path));
    if has_recipe {
        return path.to_path_buf();
    }
    companions
        .get(path)
        .cloned()
        .unwrap_or_else(|| path.to_path_buf())
}

pub fn visible_thumbnail_demands(
    images: &[PathBuf],
    row_range: Range<usize>,
    columns: usize,
    width: u32,
) -> Vec<(PathBuf, RenderVariant, JobPriority)> {
    let first = row_range.start.saturating_mul(columns).min(images.len());
    let last = row_range.end.saturating_mul(columns).min(images.len());
    let center = first.saturating_add(last).saturating_div(2);
    let variant = RenderVariant::Thumbnail { width };
    images[first..last]
        .iter()
        .enumerate()
        .map(|(offset, path)| {
            let index = first + offset;
            let distance = index.abs_diff(center).min(i32::MAX as usize) as i32;
            (path.clone(), variant, JobPriority::visible(-distance))
        })
        .collect()
}

/// Updates smoothed grid scroll velocity (in rows/second) from the latest
/// viewport row step. Long pauses decay velocity back to zero; sudden large
/// jumps register immediately as a fast fling.
pub fn update_scroll_velocity(previous_velocity: f32, row_delta: usize, dt: Duration) -> f32 {
    if row_delta == 0 {
        return previous_velocity;
    }
    if dt >= Duration::from_millis(500) {
        return 0.0;
    }
    let instant = row_delta as f32 / dt.as_secs_f32().max(0.016);
    if row_delta >= 8 && dt < Duration::from_millis(200) {
        return instant.max(FAST_SCROLL_FLING_ROWS_PER_SEC);
    }
    0.6 * instant + 0.4 * previous_velocity
}

/// Returns `(rows_before, rows_after)` for `NEAR_GRID_SCOPE` overscan given
/// the smoothed scroll velocity and direction.
pub fn overscan_rows_for_velocity(rows_per_sec: f32, scroll_direction: i8) -> (usize, usize) {
    if rows_per_sec >= FAST_SCROLL_FLING_ROWS_PER_SEC {
        return (0, 0);
    }
    let ahead = if rows_per_sec >= STEADY_SCROLL_ROWS_PER_SEC {
        5
    } else {
        3
    };
    if scroll_direction < 0 {
        (ahead, 1)
    } else {
        (1, ahead)
    }
}

/// Maximum number of idle-prefetched thumbnails near the viewport that may be
/// inserted into the in-memory texture LRU; items beyond this horizon warm the
/// persistent disk cache only so recently viewed thumbnails stay in RAM.
pub fn idle_prefetch_memory_horizon(thumbnail_cache_capacity: usize) -> usize {
    (thumbnail_cache_capacity / 2).max(16)
}

pub fn speculative_indices(
    image_count: usize,
    visible: Range<usize>,
    direction: i8,
    batch: usize,
    batch_size: usize,
) -> Vec<usize> {
    let before_len = visible.start.min(image_count);
    let after_start = visible.end.min(image_count);
    let after_len = image_count.saturating_sub(after_start);
    let total = before_len.saturating_add(after_len);
    let start = batch.saturating_mul(batch_size).min(total);
    let end = start.saturating_add(batch_size).min(total);
    (start..end)
        .map(|position| {
            if direction < 0 {
                if position < before_len {
                    before_len - 1 - position
                } else {
                    after_start + position - before_len
                }
            } else if position < after_len {
                after_start + position
            } else {
                before_len - 1 - (position - after_len)
            }
        })
        .collect()
}
