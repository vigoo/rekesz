//! UI-framework-agnostic state machines for the Photo Stories index and
//! Story Studio editor.

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

use crate::stories::{
    ExternalVideoProvider, MapMode, MapStop, PhotoGroupItem, PhotoGroupLayout, RouteProfile,
    SiteConfig, Story, StoryBlock, StoryMediaRef, StorySource, StoryStatus, StorySummary,
    StoryTheme, VideoSource, new_stable_id, slugify_title,
};

const MAX_UNDO_DEPTH: usize = 64;

/// Active view layout inside the Story Studio.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StudioViewMode {
    Edit,
    #[default]
    Split,
    Preview,
}

impl StudioViewMode {
    pub const ALL: [Self; 3] = [Self::Edit, Self::Split, Self::Preview];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Edit => "Edit",
            Self::Split => "Split",
            Self::Preview => "Preview",
        }
    }
}

/// Preview viewport width preset inside the embedded WebView.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PreviewViewport {
    #[default]
    Desktop,
    Mobile,
}

impl PreviewViewport {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Mobile => "Mobile (390px)",
        }
    }
}

/// Interactive command sent from the live preview page back to the Studio editor.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PreviewAction {
    SelectBlock {
        block_id: String,
    },
    ToggleFullRow {
        block_id: String,
        item_index: usize,
    },
    MovePhoto {
        block_id: String,
        from_index: usize,
        to_index: usize,
    },
    RemovePhoto {
        block_id: String,
        item_index: usize,
    },
}

/// State of the Stories Index surface.
#[derive(Clone, Debug, Default)]
pub struct StoriesIndexState {
    pub summaries: Vec<StorySummary>,
    pub site_config: SiteConfig,
    pub filter_query: String,
    pub selected_story_id: Option<i64>,
    pub build_in_progress: bool,
    pub build_progress_label: Option<String>,
    pub status_banner: Option<String>,
}

impl StoriesIndexState {
    pub fn filtered_summaries(&self) -> Vec<&StorySummary> {
        let q = self.filter_query.trim().to_lowercase();
        if q.is_empty() {
            return self.summaries.iter().collect();
        }
        self.summaries
            .iter()
            .filter(|s| {
                s.title.to_lowercase().contains(&q)
                    || s.subtitle.to_lowercase().contains(&q)
                    || s.slug.to_lowercase().contains(&q)
                    || s.location_label
                        .as_deref()
                        .is_some_and(|l| l.to_lowercase().contains(&q))
            })
            .collect()
    }
}

/// State machine for editing a single [`Story`] inside Story Studio.
#[derive(Clone, Debug)]
pub struct StoryStudioState {
    pub story: Story,
    pub dirty: bool,
    /// When `true` (e.g. screenshot tour read-only preview), Studio never writes
    /// back to `catalog.sqlite3`.
    pub transient: bool,
    pub revision: u64,
    pub view_mode: StudioViewMode,
    pub viewport: PreviewViewport,
    pub selected_block_id: Option<String>,
    pub selected_photo_index: Option<usize>,
    pub picker_open: bool,
    pub picker_unused_only: bool,
    pub picker_active_dir: Option<PathBuf>,
    pub picker_active_selection: Option<String>,
    undo_stack: VecDeque<Story>,
    redo_stack: VecDeque<Story>,
}

/// Bundled story metadata fields updated from Story Details.
#[derive(Clone, Debug)]
pub struct StoryMetadataUpdate {
    pub title: String,
    pub slug: String,
    pub subtitle: String,
    pub published_at: Option<String>,
    pub status: StoryStatus,
    pub theme: Option<StoryTheme>,
    pub location_label: Option<String>,
}

