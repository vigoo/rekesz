//! Persistent album selection state, naming, and validation helpers.

use std::{collections::HashSet, path::PathBuf};

use crate::catalog::selections::AlbumSelection;

/// Selections visible on the toolbar before the overflow menu takes over.
pub const SELECTIONS_TOOLBAR_LIMIT: usize = 5;
/// Timed save retries after a contended save failed, before giving up until
/// the next user edit.
pub const SELECTIONS_SAVE_MAX_RETRIES: u32 = 3;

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
