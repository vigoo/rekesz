//! Directory tree visibility, header/breadcrumb titles, recursive image scans,
//! and photo display formatting helpers.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use crate::{
    discovery::{
        self, DirectoryModel, DirectoryScanPriority, DirectoryScanner, NodeId, RawJpegPreference,
    },
    metadata::{self, MetadataLoader},
    scheduler::TaskPriority,
};

use super::grid::{ImageSelection, ImageViewState};

pub const HIDDEN_NODE: NodeId = NodeId(usize::MAX);

pub enum MainView {
    Image(ImageViewState),
    Dir(PathBuf, ImageSelection),
}

/// One breadcrumb segment of the header path; clicking it selects the node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeaderCrumb {
    pub label: String,
    pub node: NodeId,
}

/// What the header row shows for the current main view.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeaderTitle {
    Image {
        filename: String,
    },
    Dir {
        crumbs: Vec<HeaderCrumb>,
        photos: usize,
        selected: usize,
        full_path: PathBuf,
    },
    Person {
        person_id: i64,
        name: String,
        photos: usize,
        selected: usize,
    },
}

#[derive(Clone, Debug)]
pub enum VirtualGrid {
    Person {
        person_id: i64,
        name: String,
        status: VirtualGridStatus,
    },
}

#[derive(Clone, Debug)]
pub enum VirtualGridStatus {
    Loading,
    Loaded(RecursiveImages),
    Error(Arc<str>),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DirectoryViewMode {
    #[default]
    Grid,
    Map,
    People,
    Stories,
    Develop,
    Import,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisibleRow {
    pub node: NodeId,
    pub depth: usize,
}

pub struct RecursiveGridState {
    pub root: NodeId,
    pub status: RecursiveGridStatus,
    pub cancelled: Arc<AtomicBool>,
}

pub enum RecursiveGridStatus {
    Loading,
    Loaded(RecursiveImages),
    Error(Arc<str>),
}

#[derive(Clone, Debug)]
pub struct RecursiveImages {
    pub paths: Vec<PathBuf>,
    pub coordinates: HashMap<PathBuf, metadata::GeoCoordinate>,
    pub capture_times: HashMap<PathBuf, SystemTime>,
    pub companions: HashMap<PathBuf, PathBuf>,
    pub metadata_complete: bool,
    pub pending_capture_order: Option<Vec<PathBuf>>,
}

#[derive(Clone, Debug)]
pub struct PathContextMenu {
    pub path: Option<PathBuf>,
    pub position: (f32, f32),
    pub export_paths: Vec<PathBuf>,
    pub export_scope: String,
    pub export_label: String,
    pub directory: Option<NodeId>,
}

/// Framework-agnostic data payload for main-grid thumbnail hover tooltips.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThumbnailTooltipData {
    pub filename: String,
    pub resolution: Option<String>,
    pub capture_time: Option<String>,
    pub format: Option<String>,
    pub developed: bool,
}

pub fn visible_rows(
    model: &DirectoryModel,
    expanded: &HashSet<NodeId>,
    hidden_subtrees: &HashSet<PathBuf>,
    hidden_expanded: bool,
) -> Vec<VisibleRow> {
    fn append(
        model: &DirectoryModel,
        expanded: &HashSet<NodeId>,
        node: NodeId,
        depth: usize,
        rows: &mut Vec<VisibleRow>,
    ) {
        rows.push(VisibleRow { node, depth });
        if let Some(contents) = expanded
            .contains(&node)
            .then(|| model.loaded(node))
            .flatten()
        {
            for child in &contents.children {
                append(model, expanded, *child, depth + 1, rows);
            }
        }
    }

    let mut rows = Vec::new();
    fn append_visible(
        model: &DirectoryModel,
        expanded: &HashSet<NodeId>,
        hidden_subtrees: &HashSet<PathBuf>,
        node: NodeId,
        depth: usize,
        rows: &mut Vec<VisibleRow>,
    ) {
        if node != model.root()
            && hidden_subtrees
                .iter()
                .any(|hidden| model.node(node).path.starts_with(hidden))
        {
            return;
        }
        rows.push(VisibleRow { node, depth });
        if let Some(contents) = expanded
            .contains(&node)
            .then(|| model.loaded(node))
            .flatten()
        {
            for child in &contents.children {
                append_visible(model, expanded, hidden_subtrees, *child, depth + 1, rows);
            }
        }
    }
    append_visible(model, expanded, hidden_subtrees, model.root(), 0, &mut rows);
    if !hidden_subtrees.is_empty() {
        rows.push(VisibleRow {
            node: HIDDEN_NODE,
            depth: 0,
        });
        if hidden_expanded {
            let mut hidden = hidden_subtrees.iter().collect::<Vec<_>>();
            hidden.sort();
            for path in hidden {
                if let Some(node) = model.node_id(path) {
                    append(model, expanded, node, 1, &mut rows);
                }
            }
        }
    }
    rows
}

/// Walks `root` recursively at interactive priority and resolves only
/// already-cached ordering metadata so the grid can display thumbnails
/// immediately. Uncached paths are returned for non-blocking background
/// enrichment.
pub fn collect_recursive_images_cached(
    scanner: &DirectoryScanner,
    metadata_loader: &MetadataLoader,
    root: PathBuf,
    pair_preference: RawJpegPreference,
    hidden_subtrees: &HashSet<PathBuf>,
    cancelled: Arc<AtomicBool>,
) -> Result<(RecursiveImages, Vec<PathBuf>), std::io::Error> {
    let mut pending = vec![root.clone()];
    let mut visited = HashSet::new();
    let mut images = Vec::new();
    let mut companions: HashMap<PathBuf, PathBuf> = HashMap::new();
    while let Some(directory) = pending.pop() {
        if cancelled.load(Ordering::Acquire) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "recursive scan cancelled",
            ));
        }
        if !visited.insert(directory.clone())
            || hidden_subtrees
                .iter()
                .any(|hidden| directory.starts_with(hidden))
        {
            continue;
        }
        let scan = match scanner.scan_cancellable(
            &directory,
            pair_preference,
            DirectoryScanPriority::Interactive,
            &cancelled,
        ) {
            Ok(scan) => scan,
            Err(error)
                if directory != root
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
                    ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        images.extend(scan.images);
        companions.extend(scan.companions);
        pending.extend(scan.directories);
    }
    let (mut metadata, missing) = metadata_loader.load_cached_directory_with_priority(
        images,
        Arc::clone(&cancelled),
        TaskPriority::Interactive,
    );
    if cancelled.load(Ordering::Acquire) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "recursive scan cancelled",
        ));
    }
    discovery::sort_metadata(&mut metadata);
    let coordinates = metadata
        .iter()
        .filter_map(|entry| {
            entry
                .coordinate
                .map(|coordinate| (entry.path.clone(), coordinate))
        })
        .collect();
    let capture_times = metadata
        .iter()
        .filter_map(|entry| {
            entry
                .capture_time
                .or(entry.fallback_time)
                .map(|time| (entry.path.clone(), time))
        })
        .collect();
    Ok((
        RecursiveImages {
            paths: metadata.into_iter().map(|entry| entry.path).collect(),
            coordinates,
            capture_times,
            companions,
            metadata_complete: missing.is_empty(),
            pending_capture_order: None,
        },
        missing,
    ))
}