impl StoryStudioState {
    pub fn open(story: Story) -> Self {
        let initial_block = story.blocks.first().map(|b| b.id().to_owned());
        let initial_dir = story.sources.first().map(|s| s.directory.clone());
        let initial_sel = story
            .sources
            .first()
            .and_then(|s| s.default_selection_name.clone());
        Self {
            story,
            dirty: false,
            transient: false,
            revision: 1,
            view_mode: StudioViewMode::Split,
            viewport: PreviewViewport::Desktop,
            selected_block_id: initial_block,
            selected_photo_index: None,
            picker_open: true,
            picker_unused_only: false,
            picker_active_dir: initial_dir,
            picker_active_selection: initial_sel,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO_DEPTH {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(self.story.clone());
        self.redo_stack.clear();
    }

    fn mark_mutated(&mut self) {
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop_back() else {
            return false;
        };
        self.redo_stack.push_back(self.story.clone());
        self.story = prev;
        self.reconcile_selection();
        self.mark_mutated();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop_back() else {
            return false;
        };
        self.undo_stack.push_back(self.story.clone());
        self.story = next;
        self.reconcile_selection();
        self.mark_mutated();
        true
    }

    fn reconcile_selection(&mut self) {
        if let Some(ref sel_id) = self.selected_block_id {
            if let Some(block) = self.story.blocks.iter().find(|b| b.id() == sel_id) {
                if let StoryBlock::PhotoGroup { items, .. } = block {
                    if let Some(idx) = self.selected_photo_index
                        && idx >= items.len()
                    {
                        self.selected_photo_index = items.len().checked_sub(1);
                    }
                } else {
                    self.selected_photo_index = None;
                }
            } else {
                self.selected_block_id = self.story.blocks.first().map(|b| b.id().to_owned());
                self.selected_photo_index = None;
            }
        } else {
            self.selected_block_id = self.story.blocks.first().map(|b| b.id().to_owned());
            self.selected_photo_index = None;
        }
    }

    pub fn selected_block_index(&self) -> Option<usize> {
        let id = self.selected_block_id.as_deref()?;
        self.story.blocks.iter().position(|b| b.id() == id)
    }

    pub fn selected_block(&self) -> Option<&StoryBlock> {
        let idx = self.selected_block_index()?;
        self.story.blocks.get(idx)
    }

    pub fn used_asset_ids(&self) -> HashSet<i64> {
        self.story.referenced_asset_id_set()
    }

    // ─── Story Metadata Mutations ────────────────────────────────────────────

    pub fn update_metadata(&mut self, update: StoryMetadataUpdate) {
        self.push_undo();
        self.story.title = update.title;
        self.story.slug = update.slug;
        self.story.subtitle = update.subtitle;
        self.story.published_at = update.published_at;
        self.story.status = update.status;
        self.story.theme = update.theme;
        self.story.location_label = update.location_label;
        self.mark_mutated();
    }

    pub fn set_title_and_auto_slug(&mut self, title: String, taken_slugs: &HashSet<String>) {
        self.push_undo();
        let was_auto = self.story.slug == slugify_title(&self.story.title);
        self.story.title = title;
        if was_auto && self.story.status == StoryStatus::Draft {
            self.story.slug = crate::stories::unique_slug(&self.story.title, taken_slugs);
        }
        self.mark_mutated();
    }

    pub fn set_theme(&mut self, theme: Option<StoryTheme>) {
        if self.story.theme == theme {
            return;
        }
        self.push_undo();
        self.story.theme = theme;
        self.mark_mutated();
    }

    pub fn set_status(&mut self, status: StoryStatus) {
        if self.story.status == status {
            return;
        }
        self.push_undo();
        self.story.status = status;
        self.mark_mutated();
    }

    pub fn set_cover_asset(&mut self, asset_id: Option<i64>) {
        if self.story.cover_asset_id == asset_id {
            return;
        }
        self.push_undo();
        self.story.cover_asset_id = asset_id;
        self.mark_mutated();
    }

    // ─── Block Mutations ─────────────────────────────────────────────────────

    /// Inserts `block` right after the currently selected block (or at the end).
    pub fn insert_block_after_selected(&mut self, block: StoryBlock) -> String {
        let new_id = block.id().to_owned();
        let pos = self
            .selected_block_index()
            .map(|i| i + 1)
            .unwrap_or(self.story.blocks.len());
        self.push_undo();
        self.story.blocks.insert(pos, block);
        self.selected_block_id = Some(new_id.clone());
        self.selected_photo_index = None;
        self.mark_mutated();
        new_id
    }

    pub fn insert_block_at(&mut self, index: usize, block: StoryBlock) -> String {
        let new_id = block.id().to_owned();
        let clamped = index.min(self.story.blocks.len());
        self.push_undo();
        self.story.blocks.insert(clamped, block);
        self.selected_block_id = Some(new_id.clone());
        self.selected_photo_index = None;
        self.mark_mutated();
        new_id
    }

    pub fn delete_block(&mut self, block_id: &str) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        self.push_undo();
        self.story.blocks.remove(idx);
        self.selected_block_id = self
            .story
            .blocks
            .get(idx)
            .or_else(|| idx.checked_sub(1).and_then(|p| self.story.blocks.get(p)))
            .map(|b| b.id().to_owned());
        self.selected_photo_index = None;
        self.mark_mutated();
        true
    }

    pub fn move_block(&mut self, block_id: &str, delta: isize) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let target = idx as isize + delta;
        if target < 0 || (target as usize) >= self.story.blocks.len() || target as usize == idx {
            return false;
        }
        self.push_undo();
        let block = self.story.blocks.remove(idx);
        self.story.blocks.insert(target as usize, block);
        self.mark_mutated();
        true
    }

