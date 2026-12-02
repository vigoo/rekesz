//! Pure-Rust album move relocation & subfolder listing helpers.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use crate::catalog;

/// Translates `path` through a list of `(source, destination)` folder moves.
pub fn relocated_by(path: &Path, moves: &[(PathBuf, PathBuf)]) -> PathBuf {
    for (source, destination) in moves {
        if let Ok(rest) = path.strip_prefix(source) {
            return destination.join(rest);
        }
    }
    path.to_path_buf()
}

/// Develop recipes after a set of moves; entries elsewhere stay.
pub fn relocate_recipes(
    recipes: &HashMap<PathBuf, catalog::RecipeEntry>,
    moved: &[(PathBuf, PathBuf)],
) -> HashMap<PathBuf, catalog::RecipeEntry> {
    recipes
        .iter()
        .map(|(path, entry)| (relocated_by(path, moved), entry.clone()))
        .collect()
}

/// Hidden-subtree roots after a set of moves; roots elsewhere stay.
pub fn relocate_set(set: &HashSet<PathBuf>, moved: &[(PathBuf, PathBuf)]) -> HashSet<PathBuf> {
    set.iter().map(|path| relocated_by(path, moved)).collect()
}

/// Selections after a set of moves; albums elsewhere keep theirs.
pub fn relocate_selections(
    selections: &BTreeMap<PathBuf, Vec<catalog::selections::AlbumSelection>>,
    moved: &[(PathBuf, PathBuf)],
) -> BTreeMap<PathBuf, Vec<catalog::selections::AlbumSelection>> {
    selections
        .iter()
        .map(|(directory, selections)| (relocated_by(directory, moved), selections.clone()))
        .collect()
}

/// A folder's subfolders by name, case-insensitively sorted: what the tree
/// lists, without dot-folders and the catalog folder. Links are not followed.
pub fn read_subfolders(directory: &Path) -> anyhow::Result<Vec<String>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == catalog::CATALOG_DIR {
            continue;
        }
        entries.push(name);
    }
    entries.sort_by_key(|name| name.to_lowercase());
    Ok(entries)
}
