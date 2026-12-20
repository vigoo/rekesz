//! Persistent album selection state, naming, and validation helpers.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::{
    catalog::selections::AlbumSelection,
    discovery::{self, RawJpegPreference},
    metadata::{ImageOrderingMetadata, MetadataLoader},
    rendering::RenderVariant,
    scheduler::{ResourceBroker, ResourceKind, TaskPriority},
};

/// Selections visible on the toolbar before the overflow menu takes over.
pub const SELECTIONS_TOOLBAR_LIMIT: usize = 5;
/// Timed save retries after a contended save failed, before giving up until
/// the next user edit.
pub const SELECTIONS_SAVE_MAX_RETRIES: u32 = 3;
/// Left-button press duration on a thumbnail in selection editor mode before
/// the large hold-to-preview overlay opens instead of toggling selection.
pub const HOLD_PREVIEW_DELAY: Duration = Duration::from_millis(250);

/// Returns a cache-friendly quantized `RenderVariant::Preview` sized for the
/// hold-to-preview overlay inside a grid viewport of `(viewport_width,
/// viewport_height)` at `scale_factor`.
pub fn quick_preview_variant(
    viewport_width: f64,
    viewport_height: f64,
    scale_factor: f64,
) -> RenderVariant {
    let logical_max = viewport_width.max(viewport_height).max(0.0) * 0.84;
    let physical = (logical_max * scale_factor.clamp(1.0, 4.0)).ceil() as u32;
    let bucket = if physical <= 1024 {
        1024
    } else if physical <= 1536 {
        1536
    } else if physical <= 2048 {
        2048
    } else {
        2560
    };
    RenderVariant::Preview {
        max_width: bucket,
        max_height: bucket,
    }
}

#[derive(Clone, Debug)]
pub struct SelectionContextMenu {
    pub directory: PathBuf,
    pub name: String,
    pub position: (f32, f32),
}

/// The selection-mode axis of the grid, orthogonal to `DirectoryViewMode`.
/// Editor mode shows every image with membership toggles; viewer mode
/// filters the grid to the active selection's members.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum GridSelectionMode {
    #[default]
    Default,
    Viewer {
        name: String,
    },
    Editor {
        name: String,
    },
}

/// First free "Selection N" name for an album.
pub fn auto_selection_name(selections: &[AlbumSelection]) -> String {
    let existing: HashSet<&str> = selections.iter().map(|s| s.name.as_str()).collect();
    for ordinal in 1.. {
        let name = format!("Selection {ordinal}");
        if !existing.contains(name.as_str()) {
            return name;
        }
    }
    unreachable!("ordinal loop always returns")
}

/// Trimmed and validated selection name, or a precise user-facing error message.
pub fn validated_selection_name(
    selections: &[AlbumSelection],
    raw: &str,
    ignore: Option<&str>,
) -> Result<String, String> {
    const NAME_MAX_CHARS: usize = 64;
    let name = raw.trim();
    if name.is_empty() {
        return Err("Enter a selection name.".to_owned());
    }
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(format!(
            "Selection names are limited to {NAME_MAX_CHARS} characters."
        ));
    }
    if selections
        .iter()
        .any(|selection| Some(selection.name.as_str()) != ignore && selection.name == name)
    {
        return Err(format!("A selection named “{name}” already exists."));
    }
    Ok(name.to_owned())
}

/// Returns `true` when `selection_members` contains at least one non-hidden
/// path that lives in a subdirectory beneath `dir` (rather than directly inside
/// `dir`).
pub fn selection_has_subdirectory_members(
    dir: &Path,
    selection_members: &[PathBuf],
    hidden_subtrees: &HashSet<PathBuf>,
) -> bool {
    selection_members.iter().any(|path| {
        path.starts_with(dir)
            && path.parent() != Some(dir)
            && !hidden_subtrees
                .iter()
                .any(|hidden| path.starts_with(hidden))
    })
}

