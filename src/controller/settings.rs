//! Settings dialog & Lightroom import state types and filtering helpers.

use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsNumber {
    ImageCacheSize,
    RenderCacheMiB,
    JobParallelism,
    RawParallelism,
    MapCacheGiB,
    FaceWorkers,
    FaceMemoryMiB,
}

#[derive(Clone, Debug)]
pub enum LightroomImportState {
    Running,
    Succeeded {
        images: u64,
        recipes: u64,
        faces: u64,
    },
    Failed(Arc<str>),
}

#[derive(Clone, Debug)]
pub struct LightroomImportDialog {
    pub path: PathBuf,
    pub state: LightroomImportState,
}

pub const SETTINGS_CATEGORIES: &[(&str, &str)] = &[
    ("library", "Library"),
    ("performance", "Performance"),
    ("faces", "Faces"),
    ("map", "Map"),
    ("import", "Import"),
];

pub fn settings_row_visible(
    active_category: &str,
    search_query: &str,
    row_category: &str,
    row_title: &str,
) -> bool {
    let query = search_query.trim().to_ascii_lowercase();
    if query.is_empty() {
        active_category == row_category
    } else {
        row_title.to_ascii_lowercase().contains(&query)
            || row_category.to_ascii_lowercase().contains(&query)
    }
}

pub fn compute_map_cache_usage(cache_root: &std::path::Path) -> u64 {
    let path = cache_root.join("map/ambient.sqlite3");
    [
        path.clone(),
        path.with_extension("sqlite3-wal"),
        path.with_extension("sqlite3-shm"),
    ]
    .iter()
    .filter_map(|path| std::fs::metadata(path).ok())
    .map(|metadata| metadata.len())
    .sum()
}

pub fn cache_capacity_fraction(usage: u64, capacity: u64) -> f32 {
    if capacity == 0 {
        return 0.0;
    }
    (usage as f64 / capacity as f64).clamp(0.0, 1.0) as f32
}
