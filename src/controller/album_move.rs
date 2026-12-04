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
            return if rest.as_os_str().is_empty() {
                destination.clone()
            } else {
                destination.join(rest)
            };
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
        .map(|(directory, selections)| {
            let relocated_list = selections
                .iter()
                .map(|sel| {
                    let mut cloned = sel.clone();
                    for member in &mut cloned.members {
                        *member = relocated_by(member, moved);
                    }
                    cloned
                })
                .collect();
            (relocated_by(directory, moved), relocated_list)
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn relocated_by_exact_match_has_no_trailing_separator() {
        let from = PathBuf::from("lib").join("2012").join("Walk");
        let to = PathBuf::from("lib").join("Archive").join("Walk");
        let got = relocated_by(&from, &[(from.clone(), to.clone())]);
        assert_eq!(got.as_os_str(), to.as_os_str());
    }

    #[test]
    fn relocate_selections_rewrites_directory_keys_and_member_paths() {
        let from = PathBuf::from("lib").join("2012").join("Walk");
        let to = PathBuf::from("lib").join("Archive").join("Walk");
        let mut map = BTreeMap::new();
        map.insert(
            from.clone(),
            vec![catalog::selections::AlbumSelection {
                name: "Picks".to_owned(),
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                members: vec![from.join("a.jpg"), from.join("b.jpg")],
            }],
        );
        let relocated = relocate_selections(&map, &[(from, to.clone())]);
        let list = relocated.get(&to).expect("relocated directory key");
        assert_eq!(list[0].members, vec![to.join("a.jpg"), to.join("b.jpg")]);
    }
}