    /// Moves `block_id` to insertion position `target_index` (in the pre-removal
    /// coordinate space `0..=blocks.len()`, matching drag-and-drop drop gaps).
    pub fn move_block_to_index(&mut self, block_id: &str, target_index: usize) -> bool {
        let Some(from_idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let clamped = target_index.min(self.story.blocks.len());
        let insert_idx = if clamped > from_idx {
            clamped.saturating_sub(1)
        } else {
            clamped
        };
        if insert_idx == from_idx {
            return false;
        }
        self.push_undo();
        let block = self.story.blocks.remove(from_idx);
        self.story.blocks.insert(insert_idx, block);
        self.selected_block_id = Some(block_id.to_owned());
        self.mark_mutated();
        true
    }

    /// Reorders non-`full_row` photos inside `block_id` to eliminate uneven
    /// row heights and orientation mismatches while keeping `full_row` photos
    /// anchored in place.
    pub fn balance_photo_group(
        &mut self,
        block_id: &str,
        asset_dimensions: &std::collections::HashMap<i64, (u32, u32)>,
    ) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let new_order = match &self.story.blocks[idx] {
            StoryBlock::PhotoGroup { items, .. } if items.len() > 2 => {
                let inputs: Vec<crate::stories::layout::LayoutPhotoInput> = items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let (w, h) = match &item.media {
                            StoryMediaRef::LibraryAsset { asset_id } => asset_dimensions
                                .get(asset_id)
                                .copied()
                                .unwrap_or((1500, 1000)),
                            StoryMediaRef::StoryFile { .. } => (1500, 1000),
                        };
                        crate::stories::layout::LayoutPhotoInput {
                            index: i,
                            width: w,
                            height: h,
                            full_row: item.full_row,
                        }
                    })
                    .collect();
                crate::stories::layout::balance_photo_group_order(
                    &inputs,
                    &crate::stories::layout::JustifiedOptions::default(),
                )
            }
            _ => return false,
        };
        if new_order.iter().enumerate().all(|(pos, &orig)| pos == orig) {
            return false;
        }
        self.push_undo();
        if let StoryBlock::PhotoGroup { items, .. } = &mut self.story.blocks[idx] {
            let old = std::mem::take(items);
            *items = new_order.into_iter().map(|i| old[i].clone()).collect();
            self.selected_photo_index = None;
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn update_heading_or_text(&mut self, block_id: &str, value: String) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let unchanged = match &self.story.blocks[idx] {
            StoryBlock::Heading { text, .. } => *text == value,
            StoryBlock::Text { markdown, .. } => *markdown == value,
            _ => return false,
        };
        if unchanged {
            return false;
        }
        self.push_undo();
        match &mut self.story.blocks[idx] {
            StoryBlock::Heading { text, .. } => *text = value,
            StoryBlock::Text { markdown, .. } => *markdown = value,
            _ => {}
        }
        self.mark_mutated();
        true
    }

    // ─── PhotoGroup Mutations ────────────────────────────────────────────────

    pub fn set_photo_group_layout(&mut self, block_id: &str, layout: PhotoGroupLayout) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        match &self.story.blocks[idx] {
            StoryBlock::PhotoGroup {
                layout: current, ..
            } if *current != layout => {}
            _ => return false,
        }
        self.push_undo();
        if let StoryBlock::PhotoGroup {
            layout: current, ..
        } = &mut self.story.blocks[idx]
        {
            *current = layout;
            self.mark_mutated();
            return true;
        }
        false
    }

    /// Adds library asset IDs into `block_id` (or creates a new `PhotoGroup` if
    /// `block_id` is `None` or not a `PhotoGroup`), setting the first photo as
    /// story cover if the story has no cover yet.
    pub fn add_assets_to_photo_group(
        &mut self,
        target_block_id: Option<&str>,
        asset_ids: &[i64],
    ) -> Option<String> {
        if asset_ids.is_empty() {
            return None;
        }
        self.push_undo();
        if self.story.cover_asset_id.is_none() {
            self.story.cover_asset_id = Some(asset_ids[0]);
        }
        let target_idx = target_block_id.and_then(|id| {
            self.story
                .blocks
                .iter()
                .position(|b| b.id() == id && matches!(b, StoryBlock::PhotoGroup { .. }))
        });
        let block_id = if let Some(idx) = target_idx {
            if let StoryBlock::PhotoGroup { id, items, .. } = &mut self.story.blocks[idx] {
                for &asset_id in asset_ids {
                    items.push(PhotoGroupItem {
                        media: StoryMediaRef::LibraryAsset { asset_id },
                        full_row: false,
                        caption: None,
                        alt: None,
                    });
                }
                id.clone()
            } else {
                unreachable!()
            }
        } else {
            let items = asset_ids
                .iter()
                .map(|&asset_id| PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id },
                    full_row: false,
                    caption: None,
                    alt: None,
                })
                .collect();
            let block = StoryBlock::new_photo_group(PhotoGroupLayout::Justified, items);
            let id = block.id().to_owned();
            let pos = self
                .selected_block_index()
                .map(|i| i + 1)
                .unwrap_or(self.story.blocks.len());
            self.story.blocks.insert(pos, block);
            id
        };
        self.selected_block_id = Some(block_id.clone());
        self.mark_mutated();
        Some(block_id)
    }

    /// Rewrites `story.sources`, `undo_stack`/`redo_stack` source paths, and
    /// `picker_active_dir` in-place after an album move/rename so an open
    /// Studio never saves stale directories.
    pub fn relocate_paths(&mut self, moved: &[(PathBuf, PathBuf)]) -> bool {
        fn rewrite_sources(sources: &mut Vec<StorySource>, moved: &[(PathBuf, PathBuf)]) -> bool {
            let mut changed = false;
            for src in sources.iter_mut() {
                let new_dir = crate::controller::relocated_by(&src.directory, moved);
                if new_dir != src.directory {
                    src.directory = new_dir;
                    changed = true;
                }
            }
            if changed {
                let mut seen = HashSet::new();
                sources.retain(|s| seen.insert(s.directory.clone()));
            }
            changed
        }

        let mut changed = rewrite_sources(&mut self.story.sources, moved);
        for snap in &mut self.undo_stack {
            if rewrite_sources(&mut snap.sources, moved) {
                changed = true;
            }
        }
        for snap in &mut self.redo_stack {
            if rewrite_sources(&mut snap.sources, moved) {
                changed = true;
            }
        }
        if let Some(dir) = &mut self.picker_active_dir {
            let new_dir = crate::controller::relocated_by(dir, moved);
            if new_dir != *dir {
                *dir = new_dir;
                changed = true;
            }
        }
        changed
    }

    pub fn toggle_photo_full_row(&mut self, block_id: &str, item_index: usize) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let valid = matches!(
            &self.story.blocks[idx],
            StoryBlock::PhotoGroup { items, .. } if item_index < items.len()
        );
        if !valid {
            return false;
        }
        self.push_undo();
        if let StoryBlock::PhotoGroup { items, .. } = &mut self.story.blocks[idx] {
            items[item_index].full_row = !items[item_index].full_row;
            self.selected_block_id = Some(block_id.to_owned());
            self.selected_photo_index = Some(item_index);
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn set_photo_caption(
        &mut self,
        block_id: &str,
        item_index: usize,
        caption: Option<String>,
    ) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let normalized = caption.filter(|s| !s.trim().is_empty());
        let valid = matches!(
            &self.story.blocks[idx],
            StoryBlock::PhotoGroup { items, .. }
                if item_index < items.len() && items[item_index].caption != normalized
        );
        if !valid {
            return false;
        }
        self.push_undo();
        if let StoryBlock::PhotoGroup { items, .. } = &mut self.story.blocks[idx] {
            items[item_index].caption = normalized;
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn remove_photo_from_group(&mut self, block_id: &str, item_index: usize) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let valid = matches!(
            &self.story.blocks[idx],
            StoryBlock::PhotoGroup { items, .. } if item_index < items.len()
        );
        if !valid {
            return false;
        }
        self.push_undo();
        if let StoryBlock::PhotoGroup { items, .. } = &mut self.story.blocks[idx] {
            items.remove(item_index);
            self.selected_block_id = Some(block_id.to_owned());
            if items.is_empty() {
                self.selected_photo_index = None;
            } else {
                self.selected_photo_index = Some(item_index.min(items.len() - 1));
            }
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn reorder_photo_in_group(
        &mut self,
        block_id: &str,
        from_index: usize,
        to_index: usize,
    ) -> bool {
        if from_index == to_index {
            return false;
        }
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let valid = matches!(
            &self.story.blocks[idx],
            StoryBlock::PhotoGroup { items, .. }
                if from_index < items.len() && to_index < items.len()
        );
        if !valid {
            return false;
        }
        self.push_undo();
        if let StoryBlock::PhotoGroup { items, .. } = &mut self.story.blocks[idx] {
            let item = items.remove(from_index);
            items.insert(to_index, item);
            self.selected_block_id = Some(block_id.to_owned());
            self.selected_photo_index = Some(to_index);
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn move_photo_between_groups(
        &mut self,
        from_block_id: &str,
        from_index: usize,
        to_block_id: &str,
        to_index: Option<usize>,
    ) -> bool {
        if from_block_id == to_block_id {
            if let Some(target) = to_index {
                return self.reorder_photo_in_group(from_block_id, from_index, target);
            }
            return false;
        }
        let Some(src_idx) = self
            .story
            .blocks
            .iter()
            .position(|b| b.id() == from_block_id)
        else {
            return false;
        };
        let Some(dst_idx) = self.story.blocks.iter().position(|b| b.id() == to_block_id) else {
            return false;
        };
        let src_ok = matches!(
            &self.story.blocks[src_idx],
            StoryBlock::PhotoGroup { items, .. } if from_index < items.len()
        );
        let dst_ok = matches!(&self.story.blocks[dst_idx], StoryBlock::PhotoGroup { .. });
        if !src_ok || !dst_ok {
            return false;
        }
        self.push_undo();
        let moved = if let StoryBlock::PhotoGroup { items, .. } = &mut self.story.blocks[src_idx] {
            items.remove(from_index)
        } else {
            unreachable!()
        };
        if let StoryBlock::PhotoGroup { items, .. } = &mut self.story.blocks[dst_idx] {
            let insert_at = to_index.unwrap_or(items.len()).min(items.len());
            items.insert(insert_at, moved);
            self.selected_block_id = Some(to_block_id.to_owned());
            self.selected_photo_index = Some(insert_at);
        }
        self.mark_mutated();
        true
    }

    /// Splits a `PhotoGroup` at `split_index` (`1..items.len()`) into two
    /// consecutive `PhotoGroup` blocks preserving layout and `full_row` flags.
    pub fn split_photo_group_at(&mut self, block_id: &str, split_index: usize) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let valid = matches!(
            &self.story.blocks[idx],
            StoryBlock::PhotoGroup { items, .. } if split_index > 0 && split_index < items.len()
        );
        if !valid {
            return false;
        }
        self.push_undo();
        let (layout, tail) =
            if let StoryBlock::PhotoGroup { layout, items, .. } = &mut self.story.blocks[idx] {
                (*layout, items.split_off(split_index))
            } else {
                unreachable!()
            };
        let new_block = StoryBlock::new_photo_group(layout, tail);
        let new_id = new_block.id().to_owned();
        self.story.blocks.insert(idx + 1, new_block);
        self.selected_block_id = Some(new_id);
        self.selected_photo_index = Some(0);
        self.mark_mutated();
        true
    }

    // ─── Map & Video Mutations ───────────────────────────────────────────────

    pub fn update_map_stops(
        &mut self,
        block_id: &str,
        mut stops: Vec<MapStop>,
        profile: RouteProfile,
    ) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        match &self.story.blocks[idx] {
            StoryBlock::Map {
                mode:
                    MapMode::RoadRoute {
                        stops: existing_stops,
                        profile: existing_profile,
                    },
                ..
            } => {
                for stop in &mut stops {
                    if stop.lat.is_none()
                        && stop.lon.is_none()
                        && let Some(prev) = existing_stops.iter().find(|s| {
                            s.label.eq_ignore_ascii_case(&stop.label)
                                && s.lat.is_some()
                                && s.lon.is_some()
                        })
                    {
                        stop.lat = prev.lat;
                        stop.lon = prev.lon;
                    }
                }
                let unchanged = *existing_profile == profile
                    && existing_stops.len() == stops.len()
                    && existing_stops.iter().zip(stops.iter()).all(|(a, b)| {
                        a.label == b.label
                            && a.lat.map(f64::to_bits) == b.lat.map(f64::to_bits)
                            && a.lon.map(f64::to_bits) == b.lon.map(f64::to_bits)
                    });
                if unchanged {
                    return false;
                }
                self.push_undo();
                if let StoryBlock::Map {
                    mode,
                    cached_route,
                    bounds,
                    ..
                } = &mut self.story.blocks[idx]
                {
                    *mode = MapMode::RoadRoute { stops, profile };
                    *cached_route = None;
                    *bounds = None;
                    self.mark_mutated();
                    return true;
                }
                false
            }
            StoryBlock::Map {
                mode:
                    MapMode::AreaPins {
                        center_lat,
                        center_lon,
                        zoom,
                        pins: existing_pins,
                    },
                ..
            } => {
                let (center_lat, center_lon, zoom) = (*center_lat, *center_lon, *zoom);
                for stop in &mut stops {
                    if stop.lat.is_none()
                        && stop.lon.is_none()
                        && let Some(prev) = existing_pins.iter().find(|s| {
                            s.label.eq_ignore_ascii_case(&stop.label)
                                && s.lat.is_some()
                                && s.lon.is_some()
                        })
                    {
                        stop.lat = prev.lat;
                        stop.lon = prev.lon;
                    }
                }
                let unchanged = existing_pins.len() == stops.len()
                    && existing_pins.iter().zip(stops.iter()).all(|(a, b)| {
                        a.label == b.label
                            && a.lat.map(f64::to_bits) == b.lat.map(f64::to_bits)
                            && a.lon.map(f64::to_bits) == b.lon.map(f64::to_bits)
                    });
                if unchanged {
                    return false;
                }
                self.push_undo();
                if let StoryBlock::Map {
                    mode,
                    cached_route,
                    bounds,
                    ..
                } = &mut self.story.blocks[idx]
                {
                    *mode = MapMode::AreaPins {
                        center_lat,
                        center_lon,
                        zoom,
                        pins: stops,
                    };
                    *cached_route = None;
                    *bounds = None;
                    self.mark_mutated();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn set_map_profile(&mut self, block_id: &str, profile: RouteProfile) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let changed = matches!(
            &self.story.blocks[idx],
            StoryBlock::Map {
                mode: MapMode::RoadRoute { profile: p, .. },
                ..
            } if *p != profile
        );
        if !changed {
            return false;
        }
        self.push_undo();
        if let StoryBlock::Map {
            mode: MapMode::RoadRoute { profile: p, .. },
            cached_route,
            bounds,
            ..
        } = &mut self.story.blocks[idx]
        {
            *p = profile;
            *cached_route = None;
            *bounds = None;
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn toggle_map_area_mode(&mut self, block_id: &str) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        if !matches!(&self.story.blocks[idx], StoryBlock::Map { .. }) {
            return false;
        }
        self.push_undo();
        if let StoryBlock::Map {
            mode,
            cached_route,
            bounds,
            ..
        } = &mut self.story.blocks[idx]
        {
            let next_mode = match mode {
                MapMode::RoadRoute { stops, .. } => {
                    let (lat, lon) = stops
                        .iter()
                        .find_map(|s| Some((s.lat?, s.lon?)))
                        .unwrap_or((46.8, 11.4));
                    MapMode::AreaPins {
                        center_lat: lat,
                        center_lon: lon,
                        zoom: 7.0,
                        pins: stops.clone(),
                    }
                }
                MapMode::AreaPins { pins, .. } => MapMode::RoadRoute {
                    stops: pins.clone(),
                    profile: RouteProfile::Driving,
                },
                MapMode::GpxTrack { .. } => MapMode::AreaPins {
                    center_lat: 46.8,
                    center_lon: 11.4,
                    zoom: 7.0,
                    pins: Vec::new(),
                },
            };
            *mode = next_mode;
            *cached_route = None;
            *bounds = None;
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn set_map_route_result(
        &mut self,
        block_id: &str,
        stops: Vec<MapStop>,
        route: crate::stories::CachedRoute,
        new_bounds: Option<crate::stories::MapBounds>,
        area_view: Option<(f64, f64, f64)>,
    ) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let mode_matches = matches!(
            (&self.story.blocks[idx], area_view.is_some()),
            (
                StoryBlock::Map {
                    mode: MapMode::RoadRoute { .. },
                    ..
                },
                false,
            ) | (
                StoryBlock::Map {
                    mode: MapMode::AreaPins { .. },
                    ..
                },
                true,
            )
        );
        if !mode_matches {
            return false;
        }
        self.push_undo();
        if let StoryBlock::Map {
            mode,
            cached_route,
            bounds,
            ..
        } = &mut self.story.blocks[idx]
        {
            match mode {
                MapMode::RoadRoute { stops: s, .. } => *s = stops,
                MapMode::AreaPins {
                    center_lat,
                    center_lon,
                    zoom,
                    pins,
                } => {
                    *pins = stops;
                    if let Some((clat, clon, z)) = area_view {
                        *center_lat = clat;
                        *center_lon = clon;
                        *zoom = z;
                    }
                }
                MapMode::GpxTrack { .. } => {}
            }
            *cached_route = Some(route);
            *bounds = new_bounds;
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn set_map_gpx(
        &mut self,
        block_id: &str,
        gpx_relative_path: String,
        label: Option<String>,
        route: crate::stories::CachedRoute,
        new_bounds: Option<crate::stories::MapBounds>,
    ) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        if !matches!(&self.story.blocks[idx], StoryBlock::Map { .. }) {
            return false;
        }
        self.push_undo();
        if let StoryBlock::Map {
            mode,
            cached_route,
            bounds,
            ..
        } = &mut self.story.blocks[idx]
        {
            *mode = MapMode::GpxTrack {
                relative_path: gpx_relative_path,
                label,
            };
            *cached_route = Some(route);
            *bounds = new_bounds;
            self.mark_mutated();
            return true;
        }
        false
    }

    /// Collects library asset IDs from `PhotoGroup` blocks belonging to the
    /// same `Heading` section as `map_block_id` (or all story photos if none).
    pub fn section_photo_asset_ids(&self, map_block_id: &str) -> Vec<i64> {
        let Some(pos) = self
            .story
            .blocks
            .iter()
            .position(|b| b.id() == map_block_id)
        else {
            return Vec::new();
        };
        let start = self.story.blocks[..pos]
            .iter()
            .rposition(|b| matches!(b, StoryBlock::Heading { .. }))
            .unwrap_or(0);
        let end = self.story.blocks[pos + 1..]
            .iter()
            .position(|b| matches!(b, StoryBlock::Heading { .. }))
            .map_or(self.story.blocks.len(), |off| pos + 1 + off);

        let collect_range = |slice: &[StoryBlock]| -> Vec<i64> {
            let mut ids = Vec::new();
            for block in slice {
                if let StoryBlock::PhotoGroup { items, .. } = block {
                    for item in items {
                        if let StoryMediaRef::LibraryAsset { asset_id } = item.media {
                            ids.push(asset_id);
                        }
                    }
                }
            }
            ids
        };

        let section_ids = collect_range(&self.story.blocks[start..end]);
        if section_ids.is_empty() {
            collect_range(&self.story.blocks)
        } else {
            section_ids
        }
    }

    pub fn set_local_video(
        &mut self,
        block_id: &str,
        relative_path: String,
        transcode_for_web: bool,
        aspect_ratio: Option<f32>,
    ) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        if !matches!(&self.story.blocks[idx], StoryBlock::Video { .. }) {
            return false;
        }
        self.push_undo();
        if let StoryBlock::Video {
            source,
            aspect_ratio: ar,
            ..
        } = &mut self.story.blocks[idx]
        {
            *source = VideoSource::Local {
                media: StoryMediaRef::StoryFile { relative_path },
                transcode_for_web,
            };
            *ar = aspect_ratio;
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn set_local_video_transcode(&mut self, block_id: &str, transcode_for_web: bool) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let changed = matches!(
            &self.story.blocks[idx],
            StoryBlock::Video {
                source: VideoSource::Local {
                    transcode_for_web: current,
                    ..
                },
                ..
            } if *current != transcode_for_web
        );
        if !changed {
            return false;
        }
        self.push_undo();
        if let StoryBlock::Video {
            source:
                VideoSource::Local {
                    transcode_for_web: current,
                    ..
                },
            ..
        } = &mut self.story.blocks[idx]
        {
            *current = transcode_for_web;
            self.mark_mutated();
            return true;
        }
        false
    }

    pub fn set_external_video(
        &mut self,
        block_id: &str,
        url: String,
        provider: ExternalVideoProvider,
        video_id: String,
        aspect_ratio: Option<f32>,
    ) -> bool {
        let Some(idx) = self.story.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        if !matches!(&self.story.blocks[idx], StoryBlock::Video { .. }) {
            return false;
        }
        self.push_undo();
        if let StoryBlock::Video {
            source,
            aspect_ratio: ar,
            ..
        } = &mut self.story.blocks[idx]
        {
            *source = VideoSource::External {
                url,
                provider,
                video_id,
            };
            *ar = aspect_ratio;
            self.mark_mutated();
            return true;
        }
        false
    }

    // ─── Multi-Directory Source Pinning ──────────────────────────────────────

    pub fn pin_source_folder(&mut self, directory: PathBuf, default_selection: Option<String>) {
        if let Some(pos) = self
            .story
            .sources
            .iter()
            .position(|s| s.directory == directory)
        {
            if self.story.sources[pos].default_selection_name != default_selection {
                self.push_undo();
                self.story.sources[pos].default_selection_name = default_selection.clone();
                self.mark_mutated();
            }
        } else {
            self.push_undo();
            self.story.sources.push(StorySource {
                directory: directory.clone(),
                default_selection_name: default_selection.clone(),
            });
            self.mark_mutated();
        }
        self.picker_active_dir = Some(directory);
        self.picker_active_selection = default_selection;
    }

    pub fn unpin_source_folder(&mut self, directory: &PathBuf) -> bool {
        let Some(pos) = self
            .story
            .sources
            .iter()
            .position(|s| &s.directory == directory)
        else {
            return false;
        };
        self.push_undo();
        self.story.sources.remove(pos);
        if self.picker_active_dir.as_ref() == Some(directory) {
            self.picker_active_dir = self.story.sources.first().map(|s| s.directory.clone());
            self.picker_active_selection = self
                .story
                .sources
                .first()
                .and_then(|s| s.default_selection_name.clone());
        }
        self.mark_mutated();
        true
    }

    /// Applies an interactive command emitted by the live preview page.
    pub fn apply_preview_action(&mut self, action: PreviewAction) -> bool {
        match action {
            PreviewAction::SelectBlock { block_id } => {
                if self.story.blocks.iter().any(|b| b.id() == block_id) {
                    self.selected_block_id = Some(block_id);
                    self.selected_photo_index = None;
                    true
                } else {
                    false
                }
            }
            PreviewAction::ToggleFullRow {
                block_id,
                item_index,
            } => self.toggle_photo_full_row(&block_id, item_index),
            PreviewAction::MovePhoto {
                block_id,
                from_index,
                to_index,
            } => self.reorder_photo_in_group(&block_id, from_index, to_index),
            PreviewAction::RemovePhoto {
                block_id,
                item_index,
            } => self.remove_photo_from_group(&block_id, item_index),
        }
    }

    /// Creates a new default heading block and selects it.
    pub fn add_default_heading(&mut self) -> String {
        self.insert_block_after_selected(StoryBlock::new_heading("New Section"))
    }

    /// Creates a new empty text block and selects it.
    pub fn add_default_text(&mut self) -> String {
        self.insert_block_after_selected(StoryBlock::new_text(""))
    }

    /// Creates a new empty photo group block and selects it.
    pub fn add_default_photo_group(&mut self) -> String {
        self.insert_block_after_selected(StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            Vec::new(),
        ))
    }

    /// Creates a new road-route map block (stops added via the Studio editor).
    pub fn add_default_map(&mut self) -> String {
        self.insert_block_after_selected(StoryBlock::new_road_map(
            Vec::new(),
            RouteProfile::Driving,
        ))
    }

    /// Creates a new unconfigured video block (attach a local clip or paste a
    /// YouTube/Vimeo URL in Story Studio).
    pub fn add_default_video(&mut self) -> String {
        self.insert_block_after_selected(StoryBlock::Video {
            id: new_stable_id(),
            source: VideoSource::External {
                url: String::new(),
                provider: ExternalVideoProvider::YouTube,
                video_id: String::new(),
            },
            aspect_ratio: Some(16.0 / 9.0),
            poster: None,
            caption: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn studio_mutations_full_row_split_and_undo_redo() {
        let story = Story::new_draft("Alpok");
        let mut studio = StoryStudioState::open(story);

        let g1 = studio
            .add_assets_to_photo_group(None, &[10, 20, 30, 40])
            .unwrap();
        assert_eq!(studio.story.cover_asset_id, Some(10));
        assert_eq!(studio.story.photo_count(), 4);
        assert!(studio.dirty);

        // Toggle full_row via preview action.
        assert!(studio.apply_preview_action(PreviewAction::ToggleFullRow {
            block_id: g1.clone(),
            item_index: 1,
        }));
        match &studio.story.blocks[0] {
            StoryBlock::PhotoGroup { items, .. } => assert!(items[1].full_row),
            _ => panic!("expected PhotoGroup"),
        }

        // Split group into two [10, 20] and [30, 40].
        assert!(studio.split_photo_group_at(&g1, 2));
        assert_eq!(studio.story.blocks.len(), 2);
        let g2 = studio.story.blocks[1].id().to_owned();

        // Move asset 40 from g2 to g1.
        assert!(studio.move_photo_between_groups(&g2, 1, &g1, Some(0)));
        match &studio.story.blocks[0] {
            StoryBlock::PhotoGroup { items, .. } => {
                assert_eq!(items.len(), 3);
                assert_eq!(items[0].media, StoryMediaRef::LibraryAsset { asset_id: 40 });
            }
            _ => panic!("expected PhotoGroup"),
        }

        // Undo restores pre-move state; redo re-applies.
        assert!(studio.undo());
        match &studio.story.blocks[0] {
            StoryBlock::PhotoGroup { items, .. } => assert_eq!(items.len(), 2),
            _ => panic!("expected PhotoGroup"),
        }
        assert!(studio.redo());
        match &studio.story.blocks[0] {
            StoryBlock::PhotoGroup { items, .. } => assert_eq!(items.len(), 3),
            _ => panic!("expected PhotoGroup"),
        }
    }

    #[test]
    fn multi_directory_source_pinning_and_unpinning() {
        let mut studio = StoryStudioState::open(Story::new_draft("Multi-dir"));
        let d1 = PathBuf::from("/lib/2026/camera");
        let d2 = PathBuf::from("/lib/2026/phone");
        studio.pin_source_folder(d1.clone(), Some("Blog picks".to_owned()));
        studio.pin_source_folder(d2.clone(), None);
        assert_eq!(studio.story.sources.len(), 2);
        assert_eq!(studio.picker_active_dir.as_ref(), Some(&d2));

        assert!(studio.unpin_source_folder(&d2));
        assert_eq!(studio.story.sources.len(), 1);
        assert_eq!(studio.picker_active_dir.as_ref(), Some(&d1));
        assert_eq!(
            studio.picker_active_selection.as_deref(),
            Some("Blog picks")
        );
    }

    #[test]
    fn move_block_to_index_and_balance_photo_group_work_with_undo() {
        let mut story = Story::new_draft("DnD & Balance");
        let b0 = StoryBlock::new_heading("H1");
        let b1 = StoryBlock::new_text("Intro");
        let b2 = StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            vec![
                PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id: 1 },
                    full_row: false,
                    caption: None,
                    alt: None,
                },
                PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id: 2 },
                    full_row: false,
                    caption: None,
                    alt: None,
                },
                PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id: 3 },
                    full_row: false,
                    caption: None,
                    alt: None,
                },
                PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id: 4 },
                    full_row: false,
                    caption: None,
                    alt: None,
                },
                PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id: 5 },
                    full_row: false,
                    caption: None,
                    alt: None,
                },
                PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id: 6 },
                    full_row: false,
                    caption: None,
                    alt: None,
                },
            ],
        );
        let id0 = b0.id().to_owned();
        let id1 = b1.id().to_owned();
        let id2 = b2.id().to_owned();
        story.blocks = vec![b0, b1, b2];

        let mut studio = StoryStudioState::open(story);
        // Drag first block past the end -> order becomes [b1, b2, b0].
        assert!(studio.move_block_to_index(&id0, 3));
        assert_eq!(studio.story.blocks[0].id(), id1);
        assert_eq!(studio.story.blocks[1].id(), id2);
        assert_eq!(studio.story.blocks[2].id(), id0);

        // Drag last block back to index 0 -> order becomes [b0, b1, b2].
        assert!(studio.move_block_to_index(&id0, 0));
        assert_eq!(studio.story.blocks[0].id(), id0);

        // Balance interleaved [L, P, L, P, P, P] into clean [L, L] + [P, P, P, P].
        let mut dims = std::collections::HashMap::new();
        dims.insert(1, (1500, 1000));
        dims.insert(2, (1000, 1500));
        dims.insert(3, (1500, 1000));
        dims.insert(4, (1000, 1500));
        dims.insert(5, (1000, 1500));
        dims.insert(6, (1000, 1500));
        assert!(studio.balance_photo_group(&id2, &dims));
        assert!(studio.undo());
    }

    #[test]
    fn filtered_summaries_matches_unicode_and_relocate_paths_updates_undo_stack() {
        let mut idx = StoriesIndexState::default();
        idx.summaries.push(StorySummary {
            id: 1,
            uuid: "u1".to_owned(),
            slug: "eszak-thaifold".to_owned(),
            title: "Észak-Thaiföld".to_owned(),
            subtitle: "Őrség és hegyek".to_owned(),
            location_label: Some("Chiang Mai".to_owned()),
            location_lat: None,
            location_lon: None,
            published_at: None,
            status: StoryStatus::Draft,
            theme: None,
            cover_asset_id: None,
            photo_count: 3,
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
        });
        idx.filter_query = "észak".to_owned();
        assert_eq!(idx.filtered_summaries().len(), 1);
        idx.filter_query = "őrség".to_owned();
        assert_eq!(idx.filtered_summaries().len(), 1);

        let old_dir = PathBuf::from("/lib/OldTrip");
        let new_dir = PathBuf::from("/lib/Archive/OldTrip");
        let mut story = Story::new_draft("Trip");
        story.sources.push(StorySource {
            directory: old_dir.clone(),
            default_selection_name: None,
        });
        let mut studio = StoryStudioState::open(story);
        studio.picker_active_dir = Some(old_dir.clone());
        studio.add_default_heading(); // pushes original story onto undo_stack
        assert!(studio.relocate_paths(&[(old_dir, new_dir.clone())]));
        assert_eq!(studio.story.sources[0].directory, new_dir);
        assert_eq!(studio.picker_active_dir.as_ref(), Some(&new_dir));
        assert!(studio.undo());
        assert_eq!(studio.story.sources[0].directory, new_dir);
    }
}
