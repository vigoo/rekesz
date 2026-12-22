//! Persistent non-destructive develop edit history and native recipe storage.
//!
//! Recipes live in `develop_recipes` (shared with Lightroom imports, with
//! `source = 'lightroom' | 'rekesz'` and `active_step` tracking the undo/redo
//! cursor). Ordered edit snapshots live in `develop_history` keyed by
//! `(asset_id, step_index)`.

use std::{fs, path::Path};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    DEFAULT_CATALOG_BUSY_TIMEOUT, DevelopRecipe, RecipeEntry, catalog_dir, catalog_path,
    encode_relative_path, initialize_schema, open_catalog_reader, open_catalog_writer, scope_key,
    validate_schema,
};

pub(crate) fn develop_history_schema() -> &'static str {
    "CREATE TABLE IF NOT EXISTS develop_history(
         id INTEGER PRIMARY KEY,
         asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
         step_index INTEGER NOT NULL,
         label TEXT NOT NULL,
         recipe_json TEXT NOT NULL,
         recipe_digest BLOB NOT NULL,
         created_at TEXT NOT NULL,
         UNIQUE(asset_id, step_index)
     );"
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DevelopRecipeSource {
    Lightroom,
    Rekesz,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DevelopHistoryStep {
    pub step_index: i64,
    pub label: String,
    pub recipe: DevelopRecipe,
    pub digest: [u8; 32],
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DevelopHistoryState {
    pub steps: Vec<DevelopHistoryStep>,
    pub active_step: Option<i64>,
}

impl DevelopHistoryState {
    pub fn can_undo(&self) -> bool {
        let Some(active) = self.active_step else {
            return false;
        };
        self.steps.iter().any(|step| step.step_index < active)
    }

    pub fn can_redo(&self) -> bool {
        let Some(active) = self.active_step else {
            return false;
        };
        self.steps.iter().any(|step| step.step_index > active)
    }

    pub fn previous_step_index(&self) -> Option<i64> {
        let active = self.active_step?;
        self.steps
            .iter()
            .rev()
            .find(|step| step.step_index < active)
            .map(|step| step.step_index)
    }

    pub fn next_step_index(&self) -> Option<i64> {
        let active = self.active_step?;
        self.steps
            .iter()
            .find(|step| step.step_index > active)
            .map(|step| step.step_index)
    }

    pub fn active_recipe(&self) -> Option<&DevelopRecipe> {
        let active = self.active_step?;
        self.steps
            .iter()
            .find(|step| step.step_index == active)
            .map(|step| &step.recipe)
    }
}

fn parse_and_verify_recipe(json: &str, digest_bytes: &[u8]) -> Result<(DevelopRecipe, [u8; 32])> {
    let digest: [u8; 32] = digest_bytes
        .try_into()
        .map_err(|_| anyhow!("invalid develop recipe digest length"))?;
    let recipe: DevelopRecipe = serde_json::from_str(json)?;
    recipe.validate()?;
    let computed = recipe.digest()?;
    if computed != digest {
        bail!("develop recipe digest mismatch");
    }
    Ok((recipe, digest))
}

fn load_history_for_asset_tx(
    connection: &Connection,
    asset_id: i64,
) -> Result<DevelopHistoryState> {
    let active_step: Option<i64> = connection
        .query_row(
            "SELECT active_step FROM develop_recipes WHERE asset_id = ?1",
            [asset_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();

    let mut stmt = connection.prepare(
        "SELECT step_index, label, recipe_json, recipe_digest, created_at \
         FROM develop_history WHERE asset_id = ?1 ORDER BY step_index ASC",
    )?;
    let rows = stmt.query_map([asset_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Vec<u8>>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;

    let mut steps = Vec::new();
    for row in rows {
        let (step_index, label, json, digest_bytes, created_at) = row?;
        let (recipe, digest) = parse_and_verify_recipe(&json, &digest_bytes)?;
        steps.push(DevelopHistoryStep {
            step_index,
            label,
            recipe,
            digest,
            created_at,
        });
    }

    let resolved_active = active_step
        .filter(|active| steps.iter().any(|s| s.step_index == *active))
        .or_else(|| steps.last().map(|s| s.step_index));
    Ok(DevelopHistoryState {
        steps,
        active_step: resolved_active,
    })
}

fn relative_key_for_asset(root: &Path, asset_path: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
    let relative = asset_path.strip_prefix(root).with_context(|| {
        format!(
            "asset {} is outside library {}",
            asset_path.display(),
            root.display()
        )
    })?;
    if relative.as_os_str().is_empty() {
        bail!("asset path cannot be the library root");
    }
    let encoded = encode_relative_path(relative)?;
    let scope = scope_key(relative)?;
    Ok((encoded, scope))
}

fn ensure_asset_id(tx: &Transaction<'_>, relative_key: &[u8], scope: &[u8]) -> Result<i64> {
    tx.execute(
        "INSERT INTO assets(relative_path, scope_key) VALUES (?1, ?2) \
         ON CONFLICT(relative_path) DO UPDATE SET scope_key = excluded.scope_key",
        params![relative_key, scope],
    )?;
    let asset_id: i64 = tx.query_row(
        "SELECT id FROM assets WHERE relative_path = ?1",
        [relative_key],
        |row| row.get(0),
    )?;
    Ok(asset_id)
}

/// Loads the persisted develop edit history for one asset inside a consistent
/// read transaction. Returns an empty history if the catalog or asset has no
/// recorded steps yet.
pub fn load_develop_history(root: &Path, asset_path: &Path) -> Result<DevelopHistoryState> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(DevelopHistoryState::default());
    }
    let (relative_key, _) = relative_key_for_asset(root, asset_path)?;
    let mut connection = open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    let Some(asset_id): Option<i64> = tx
        .query_row(
            "SELECT id FROM assets WHERE relative_path = ?1",
            [&relative_key],
            |row| row.get(0),
        )
        .optional()?
    else {
        let _ = tx.rollback();
        return Ok(DevelopHistoryState::default());
    };
    let history = load_history_for_asset_tx(&tx, asset_id)?;
    let _ = tx.rollback();
    Ok(history)
}

fn record_develop_step_tx(
    tx: &Transaction<'_>,
    asset_id: i64,
    label: &str,
    recipe: &DevelopRecipe,
    recipe_json: &str,
    recipe_digest: [u8; 32],
) -> Result<(Option<RecipeEntry>, DevelopHistoryState)> {
    let existing_recipe: Option<(String, Vec<u8>, String, Option<i64>)> = tx
        .query_row(
            "SELECT recipe_json, recipe_digest, source, active_step \
             FROM develop_recipes WHERE asset_id = ?1",
            [asset_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;

    let existing_step_count: i64 = tx.query_row(
        "SELECT count(*) FROM develop_history WHERE asset_id = ?1",
        [asset_id],
        |row| row.get(0),
    )?;

    let current_step: i64 = if existing_step_count == 0 {
        if let Some((prev_json, prev_digest, prev_source, _)) = &existing_recipe {
            let (prev_recipe, verified_digest) = parse_and_verify_recipe(prev_json, prev_digest)?;
            let seed_label = if prev_source == "lightroom" {
                "Imported from Lightroom"
            } else if prev_recipe.is_empty() {
                "Original"
            } else {
                "Previous edits"
            };
            tx.execute(
                "INSERT INTO develop_history(asset_id, step_index, label, recipe_json, recipe_digest, created_at) \
                 VALUES (?1, 0, ?2, ?3, ?4, datetime('now'))",
                params![asset_id, seed_label, prev_json, verified_digest.as_slice()],
            )?;
        } else {
            let empty = DevelopRecipe::default();
            let empty_json = serde_json::to_string(&empty)?;
            let empty_digest = empty.digest()?;
            tx.execute(
                "INSERT INTO develop_history(asset_id, step_index, label, recipe_json, recipe_digest, created_at) \
                 VALUES (?1, 0, 'Original', ?2, ?3, datetime('now'))",
                params![asset_id, empty_json, empty_digest.as_slice()],
            )?;
        }
        0
    } else {
        let valid_active = existing_recipe
            .and_then(|(_, _, _, active)| active)
            .filter(|active| {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM develop_history WHERE asset_id = ?1 AND step_index = ?2)",
                    params![asset_id, active],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(false)
            });
        if let Some(active) = valid_active {
            active
        } else {
            tx.query_row(
                "SELECT COALESCE(MAX(step_index), 0) FROM develop_history WHERE asset_id = ?1",
                [asset_id],
                |row| row.get(0),
            )?
        }
    };

    // Discard any redo tail after `current_step`.
    tx.execute(
        "DELETE FROM develop_history WHERE asset_id = ?1 AND step_index > ?2",
        params![asset_id, current_step],
    )?;

    let next_step = current_step
        .checked_add(1)
        .ok_or_else(|| anyhow!("develop history step index overflow"))?;
    tx.execute(
        "INSERT INTO develop_history(asset_id, step_index, label, recipe_json, recipe_digest, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, datetime('now'))",
        params![
            asset_id,
            next_step,
            label,
            recipe_json,
            recipe_digest.as_slice()
        ],
    )?;

    tx.execute(
        "INSERT INTO develop_recipes(asset_id, recipe_json, recipe_digest, imported_at, source, updated_at, active_step) \
         VALUES (?1, ?2, ?3, datetime('now'), 'rekesz', datetime('now'), ?4) \
         ON CONFLICT(asset_id) DO UPDATE SET \
             recipe_json = excluded.recipe_json, \
             recipe_digest = excluded.recipe_digest, \
             source = 'rekesz', \
             updated_at = datetime('now'), \
             active_step = excluded.active_step",
        params![asset_id, recipe_json, recipe_digest.as_slice(), next_step],
    )?;

    let history = load_history_for_asset_tx(tx, asset_id)?;
    let entry = if recipe.is_empty() {
        None
    } else {
        Some(RecipeEntry {
            recipe: recipe.clone(),
            digest: recipe_digest,
        })
    };
    Ok((entry, history))
}

/// Records a new develop edit step for `asset_path`, updating `develop_recipes`
/// and appending a snapshot to `develop_history`.
///
/// If the asset previously had an imported Lightroom recipe (and no history rows
/// yet), step `0` is seeded with `"Imported from Lightroom"` so Undo can return
/// to the imported state. Otherwise step `0` is seeded with `"Original"`.
/// Any redo steps beyond the current `active_step` are truncated.
pub fn record_develop_step(
    root: &Path,
    asset_path: &Path,
    label: &str,
    recipe: &DevelopRecipe,
) -> Result<(Option<RecipeEntry>, DevelopHistoryState)> {
    recipe.validate()?;
    let recipe_json = serde_json::to_string(recipe)?;
    let recipe_digest = recipe.digest()?;
    let (relative_key, scope) = relative_key_for_asset(root, asset_path)?;

    fs::create_dir_all(catalog_dir(root))?;
    let mut connection = open_catalog_writer(&catalog_path(root), DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;

    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let asset_id = ensure_asset_id(&tx, &relative_key, &scope)?;
    let result = record_develop_step_tx(&tx, asset_id, label, recipe, &recipe_json, recipe_digest)?;
    tx.commit()?;
    Ok(result)
}

fn apply_target_step_tx(
    tx: &Transaction<'_>,
    asset_id: i64,
    target_step: i64,
) -> Result<(Option<RecipeEntry>, DevelopHistoryState)> {
    let Some((recipe_json, digest_bytes)): Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT recipe_json, recipe_digest FROM develop_history \
             WHERE asset_id = ?1 AND step_index = ?2",
            params![asset_id, target_step],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
    else {
        bail!("develop history step {target_step} not found");
    };

    let (recipe, digest) = parse_and_verify_recipe(&recipe_json, &digest_bytes)?;

    tx.execute(
        "INSERT INTO develop_recipes(asset_id, recipe_json, recipe_digest, imported_at, source, updated_at, active_step) \
         VALUES (?1, ?2, ?3, datetime('now'), 'rekesz', datetime('now'), ?4) \
         ON CONFLICT(asset_id) DO UPDATE SET \
             recipe_json = excluded.recipe_json, \
             recipe_digest = excluded.recipe_digest, \
             source = 'rekesz', \
             updated_at = datetime('now'), \
             active_step = excluded.active_step",
        params![asset_id, recipe_json, digest.as_slice(), target_step],
    )?;

    let history = load_history_for_asset_tx(tx, asset_id)?;
    let entry = if recipe.is_empty() {
        None
    } else {
        Some(RecipeEntry { recipe, digest })
    };
    Ok((entry, history))
}

/// Moves the active develop history cursor for `asset_path` to `target_step`.
pub fn step_develop_history(
    root: &Path,
    asset_path: &Path,
    target_step: i64,
) -> Result<(Option<RecipeEntry>, DevelopHistoryState)> {
    let path = catalog_path(root);
    if !path.is_file() {
        bail!("catalog does not exist for {}", root.display());
    }
    let (relative_key, _) = relative_key_for_asset(root, asset_path)?;
    let mut connection = open_catalog_writer(&path, DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;

    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(asset_id): Option<i64> = tx
        .query_row(
            "SELECT id FROM assets WHERE relative_path = ?1",
            [&relative_key],
            |row| row.get(0),
        )
        .optional()?
    else {
        bail!("asset {} has no develop history", asset_path.display());
    };

    let result = apply_target_step_tx(&tx, asset_id, target_step)?;
    tx.commit()?;
    Ok(result)
}

enum HistoryMove {
    Undo,
    Redo,
}

fn move_develop_history_cursor(
    root: &Path,
    asset_path: &Path,
    direction: HistoryMove,
) -> Result<Option<(Option<RecipeEntry>, DevelopHistoryState)>> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(None);
    }
    let (relative_key, _) = relative_key_for_asset(root, asset_path)?;
    let mut connection = open_catalog_writer(&path, DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;

    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(asset_id): Option<i64> = tx
        .query_row(
            "SELECT id FROM assets WHERE relative_path = ?1",
            [&relative_key],
            |row| row.get(0),
        )
        .optional()?
    else {
        let _ = tx.rollback();
        return Ok(None);
    };

    let history = load_history_for_asset_tx(&tx, asset_id)?;
    let target = match direction {
        HistoryMove::Undo => history.previous_step_index(),
        HistoryMove::Redo => history.next_step_index(),
    };
    let Some(target_step) = target else {
        let _ = tx.rollback();
        return Ok(None);
    };

    let result = apply_target_step_tx(&tx, asset_id, target_step)?;
    tx.commit()?;
    Ok(Some(result))
}

/// Steps back one entry in the asset's develop history atomically.
pub fn undo_develop_step(
    root: &Path,
    asset_path: &Path,
) -> Result<Option<(Option<RecipeEntry>, DevelopHistoryState)>> {
    move_develop_history_cursor(root, asset_path, HistoryMove::Undo)
}

/// Steps forward one entry in the asset's develop history atomically.
pub fn redo_develop_step(
    root: &Path,
    asset_path: &Path,
) -> Result<Option<(Option<RecipeEntry>, DevelopHistoryState)>> {
    move_develop_history_cursor(root, asset_path, HistoryMove::Redo)
}

/// Resets an asset to undeveloped by appending a `"Reset"` history step with an
/// empty [`DevelopRecipe`], so even a Reset can be undone.
///
/// Short-circuits atomically as a no-op if the asset currently has no active
/// non-empty recipe, avoiding spurious history rows or sticky `assets` entries.
pub fn reset_develop_recipe(root: &Path, asset_path: &Path) -> Result<DevelopHistoryState> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(DevelopHistoryState::default());
    }
    let (relative_key, _) = relative_key_for_asset(root, asset_path)?;
    let mut connection = open_catalog_writer(&path, DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(asset_id): Option<i64> = tx
        .query_row(
            "SELECT id FROM assets WHERE relative_path = ?1",
            [&relative_key],
            |row| row.get(0),
        )
        .optional()?
    else {
        let _ = tx.rollback();
        return Ok(DevelopHistoryState::default());
    };
    let current_recipe: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT recipe_json, recipe_digest FROM develop_recipes WHERE asset_id = ?1",
            [asset_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let is_already_empty = match current_recipe {
        None => true,
        Some((json, digest)) => parse_and_verify_recipe(&json, &digest)?.0.is_empty(),
    };
    if is_already_empty {
        let history = load_history_for_asset_tx(&tx, asset_id)?;
        let _ = tx.rollback();
        return Ok(history);
    }

    let empty = DevelopRecipe::default();
    let empty_json = serde_json::to_string(&empty)?;
    let empty_digest = empty.digest()?;
    let (_, history) =
        record_develop_step_tx(&tx, asset_id, "Reset", &empty, &empty_json, empty_digest)?;
    tx.commit()?;
    Ok(history)
}

/// Permanently removes all recorded `develop_history` steps for `asset_path`.
///
/// If the asset currently has a non-empty `develop_recipes` row, that recipe is
/// kept intact (with `active_step = NULL`) so the photo retains its current
/// visual adjustments while older undo steps are purged. If the current recipe
/// is empty (for example after a Reset), the `develop_recipes` row is deleted
/// as well.
pub fn discard_develop_history(root: &Path, asset_path: &Path) -> Result<Option<RecipeEntry>> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(None);
    }
    let (relative_key, _) = relative_key_for_asset(root, asset_path)?;
    let mut connection = open_catalog_writer(&path, DEFAULT_CATALOG_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(asset_id): Option<i64> = tx
        .query_row(
            "SELECT id FROM assets WHERE relative_path = ?1",
            [&relative_key],
            |row| row.get(0),
        )
        .optional()?
    else {
        let _ = tx.rollback();
        return Ok(None);
    };

    tx.execute(
        "DELETE FROM develop_history WHERE asset_id = ?1",
        [asset_id],
    )?;

    let current_recipe: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT recipe_json, recipe_digest FROM develop_recipes WHERE asset_id = ?1",
            [asset_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let entry = match current_recipe {
        None => None,
        Some((json, digest_bytes)) => {
            let (recipe, digest) = parse_and_verify_recipe(&json, &digest_bytes)?;
            if recipe.is_empty() {
                tx.execute(
                    "DELETE FROM develop_recipes WHERE asset_id = ?1",
                    [asset_id],
                )?;
                None
            } else {
                tx.execute(
                    "UPDATE develop_recipes SET active_step = NULL, updated_at = datetime('now') WHERE asset_id = ?1",
                    [asset_id],
                )?;
                Some(RecipeEntry { recipe, digest })
            }
        }
    };

    tx.commit()?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{
        DevelopRecipe, SCHEMA_VERSION, catalog_dir, catalog_path, load_recipes,
        prepare_existing_catalog,
    };
    use tempfile::TempDir;
    use test_r::test;

    #[test]
    fn record_undo_redo_and_reset_history() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let photo = root.join("album/photo.jpg");

        // Reset on unedited asset is a no-op and does not create catalog rows
        let empty_reset = reset_develop_recipe(root, &photo).unwrap();
        assert!(empty_reset.steps.is_empty());
        assert!(!catalog_path(root).exists());

        let r1 = DevelopRecipe {
            exposure_ev: Some(0.5),
            ..Default::default()
        };
        let (entry1, h1) = record_develop_step(root, &photo, "Exposure +0.50", &r1).unwrap();
        assert_eq!(entry1.unwrap().recipe, r1);
        assert_eq!(h1.steps.len(), 2);
        assert_eq!(h1.steps[0].label, "Original");
        assert_eq!(h1.steps[1].label, "Exposure +0.50");
        assert_eq!(h1.active_step, Some(1));
        assert!(h1.can_undo());
        assert!(!h1.can_redo());

        let mut r2 = r1.clone();
        r2.contrast = Some(20.0);
        let (entry2, h2) = record_develop_step(root, &photo, "Contrast +20", &r2).unwrap();
        assert_eq!(entry2.unwrap().recipe, r2);
        assert_eq!(h2.steps.len(), 3);
        assert_eq!(h2.active_step, Some(2));

        // Undo back to r1
        let (undone_entry, h_undo) = undo_develop_step(root, &photo).unwrap().unwrap();
        assert_eq!(undone_entry.unwrap().recipe, r1);
        assert_eq!(h_undo.active_step, Some(1));
        assert!(h_undo.can_undo());
        assert!(h_undo.can_redo());

        // Redo back to r2
        let (redone_entry, h_redo) = redo_develop_step(root, &photo).unwrap().unwrap();
        assert_eq!(redone_entry.unwrap().recipe, r2);
        assert_eq!(h_redo.active_step, Some(2));
        assert!(!h_redo.can_redo());

        // Undo to r1 then apply a new edit -> truncates redo tail
        undo_develop_step(root, &photo).unwrap().unwrap();
        let mut r3 = r1.clone();
        r3.highlights = Some(-35.0);
        let (_, h_branch) = record_develop_step(root, &photo, "Highlights -35", &r3).unwrap();
        assert_eq!(h_branch.steps.len(), 3);
        assert_eq!(h_branch.steps[2].label, "Highlights -35");
        assert!(!h_branch.can_redo());

        // Reset records a "Reset" step and removes photo from active load_recipes
        let h_reset = reset_develop_recipe(root, &photo).unwrap();
        assert_eq!(h_reset.steps.last().unwrap().label, "Reset");
        assert!(load_recipes(root).unwrap().is_empty());

        // Repeated reset is a no-op (does not append duplicate "Reset" steps)
        let h_reset_again = reset_develop_recipe(root, &photo).unwrap();
        assert_eq!(h_reset_again.steps.len(), h_reset.steps.len());

        // Undo of Reset restores r3
        let (restored, _) = undo_develop_step(root, &photo).unwrap().unwrap();
        assert_eq!(restored.unwrap().recipe, r3);
        assert_eq!(load_recipes(root).unwrap().get(&photo).unwrap().recipe, r3);
    }

    #[test]
    fn first_native_edit_seeds_lightroom_baseline_and_survives_reimport() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let edited_photo = root.join("trip/edited.jpg");
        let untouched_photo = root.join("trip/untouched.jpg");

        // Simulate a catalog with two Lightroom-imported recipes
        fs::create_dir_all(catalog_dir(root)).unwrap();
        let mut conn =
            open_catalog_writer(&catalog_path(root), DEFAULT_CATALOG_BUSY_TIMEOUT).unwrap();
        initialize_schema(&mut conn).unwrap();

        let lrc_r1 = DevelopRecipe {
            exposure_ev: Some(0.25),
            ..Default::default()
        };
        let lrc_r2 = DevelopRecipe {
            shadows: Some(40.0),
            ..Default::default()
        };

        let mut planned = std::collections::BTreeMap::new();
        planned.insert(
            encode_relative_path(Path::new("trip/edited.jpg")).unwrap(),
            lrc_r1.clone(),
        );
        planned.insert(
            encode_relative_path(Path::new("trip/untouched.jpg")).unwrap(),
            lrc_r2.clone(),
        );
        crate::catalog::write_lightroom_import(
            &mut conn,
            &planned,
            &crate::catalog::people::PeopleImport::default(),
        )
        .unwrap();
        drop(conn);

        // User edits `edited_photo` natively
        let mut native_r = lrc_r1.clone();
        native_r.contrast = Some(15.0);
        let (_, hist) =
            record_develop_step(root, &edited_photo, "Contrast +15", &native_r).unwrap();
        assert_eq!(hist.steps.len(), 2);
        assert_eq!(hist.steps[0].label, "Imported from Lightroom");
        assert_eq!(hist.steps[0].recipe, lrc_r1);
        assert_eq!(hist.steps[1].label, "Contrast +15");
        assert_eq!(hist.steps[1].recipe, native_r);

        // Re-importing Lightroom updates `untouched_photo` but preserves `edited_photo`
        let mut conn =
            open_catalog_writer(&catalog_path(root), DEFAULT_CATALOG_BUSY_TIMEOUT).unwrap();
        let lrc_r1_new = DevelopRecipe {
            exposure_ev: Some(-1.0),
            ..Default::default()
        };
        let lrc_r2_new = DevelopRecipe {
            shadows: Some(80.0),
            ..Default::default()
        };
        let mut planned2 = std::collections::BTreeMap::new();
        planned2.insert(
            encode_relative_path(Path::new("trip/edited.jpg")).unwrap(),
            lrc_r1_new,
        );
        planned2.insert(
            encode_relative_path(Path::new("trip/untouched.jpg")).unwrap(),
            lrc_r2_new.clone(),
        );
        crate::catalog::write_lightroom_import(
            &mut conn,
            &planned2,
            &crate::catalog::people::PeopleImport::default(),
        )
        .unwrap();
        drop(conn);

        let loaded = load_recipes(root).unwrap();
        assert_eq!(loaded.get(&edited_photo).unwrap().recipe, native_r);
        assert_eq!(loaded.get(&untouched_photo).unwrap().recipe, lrc_r2_new);
    }

    #[test]
    fn v9_catalog_migrates_cleanly_to_v10() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::create_dir_all(catalog_dir(root)).unwrap();
        let db_path = catalog_path(root);

        // Create a v10 catalog then downgrade its schema back to v9 shape
        let mut conn = open_catalog_writer(&db_path, DEFAULT_CATALOG_BUSY_TIMEOUT).unwrap();
        initialize_schema(&mut conn).unwrap();
        conn.execute_batch(
            "DROP TABLE develop_history;
             DROP TABLE develop_recipes;
             CREATE TABLE develop_recipes(
                 asset_id INTEGER PRIMARY KEY REFERENCES assets(id) ON DELETE CASCADE,
                 recipe_json TEXT NOT NULL,
                 recipe_digest BLOB NOT NULL,
                 imported_at TEXT NOT NULL
             );
             UPDATE catalog_meta SET schema_version=9 WHERE id=1;
             PRAGMA user_version=9;",
        )
        .unwrap();
        drop(conn);

        prepare_existing_catalog(root).unwrap();

        let conn = open_catalog_reader(&db_path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let has_history: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='develop_history')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_history);
    }

    #[test]
    fn corrupted_history_digest_is_rejected() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let photo = root.join("album/corrupt.jpg");

        let r1 = DevelopRecipe {
            exposure_ev: Some(0.5),
            ..Default::default()
        };
        record_develop_step(root, &photo, "Exposure +0.50", &r1).unwrap();

        // Corrupt step 0 digest directly in SQLite
        let conn = open_catalog_writer(&catalog_path(root), DEFAULT_CATALOG_BUSY_TIMEOUT).unwrap();
        let bad_digest = [0xAA_u8; 32];
        conn.execute(
            "UPDATE develop_history SET recipe_digest = ?1 WHERE step_index = 0",
            [bad_digest.as_slice()],
        )
        .unwrap();
        drop(conn);

        assert!(load_develop_history(root, &photo).is_err());
        assert!(undo_develop_step(root, &photo).is_err());
    }

    #[test]
    fn discard_history_keeps_active_edits_and_cleans_empty_recipes() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let photo = root.join("album/discard.jpg");

        // No-op when catalog does not exist
        assert!(discard_develop_history(root, &photo).unwrap().is_none());

        // Record two edits
        let r1 = DevelopRecipe {
            exposure_ev: Some(0.75),
            ..Default::default()
        };
        record_develop_step(root, &photo, "Exposure +0.75", &r1).unwrap();
        let r2 = DevelopRecipe {
            exposure_ev: Some(0.75),
            contrast: Some(25.0),
            ..Default::default()
        };
        record_develop_step(root, &photo, "Contrast +25", &r2).unwrap();

        // Discard history while developed: history is purged, current recipe preserved
        let kept = discard_develop_history(root, &photo).unwrap();
        assert_eq!(kept.as_ref().map(|e| &e.recipe), Some(&r2));
        let history = load_develop_history(root, &photo).unwrap();
        assert!(history.steps.is_empty());
        assert_eq!(history.active_step, None);
        let recipes = load_recipes(root).unwrap();
        assert_eq!(recipes.get(&photo).map(|e| &e.recipe), Some(&r2));

        // Subsequent edit seeds step 0 with "Previous edits" (not "Original")
        let r3 = DevelopRecipe {
            exposure_ev: Some(0.75),
            contrast: Some(25.0),
            highlights: Some(-30.0),
            ..Default::default()
        };
        let (_, history_after) = record_develop_step(root, &photo, "Highlights -30", &r3).unwrap();
        assert_eq!(history_after.steps.len(), 2);
        assert_eq!(history_after.steps[0].label, "Previous edits");
        assert_eq!(history_after.steps[1].label, "Highlights -30");

        // Reset (appends undoable Reset step), then discard history: empty develop_recipes row is deleted too
        let after_reset = reset_develop_recipe(root, &photo).unwrap();
        assert_eq!(after_reset.steps.len(), 3);
        let after_discard = discard_develop_history(root, &photo).unwrap();
        assert!(after_discard.is_none());
        assert!(load_develop_history(root, &photo).unwrap().steps.is_empty());
        assert!(!load_recipes(root).unwrap().contains_key(&photo));

        let conn = open_catalog_reader(&catalog_path(root)).unwrap();
        let recipe_rows: i64 = conn
            .query_row("SELECT count(*) FROM develop_recipes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(recipe_rows, 0);
    }
}