pub fn collect_recursive_images(
    scanner: &DirectoryScanner,
    metadata_loader: &MetadataLoader,
    root: PathBuf,
    pair_preference: RawJpegPreference,
    hidden_subtrees: &HashSet<PathBuf>,
    cancelled: Arc<AtomicBool>,
) -> Result<RecursiveImages, std::io::Error> {
    let (images, _) = collect_recursive_images_cached(
        scanner,
        metadata_loader,
        root,
        pair_preference,
        hidden_subtrees,
        cancelled,
    )?;
    Ok(images)
}

/// Merges newly loaded ordering metadata into `rec`, recomputes the full
/// capture-time order across `rec.paths`, and populates
/// `rec.pending_capture_order` whenever it differs from the current order.
/// Returns `true` if a pending capture-time reorder is now available.
pub fn apply_recursive_metadata_enrichment(
    rec: &mut RecursiveImages,
    enriched: &[metadata::ImageOrderingMetadata],
) -> bool {
    for entry in enriched {
        if let Some(coordinate) = entry.coordinate {
            rec.coordinates.insert(entry.path.clone(), coordinate);
        }
        if let Some(time) = entry.capture_time.or(entry.fallback_time) {
            rec.capture_times.insert(entry.path.clone(), time);
        }
    }
    let mut ordering: Vec<metadata::ImageOrderingMetadata> = rec
        .paths
        .iter()
        .map(|path| metadata::ImageOrderingMetadata {
            path: path.clone(),
            capture_time: rec.capture_times.get(path).copied(),
            fallback_time: None,
            coordinate: rec.coordinates.get(path).copied(),
        })
        .collect();
    discovery::sort_metadata(&mut ordering);
    let ordered_paths: Vec<PathBuf> = ordering.into_iter().map(|entry| entry.path).collect();
    rec.pending_capture_order = (ordered_paths != rec.paths).then_some(ordered_paths);
    rec.metadata_complete = true;
    rec.pending_capture_order.is_some()
}

/// Applies `rec.pending_capture_order` in place when available.
pub fn apply_recursive_capture_order(rec: &mut RecursiveImages) -> bool {
    let Some(order) = rec.pending_capture_order.take() else {
        return false;
    };
    rec.paths = order;
    true
}

pub fn path_display_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn format_tooltip_resolution(dimensions: (u32, u32)) -> String {
    let megapixels = f64::from(dimensions.0) * f64::from(dimensions.1) / 1_000_000.0;
    format!("{} × {} ({:.1} MP)", dimensions.0, dimensions.1, megapixels)
}

pub fn format_tooltip_capture_time(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

pub fn format_tooltip_format(path: &Path) -> Option<String> {
    let extension = path.extension()?.to_str()?;
    (!extension.is_empty()).then(|| extension.to_uppercase())
}

pub fn photo_count_label(count: usize) -> String {
    if count == 1 {
        "1 photo".to_owned()
    } else {
        format!("{count} photos")
    }
}

/// Formats a byte count in binary MiB/GiB units for dialogs, status bars, and
/// import capacity summaries.
pub fn format_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

pub fn export_dialog_directory<'a>(
    last_export_directory: Option<&'a Path>,
    source: &'a Path,
) -> &'a Path {
    last_export_directory
        .or_else(|| source.parent())
        .unwrap_or_else(|| Path::new("."))
}