/// Resolves the ordered list of images to display in `GridSelectionMode::Viewer`
/// when recursive view is not active.
///
/// Direct images come from `direct_images` (verified live by `DirectoryScanner`).
/// Any non-hidden selection members living in subdirectories of `dir` are
/// included directly—skipping paths in `missing_paths`—so viewing a saved
/// selection on a parent folder (e.g. `2026/`) shows its photos immediately
/// without recursively scanning the whole subtree.
pub fn selection_viewer_images(
    dir: &Path,
    direct_images: &[PathBuf],
    selection_members: &[PathBuf],
    hidden_subtrees: &HashSet<PathBuf>,
    missing_paths: &HashSet<PathBuf>,
    resolved_order: Option<&[PathBuf]>,
) -> Vec<PathBuf> {
    let member_set: HashSet<&PathBuf> = selection_members.iter().collect();
    let mut images: Vec<PathBuf> = direct_images
        .iter()
        .filter(|path| member_set.contains(path))
        .cloned()
        .collect();
    let mut seen: HashSet<PathBuf> = images.iter().cloned().collect();

    for path in selection_members {
        if !path.starts_with(dir) || path.parent() == Some(dir) {
            continue;
        }
        if hidden_subtrees
            .iter()
            .any(|hidden| path.starts_with(hidden))
            || missing_paths.contains(path)
        {
            continue;
        }
        if seen.insert(path.clone()) {
            images.push(path.clone());
        }
    }

    if let Some(order) = resolved_order {
        let mut ordered = Vec::with_capacity(images.len());
        let mut placed = HashSet::with_capacity(images.len());
        for path in order {
            if seen.contains(path) && placed.insert(path.clone()) {
                ordered.push(path.clone());
            }
        }
        for path in images {
            if placed.insert(path.clone()) {
                ordered.push(path);
            }
        }
        return ordered;
    }

    images
}

#[derive(Clone, Debug, Default)]
pub struct SelectionMembersResolution {
    pub ordered_paths: Vec<PathBuf>,
    pub missing: HashSet<PathBuf>,
    pub metadata: Vec<ImageOrderingMetadata>,
    pub companions: HashMap<PathBuf, PathBuf>,
}

/// Lightweight, targeted resolution for a selection's member paths on a parent
/// directory (checks file existence, finds RAW/JPEG companions, and loads
/// EXIF/XMP ordering metadata for only those members — never walking the whole
/// directory tree).
pub fn resolve_selection_members_metadata(
    broker: &ResourceBroker,
    metadata_loader: &MetadataLoader,
    dir: &Path,
    members: &[PathBuf],
    hidden_subtrees: &HashSet<PathBuf>,
    pair_preference: RawJpegPreference,
    cancelled: Arc<AtomicBool>,
) -> Option<SelectionMembersResolution> {
    let mut existing = Vec::new();
    let mut missing = HashSet::new();
    let mut companions = HashMap::new();
    let mut seen = HashSet::new();

    for path in members {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        if !path.starts_with(dir)
            || hidden_subtrees
                .iter()
                .any(|hidden| path.starts_with(hidden))
            || !seen.insert(path.clone())
        {
            continue;
        }
        let _permit =
            broker.acquire(ResourceKind::DiskIo, TaskPriority::Interactive, &cancelled)?;
        if !path.is_file() {
            missing.insert(path.clone());
            continue;
        }
        if pair_preference == RawJpegPreference::Raw
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cr3"))
        {
            for ext in ["jpg", "JPG", "jpeg", "JPEG"] {
                let candidate = path.with_extension(ext);
                if candidate.is_file() {
                    companions.insert(path.clone(), candidate);
                    break;
                }
            }
        }
        existing.push(path.clone());
    }

    let mut metadata = metadata_loader.load_directory(existing, Arc::clone(&cancelled));
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    discovery::sort_metadata(&mut metadata);
    let ordered_paths = metadata.iter().map(|entry| entry.path.clone()).collect();
    Some(SelectionMembersResolution {
        ordered_paths,
        missing,
        metadata,
        companions,
    })
}
