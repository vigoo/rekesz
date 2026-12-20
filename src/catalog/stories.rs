//! SQLite persistence for Photo Stories (`site_config`, `stories`,
//! `story_sources`, `story_asset_refs`) in `<catalog_dir>/catalog.sqlite3`.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::stories::{
    STORY_DOCUMENT_VERSION, SiteConfig, Story, StoryDocument, StorySource, StoryStatus,
    StorySummary, StoryTheme, story_attachments_dir,
};

use super::{
    CATALOG_DIR, catalog_dir, catalog_path, decode_relative_path, encode_relative_path,
    initialize_schema, scope_key, validate_schema,
};

const SAVE_BUSY_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn stories_schema() -> &'static str {
    "CREATE TABLE IF NOT EXISTS site_config(
         id INTEGER PRIMARY KEY CHECK(id=1),
         title TEXT NOT NULL,
         author TEXT NOT NULL,
         base_url TEXT NOT NULL DEFAULT '',
         default_theme TEXT NOT NULL DEFAULT 'dark' CHECK(default_theme IN ('dark', 'light')),
         output_dir TEXT,
         settings_json TEXT NOT NULL DEFAULT '{}'
     );
     CREATE TABLE IF NOT EXISTS stories(
         id INTEGER PRIMARY KEY,
         uuid TEXT NOT NULL UNIQUE,
         slug TEXT NOT NULL UNIQUE,
         title TEXT NOT NULL,
         subtitle TEXT NOT NULL DEFAULT '',
         location_label TEXT,
         location_lat REAL,
         location_lon REAL,
         published_at TEXT,
         status TEXT NOT NULL DEFAULT 'draft' CHECK(status IN ('draft', 'published')),
         theme TEXT CHECK(theme IS NULL OR theme IN ('dark', 'light')),
         cover_asset_id INTEGER REFERENCES assets(id) ON DELETE RESTRICT,
         cover_scrim REAL NOT NULL DEFAULT 0.35 CHECK(cover_scrim >= 0.0 AND cover_scrim <= 1.0),
         document_json TEXT NOT NULL,
         created_at TEXT NOT NULL,
         updated_at TEXT NOT NULL
     );
     CREATE TABLE IF NOT EXISTS story_sources(
         story_id INTEGER NOT NULL REFERENCES stories(id) ON DELETE CASCADE,
         directory_relative_path BLOB NOT NULL,
         default_selection_name TEXT,
         position INTEGER NOT NULL,
         PRIMARY KEY(story_id, directory_relative_path)
     );
     CREATE TABLE IF NOT EXISTS story_asset_refs(
         story_id INTEGER NOT NULL REFERENCES stories(id) ON DELETE CASCADE,
         asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE RESTRICT,
         block_id TEXT NOT NULL,
         position INTEGER NOT NULL,
         PRIMARY KEY(story_id, block_id, position)
     );
     CREATE INDEX IF NOT EXISTS story_asset_refs_asset ON story_asset_refs(asset_id);"
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct SiteExtraSettings {
    #[serde(default)]
    image_settings: crate::stories::StoryImageSettings,
    #[serde(default)]
    routing_settings: crate::stories::RoutingSettings,
    #[serde(default)]
    social_links: Vec<crate::stories::SocialLink>,
}

/// RAII read-transaction guard so multi-query reads on a read-only connection
/// observe a single consistent WAL snapshot.
struct ReadSnapshot<'a>(&'a Connection);

impl<'a> ReadSnapshot<'a> {
    fn begin(connection: &'a Connection) -> Result<Self> {
        connection.execute_batch("BEGIN")?;
        Ok(Self(connection))
    }
}

impl Drop for ReadSnapshot<'_> {
    fn drop(&mut self) {
        let _ = self.0.execute_batch("ROLLBACK");
    }
}

/// Loads the library's site configuration, falling back to [`SiteConfig::default`]
/// when no catalog or `site_config` row exists yet.
pub fn load_site_config(root: &Path) -> Result<SiteConfig> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(SiteConfig::default());
    }
    let connection = super::open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let row = connection
        .query_row(
            "SELECT title, author, base_url, default_theme, output_dir, settings_json
             FROM site_config WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((title, author, base_url, default_theme, output_dir, settings_json)) = row else {
        return Ok(SiteConfig::default());
    };
    let extra: SiteExtraSettings = serde_json::from_str(&settings_json)
        .with_context(|| "invalid site_config.settings_json in catalog")?;
    Ok(SiteConfig {
        title,
        author,
        base_url,
        default_theme: StoryTheme::parse(&default_theme).unwrap_or_default(),
        output_dir: output_dir.filter(|s| !s.is_empty()).map(PathBuf::from),
        image_settings: extra.image_settings,
        routing_settings: extra.routing_settings,
        social_links: extra.social_links,
    })
}

/// Persists the library's site-wide blog configuration.
pub fn save_site_config(root: &Path, config: &SiteConfig) -> Result<()> {
    config.validate()?;
    let output_dir = match &config.output_dir {
        Some(path) => Some(
            path.to_str()
                .with_context(|| {
                    format!("site output_dir must be valid UTF-8: {}", path.display())
                })?
                .to_owned(),
        ),
        None => None,
    };
    let directory = catalog_dir(root);
    fs::create_dir_all(&directory)?;
    let mut connection = super::open_catalog_writer(&catalog_path(root), SAVE_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    let extra = SiteExtraSettings {
        image_settings: config.image_settings.clone(),
        routing_settings: config.routing_settings.clone(),
        social_links: config.social_links.clone(),
    };
    let settings_json = serde_json::to_string(&extra)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "INSERT INTO site_config(id, title, author, base_url, default_theme, output_dir, settings_json)
         VALUES(1, ?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET
             title = excluded.title,
             author = excluded.author,
             base_url = excluded.base_url,
             default_theme = excluded.default_theme,
             output_dir = excluded.output_dir,
             settings_json = excluded.settings_json",
        params![
            config.title,
            config.author,
            config.base_url,
            config.default_theme.as_str(),
            output_dir,
            settings_json,
        ],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Returns all story slugs currently taken in the catalog (optionally excluding
/// one story being edited).
pub fn taken_slugs(root: &Path, exclude_story_id: Option<i64>) -> Result<HashSet<String>> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(HashSet::new());
    }
    let connection = super::open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let mut slugs = HashSet::new();
    if let Some(exclude_id) = exclude_story_id {
        let mut query = connection.prepare("SELECT slug FROM stories WHERE id != ?1")?;
        let rows = query.query_map([exclude_id], |row| row.get::<_, String>(0))?;
        for row in rows {
            slugs.insert(row?);
        }
    } else {
        let mut query = connection.prepare("SELECT slug FROM stories")?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            slugs.insert(row?);
        }
    }
    Ok(slugs)
}

/// Lists all stories ordered by published/updated recency (newest first).
pub fn list_story_summaries(root: &Path) -> Result<Vec<StorySummary>> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let connection = super::open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let _snapshot = ReadSnapshot::begin(&connection)?;
    let mut query = connection.prepare(
        "SELECT id, uuid, slug, title, subtitle, location_label, location_lat, location_lon,
                published_at, status, theme, cover_asset_id, document_json, updated_at
         FROM stories
         ORDER BY COALESCE(NULLIF(published_at, ''), substr(updated_at, 1, 10)) DESC,
                  updated_at DESC, id DESC",
    )?;
    let rows = query.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<f64>>(6)?,
            row.get::<_, Option<f64>>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, String>(9)?,
            row.get::<_, Option<String>>(10)?,
            row.get::<_, Option<i64>>(11)?,
            row.get::<_, String>(12)?,
            row.get::<_, String>(13)?,
        ))
    })?;
    let mut summaries = Vec::new();
    for row in rows {
        let (
            id,
            uuid,
            slug,
            title,
            subtitle,
            location_label,
            location_lat,
            location_lon,
            published_at,
            status,
            theme,
            cover_asset_id,
            document_json,
            updated_at,
        ) = row?;
        let doc: StoryDocument = serde_json::from_str(&document_json)
            .with_context(|| format!("invalid document_json for story id {id}"))?;
        if doc.version > STORY_DOCUMENT_VERSION {
            bail!(
                "story {id} uses unsupported document version {} (max supported {})",
                doc.version,
                STORY_DOCUMENT_VERSION
            );
        }
        let photo_count = doc
            .blocks
            .iter()
            .map(|b| match b {
                crate::stories::StoryBlock::PhotoGroup { items, .. } => items.len(),
                _ => 0,
            })
            .sum();
        summaries.push(StorySummary {
            id,
            uuid,
            slug,
            title,
            subtitle,
            location_label,
            location_lat,
            location_lon,
            published_at,
            status: StoryStatus::parse(&status).unwrap_or_default(),
            theme: theme.as_deref().and_then(StoryTheme::parse),
            cover_asset_id,
            photo_count,
            updated_at,
        });
    }
    Ok(summaries)
}

/// Loads one full story by catalog `id`.
pub fn load_story(root: &Path, story_id: i64) -> Result<Option<Story>> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(None);
    }
    let connection = super::open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let _snapshot = ReadSnapshot::begin(&connection)?;
    load_story_from_conn(root, &connection, "WHERE id = ?1", params![story_id])
}

/// Loads one full story by unique `slug`.
pub fn load_story_by_slug(root: &Path, slug: &str) -> Result<Option<Story>> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(None);
    }
    let connection = super::open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let _snapshot = ReadSnapshot::begin(&connection)?;
    load_story_from_conn(root, &connection, "WHERE slug = ?1", params![slug])
}

fn load_story_from_conn<P: rusqlite::Params>(
    root: &Path,
    connection: &Connection,
    where_clause: &str,
    params: P,
) -> Result<Option<Story>> {
    let sql = format!(
        "SELECT id, uuid, slug, title, subtitle, location_label, location_lat, location_lon,
                published_at, status, theme, cover_asset_id, cover_scrim, document_json,
                created_at, updated_at
         FROM stories {where_clause}"
    );
    let row = connection
        .query_row(&sql, params, |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<f64>>(6)?,
                row.get::<_, Option<f64>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, f64>(12)?,
                row.get::<_, String>(13)?,
                row.get::<_, String>(14)?,
                row.get::<_, String>(15)?,
            ))
        })
        .optional()?;
    let Some((
        id,
        uuid,
        slug,
        title,
        subtitle,
        location_label,
        location_lat,
        location_lon,
        published_at,
        status,
        theme,
        cover_asset_id,
        cover_scrim,
        document_json,
        created_at,
        updated_at,
    )) = row
    else {
        return Ok(None);
    };
    let doc: StoryDocument = serde_json::from_str(&document_json)
        .with_context(|| format!("invalid document_json for story {id}"))?;
    if doc.version > STORY_DOCUMENT_VERSION {
        bail!(
            "story {id} uses unsupported document version {} (max supported {})",
            doc.version,
            STORY_DOCUMENT_VERSION
        );
    }
    let sources = load_story_sources(root, connection, id)?;
    Ok(Some(Story {
        id: Some(id),
        uuid,
        slug,
        title,
        subtitle,
        location_label,
        location_lat,
        location_lon,
        published_at,
        status: StoryStatus::parse(&status).unwrap_or_default(),
        theme: theme.as_deref().and_then(StoryTheme::parse),
        cover_asset_id,
        cover_scrim: cover_scrim as f32,
        blocks: doc.blocks,
        sources,
        created_at,
        updated_at,
    }))
}

fn load_story_sources(
    root: &Path,
    connection: &Connection,
    story_id: i64,
) -> Result<Vec<StorySource>> {
    let mut query = connection.prepare(
        "SELECT directory_relative_path, default_selection_name
         FROM story_sources
         WHERE story_id = ?1
         ORDER BY position, rowid",
    )?;
    let rows = query.query_map([story_id], |row| {
        Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut sources = Vec::new();
    for row in rows {
        let (encoded, default_selection_name) = row?;
        let relative = decode_relative_path(&encoded)
            .with_context(|| format!("cannot decode story source path for story {story_id}"))?;
        let directory = if relative.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(relative)
        };
        sources.push(StorySource {
            directory,
            default_selection_name,
        });
    }
    Ok(sources)
}

/// Saves (inserts or updates) a story, its pinned `story_sources`, and its
/// materialized `story_asset_refs` index in a single immediate transaction.
pub fn save_story(root: &Path, story: &Story) -> Result<Story> {
    story.validate()?;
    let (deduped_sources, encoded_sources) = encode_sources(root, &story.sources)?;
    let document_json = serde_json::to_string(&StoryDocument {
        version: STORY_DOCUMENT_VERSION,
        blocks: story.blocks.clone(),
    })?;
    let asset_refs = story.referenced_asset_entries();

    let directory = catalog_dir(root);
    fs::create_dir_all(&directory)?;
    let mut connection = super::open_catalog_writer(&catalog_path(root), SAVE_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Check friendly slug conflict up front.
    let slug_conflict: Option<i64> = transaction
        .query_row(
            "SELECT id FROM stories WHERE slug = ?1",
            [&story.slug],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(other_id) = slug_conflict
        && Some(other_id) != story.id
    {
        bail!("a story with slug {:?} already exists", story.slug);
    }

    // Verify all referenced asset IDs exist in `assets` before writing.
    let unique_ids: HashSet<i64> = asset_refs.iter().map(|(id, _, _)| *id).collect();
    for asset_id in &unique_ids {
        let exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM assets WHERE id = ?1)",
            [asset_id],
            |row| row.get(0),
        )?;
        if !exists {
            bail!("story references unknown catalog asset_id {asset_id}");
        }
    }

    let theme_str = story.theme.map(StoryTheme::as_str);
    let story_id = if let Some(id) = story.id {
        let stored_uuid: Option<String> = transaction
            .query_row("SELECT uuid FROM stories WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(stored_uuid) = stored_uuid else {
            bail!("story id {id} does not exist");
        };
        if stored_uuid != story.uuid {
            bail!(
                "story {id} uuid is immutable (stored {stored_uuid:?}, attempted {:?})",
                story.uuid
            );
        }
        transaction.execute(
            "UPDATE stories SET
                 slug = ?1,
                 title = ?2,
                 subtitle = ?3,
                 location_label = ?4,
                 location_lat = ?5,
                 location_lon = ?6,
                 published_at = ?7,
                 status = ?8,
                 theme = ?9,
                 cover_asset_id = ?10,
                 cover_scrim = ?11,
                 document_json = ?12,
                 updated_at = datetime('now')
             WHERE id = ?13",
            params![
                story.slug,
                story.title,
                story.subtitle,
                story.location_label,
                story.location_lat,
                story.location_lon,
                story.published_at,
                story.status.as_str(),
                theme_str,
                story.cover_asset_id,
                f64::from(story.cover_scrim),
                document_json,
                id,
            ],
        )?;
        id
    } else {
        let uuid_taken: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM stories WHERE uuid = ?1)",
            [&story.uuid],
            |row| row.get(0),
        )?;
        if uuid_taken {
            bail!("a story with uuid {:?} already exists", story.uuid);
        }
        transaction.execute(
            "INSERT INTO stories(
                 uuid, slug, title, subtitle, location_label, location_lat, location_lon,
                 published_at, status, theme, cover_asset_id, cover_scrim, document_json,
                 created_at, updated_at
             ) VALUES(
                 ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                 datetime('now'), datetime('now')
             )",
            params![
                story.uuid,
                story.slug,
                story.title,
                story.subtitle,
                story.location_label,
                story.location_lat,
                story.location_lon,
                story.published_at,
                story.status.as_str(),
                theme_str,
                story.cover_asset_id,
                f64::from(story.cover_scrim),
                document_json,
            ],
        )?;
        transaction.last_insert_rowid()
    };

    // Replace pinned sources and materialized asset refs explicitly.
    transaction.execute("DELETE FROM story_sources WHERE story_id = ?1", [story_id])?;
    {
        let mut insert_source = transaction.prepare(
            "INSERT INTO story_sources(story_id, directory_relative_path, default_selection_name, position)
             VALUES(?1, ?2, ?3, ?4)",
        )?;
        for (position, (encoded_dir, selection_name)) in encoded_sources.iter().enumerate() {
            insert_source.execute(params![
                story_id,
                encoded_dir.as_slice(),
                selection_name,
                position as i64,
            ])?;
        }
    }

    transaction.execute(
        "DELETE FROM story_asset_refs WHERE story_id = ?1",
        [story_id],
    )?;
    {
        let mut insert_ref = transaction.prepare(
            "INSERT INTO story_asset_refs(story_id, asset_id, block_id, position)
             VALUES(?1, ?2, ?3, ?4)",
        )?;
        for (asset_id, block_id, position) in &asset_refs {
            insert_ref.execute(params![story_id, asset_id, block_id, *position as i64])?;
        }
    }

    let (created_at, updated_at): (String, String) = transaction.query_row(
        "SELECT created_at, updated_at FROM stories WHERE id = ?1",
        [story_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    transaction.commit()?;

    let mut saved = story.clone();
    saved.id = Some(story_id);
    saved.sources = deduped_sources;
    saved.created_at = created_at;
    saved.updated_at = updated_at;
    Ok(saved)
}

/// Deletes a story and its attachment folder `<catalog_dir>/stories/<uuid>/`.
pub fn delete_story(root: &Path, story_id: i64) -> Result<bool> {
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(false);
    }
    let mut connection = super::open_catalog_writer(&path, SAVE_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let uuid: Option<String> = transaction
        .query_row(
            "SELECT uuid FROM stories WHERE id = ?1",
            [story_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(uuid) = uuid else {
        return Ok(false);
    };
    transaction.execute("DELETE FROM story_sources WHERE story_id = ?1", [story_id])?;
    transaction.execute(
        "DELETE FROM story_asset_refs WHERE story_id = ?1",
        [story_id],
    )?;
    transaction.execute("DELETE FROM stories WHERE id = ?1", [story_id])?;
    transaction.commit()?;

    if let Ok(attachments_dir) = story_attachments_dir(root, &uuid)
        && attachments_dir.is_dir()
        && let Err(error) = fs::remove_dir_all(&attachments_dir)
    {
        crate::trace::slow_event(&format!(
            "story delete: could not remove attachments {}: {error}",
            attachments_dir.display()
        ));
    }
    Ok(true)
}

/// Validates and normalizes a library-absolute story source directory path,
/// rejecting paths outside `root`, symlinks, non-directories, and internal
/// `.rekesz` directories.
pub fn validate_story_source_dir(root: &Path, dir: &Path) -> Result<PathBuf> {
    let rel = validated_directory_relative_path(root, dir)?;
    Ok(if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    })
}

/// Best-effort variant of [`ensure_asset_ids`] that validates and encodes each
/// path once, skipping invalid/missing/symlinked paths without aborting the batch.
pub fn ensure_asset_ids_best_effort(
    root: &Path,
    absolute_paths: &[PathBuf],
) -> Result<HashMap<PathBuf, i64>> {
    if absolute_paths.is_empty() {
        return Ok(HashMap::new());
    }
    let mut normalized = Vec::with_capacity(absolute_paths.len());
    for abs in absolute_paths {
        let Ok(rel) = validated_asset_relative_path(root, abs) else {
            continue;
        };
        let Ok(encoded) = encode_relative_path(&rel) else {
            continue;
        };
        let Ok(scope) = scope_key(&rel) else {
            continue;
        };
        normalized.push((abs.clone(), encoded, scope));
    }
    ensure_normalized_asset_ids(root, normalized)
}

/// Ensures every library-absolute photo file path has a stable row in `assets`
/// (clearing any stale `missing_since`) and returns `absolute_path -> assets.id`.
///
/// Rejects directories, symlinks escaping the library, and paths inside `.rekesz`.
pub fn ensure_asset_ids(root: &Path, absolute_paths: &[PathBuf]) -> Result<HashMap<PathBuf, i64>> {
    if absolute_paths.is_empty() {
        return Ok(HashMap::new());
    }
    let mut normalized = Vec::with_capacity(absolute_paths.len());
    for abs in absolute_paths {
        let rel = validated_asset_relative_path(root, abs)?;
        let encoded = encode_relative_path(&rel)?;
        let scope = scope_key(&rel)?;
        normalized.push((abs.clone(), encoded, scope));
    }
    ensure_normalized_asset_ids(root, normalized)
}

fn ensure_normalized_asset_ids(
    root: &Path,
    normalized: Vec<(PathBuf, Vec<u8>, Vec<u8>)>,
) -> Result<HashMap<PathBuf, i64>> {
    if normalized.is_empty() {
        return Ok(HashMap::new());
    }
    let directory = catalog_dir(root);
    fs::create_dir_all(&directory)?;
    let mut connection = super::open_catalog_writer(&catalog_path(root), SAVE_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = ensure_normalized_asset_ids_in_tx(&transaction, normalized)?;
    transaction.commit()?;
    Ok(result)
}

fn ensure_normalized_asset_ids_in_tx(
    transaction: &rusqlite::Transaction<'_>,
    normalized: Vec<(PathBuf, Vec<u8>, Vec<u8>)>,
) -> Result<HashMap<PathBuf, i64>> {
    super::begin_people_summary_bulk(transaction)?;
    let mut insert = transaction.prepare(
        "INSERT INTO assets(relative_path, scope_key, missing_since) VALUES(?1, ?2, NULL)
         ON CONFLICT(relative_path) DO UPDATE SET
             scope_key = excluded.scope_key,
             missing_since = NULL
         WHERE assets.scope_key != excluded.scope_key OR assets.missing_since IS NOT NULL",
    )?;
    let mut select = transaction.prepare("SELECT id FROM assets WHERE relative_path = ?1")?;
    let mut result = HashMap::with_capacity(normalized.len());
    for (abs, encoded, scope) in normalized {
        insert.execute(params![encoded.as_slice(), scope.as_slice()])?;
        let id: i64 = select.query_row([encoded.as_slice()], |row| row.get(0))?;
        result.insert(abs, id);
    }
    drop(insert);
    drop(select);
    super::finish_people_summary_bulk(transaction)?;
    Ok(result)
}

/// Atomically registers `paths` (best-effort) and appends them to an existing
/// story (or creates a new draft titled `fallback_title` when `story_id` is
/// `None`) inside a single `IMMEDIATE` SQLite transaction.
///
/// Prevents concurrent double-add lost updates and avoids leaving orphan empty
/// stories when no valid library files are found.
/// Returns `(story_id, added_count, story_title)`.
pub fn append_paths_to_story(
    root: &Path,
    story_id: Option<i64>,
    fallback_title: &str,
    paths: &[PathBuf],
) -> Result<(i64, usize, String)> {
    let mut normalized = Vec::with_capacity(paths.len());
    for abs in paths {
        let Ok(rel) = validated_asset_relative_path(root, abs) else {
            continue;
        };
        let Ok(encoded) = encode_relative_path(&rel) else {
            continue;
        };
        let Ok(scope) = scope_key(&rel) else {
            continue;
        };
        normalized.push((abs.clone(), encoded, scope));
    }
    if normalized.is_empty() {
        bail!("no valid library photos to add");
    }

    let directory = catalog_dir(root);
    fs::create_dir_all(&directory)?;
    let mut connection = super::open_catalog_writer(&catalog_path(root), SAVE_BUSY_TIMEOUT)?;
    initialize_schema(&mut connection)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let id_map = ensure_normalized_asset_ids_in_tx(&transaction, normalized)?;
    let asset_ids: Vec<i64> = paths
        .iter()
        .filter_map(|p| id_map.get(p).copied())
        .collect();
    if asset_ids.is_empty() {
        bail!("no valid library photos to add");
    }

    let (target_id, mut title, mut cover_asset_id, mut blocks) = if let Some(id) = story_id {
        let row: Option<(String, Option<i64>, String)> = transaction
            .query_row(
                "SELECT title, cover_asset_id, document_json FROM stories WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((title, cover_id, doc_json)) = row else {
            bail!("story no longer exists");
        };
        let doc: StoryDocument = serde_json::from_str(&doc_json)?;
        if doc.version > STORY_DOCUMENT_VERSION {
            bail!(
                "story document version {} is newer than supported version {}",
                doc.version,
                STORY_DOCUMENT_VERSION
            );
        }
        (Some(id), title, cover_id, doc.blocks)
    } else {
        let title = if fallback_title.trim().is_empty() {
            "Untitled Story".to_owned()
        } else {
            fallback_title.trim().to_owned()
        };
        (None, title, None, Vec::new())
    };

    if cover_asset_id.is_none() {
        cover_asset_id = Some(asset_ids[0]);
    }
    let new_items: Vec<crate::stories::PhotoGroupItem> = asset_ids
        .iter()
        .map(|&asset_id| crate::stories::PhotoGroupItem {
            media: crate::stories::StoryMediaRef::LibraryAsset { asset_id },
            full_row: false,
            caption: None,
            alt: None,
        })
        .collect();
    if let Some(crate::stories::StoryBlock::PhotoGroup { items, .. }) = blocks
        .iter_mut()
        .rev()
        .find(|b| matches!(b, crate::stories::StoryBlock::PhotoGroup { .. }))
    {
        items.extend(new_items);
    } else {
        blocks.push(crate::stories::StoryBlock::new_photo_group(
            crate::stories::PhotoGroupLayout::Justified,
            new_items,
        ));
    }

    let doc = StoryDocument {
        version: STORY_DOCUMENT_VERSION,
        blocks,
    };
    let document_json = serde_json::to_string(&doc)?;

    let final_id = if let Some(id) = target_id {
        transaction.execute(
            "UPDATE stories SET cover_asset_id = ?1, document_json = ?2, updated_at = datetime('now') WHERE id = ?3",
            params![cover_asset_id, document_json, id],
        )?;
        id
    } else {
        let mut taken = HashSet::new();
        {
            let mut stmt = transaction.prepare("SELECT slug FROM stories")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for slug in rows {
                taken.insert(slug?);
            }
        }
        let mut draft = Story::new_draft(&title);
        draft.slug = crate::stories::unique_slug(&title, &taken);
        title = draft.title.clone();
        transaction.execute(
            "INSERT INTO stories(
                 uuid, slug, title, subtitle, location_label, location_lat, location_lon,
                 published_at, status, theme, cover_asset_id, cover_scrim, document_json,
                 created_at, updated_at
             ) VALUES(
                 ?1, ?2, ?3, '', NULL, NULL, NULL,
                 NULL, 'draft', NULL, ?4, ?5, ?6,
                 datetime('now'), datetime('now')
             )",
            params![
                draft.uuid,
                draft.slug,
                draft.title,
                cover_asset_id,
                f64::from(draft.cover_scrim),
                document_json,
            ],
        )?;
        transaction.last_insert_rowid()
    };

    // Rebuild materialized `story_asset_refs` for `final_id`.
    let mut temp_story = Story::new_draft(&title);
    temp_story.cover_asset_id = cover_asset_id;
    temp_story.blocks = doc.blocks;
    transaction.execute(
        "DELETE FROM story_asset_refs WHERE story_id = ?1",
        [final_id],
    )?;
    let mut insert_ref = transaction.prepare(
        "INSERT OR IGNORE INTO story_asset_refs(story_id, asset_id, block_id, position)
         VALUES(?1, ?2, ?3, ?4)",
    )?;
    for (asset_id, block_id, position) in temp_story.referenced_asset_entries() {
        let pos = i64::try_from(position).unwrap_or(i64::MAX);
        insert_ref.execute(params![final_id, asset_id, block_id, pos])?;
    }
    drop(insert_ref);
    transaction.commit()?;
    Ok((final_id, asset_ids.len(), title))
}

/// Resolves catalog `assets.id` values back to their current library-absolute
/// filesystem paths (reflecting any album moves/renames).
pub fn resolve_asset_paths(root: &Path, asset_ids: &[i64]) -> Result<HashMap<i64, PathBuf>> {
    if asset_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    let connection = super::open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let _snapshot = ReadSnapshot::begin(&connection)?;
    let mut select = connection.prepare("SELECT relative_path FROM assets WHERE id = ?1")?;
    let mut resolved = HashMap::with_capacity(asset_ids.len());
    for &id in asset_ids {
        if resolved.contains_key(&id) {
            continue;
        }
        if let Some(encoded) = select
            .query_row([id], |row| row.get::<_, Vec<u8>>(0))
            .optional()?
        {
            let rel = decode_relative_path(&encoded)
                .with_context(|| format!("cannot decode relative_path for asset {id}"))?;
            resolved.insert(id, root.join(rel));
        }
    }
    Ok(resolved)
}

/// Returns `(story_id, story_title)` pairs for every library-absolute photo path
/// that is currently referenced by at least one story.
pub fn story_usage_by_path(
    root: &Path,
    absolute_paths: &[PathBuf],
) -> Result<HashMap<PathBuf, Vec<(i64, String)>>> {
    if absolute_paths.is_empty() {
        return Ok(HashMap::new());
    }
    let path = catalog_path(root);
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    let connection = super::open_catalog_reader(&path)?;
    validate_schema(&connection)?;
    let _snapshot = ReadSnapshot::begin(&connection)?;
    let mut query = connection.prepare(
        "SELECT DISTINCT s.id, s.title
         FROM assets a
         JOIN story_asset_refs r ON r.asset_id = a.id
         JOIN stories s ON s.id = r.story_id
         WHERE a.relative_path = ?1
         ORDER BY s.title, s.id",
    )?;
    let mut usage = HashMap::new();
    for abs in absolute_paths {
        let Ok(rel) = lexical_relative_asset_path(root, abs) else {
            continue;
        };
        let encoded = encode_relative_path(&rel)?;
        let rows = query.query_map([encoded.as_slice()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let stories: Vec<(i64, String)> = rows.collect::<rusqlite::Result<_>>()?;
        if !stories.is_empty() {
            usage.insert(abs.clone(), stories);
        }
    }
    Ok(usage)
}

type EncodedSources = (Vec<StorySource>, Vec<(Vec<u8>, Option<String>)>);

fn encode_sources(root: &Path, sources: &[StorySource]) -> Result<EncodedSources> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::with_capacity(sources.len());
    let mut encoded = Vec::with_capacity(sources.len());
    for source in sources {
        let rel = validated_directory_relative_path(root, &source.directory)?;
        let bytes = encode_relative_path(&rel)?;
        if seen.insert(bytes.clone()) {
            let normalized_dir = if rel.as_os_str().is_empty() {
                root.to_path_buf()
            } else {
                root.join(&rel)
            };
            deduped.push(StorySource {
                directory: normalized_dir,
                default_selection_name: source.default_selection_name.clone(),
            });
            encoded.push((bytes, source.default_selection_name.clone()));
        }
    }
    Ok((deduped, encoded))
}

fn reject_internal_or_symlink_prefix(root: &Path, relative: &Path) -> Result<()> {
    let catalog_override = catalog_dir(root);
    let mut cursor = root.to_path_buf();
    for (idx, component) in relative.components().enumerate() {
        let Component::Normal(segment) = component else {
            bail!(
                "story path must have normal components: {}",
                relative.display()
            );
        };
        if idx == 0 && segment == std::ffi::OsStr::new(CATALOG_DIR) {
            bail!(
                "story path cannot reference internal catalog directory: {}",
                relative.display()
            );
        }
        cursor.push(segment);
        if cursor == catalog_override {
            bail!(
                "story path cannot reference catalog directory: {}",
                cursor.display()
            );
        }
        if let Ok(meta) = fs::symlink_metadata(&cursor)
            && meta.file_type().is_symlink()
        {
            bail!(
                "story path cannot traverse or reference a symlink: {}",
                cursor.display()
            );
        }
    }
    Ok(())
}

fn validated_directory_relative_path(root: &Path, dir: &Path) -> Result<PathBuf> {
    let relative = dir.strip_prefix(root).with_context(|| {
        format!(
            "story source {} is outside library {}",
            dir.display(),
            root.display()
        )
    })?;
    reject_internal_or_symlink_prefix(root, relative)?;
    let meta_result = if relative.as_os_str().is_empty() {
        // Configured library root itself may be a symlink (e.g. ~/Photos -> /mnt/nas/Photos).
        fs::metadata(dir)
    } else {
        fs::symlink_metadata(dir)
    };
    if let Ok(meta) = meta_result
        && !meta.is_dir()
    {
        bail!("story source is not a directory: {}", dir.display());
    }
    Ok(relative.to_path_buf())
}

fn lexical_relative_asset_path(root: &Path, path: &Path) -> Result<PathBuf> {
    let relative = path.strip_prefix(root).with_context(|| {
        format!(
            "story asset {} is outside library {}",
            path.display(),
            root.display()
        )
    })?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!(
            "story asset path must be a non-empty relative path with normal components: {}",
            relative.display()
        );
    }
    Ok(relative.to_path_buf())
}

fn validated_asset_relative_path(root: &Path, path: &Path) -> Result<PathBuf> {
    let relative = lexical_relative_asset_path(root, path)?;
    reject_internal_or_symlink_prefix(root, &relative)?;
    let meta = fs::symlink_metadata(path).with_context(|| {
        format!(
            "story asset does not exist or cannot be inspected: {}",
            path.display()
        )
    })?;
    if !meta.file_type().is_file() {
        bail!(
            "story asset must be a regular file (not a directory or symlink): {}",
            path.display()
        );
    }
    Ok(relative)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{SCHEMA_VERSION, album_move, initialize_test_catalog};
    use crate::stories::{
        CachedRoute, ExternalVideoProvider, MapBounds, MapMode, MapStop, PhotoGroupItem,
        PhotoGroupLayout, RouteProfile, StoryBlock, StoryMediaRef, VideoSource,
    };
    use test_r::test;

    fn touch_file(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"fake-jpeg").unwrap();
    }

    #[test]
    fn site_config_and_story_crud_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let lib = root.path();

        assert_eq!(load_site_config(lib).unwrap(), SiteConfig::default());
        assert!(list_story_summaries(lib).unwrap().is_empty());

        let config = SiteConfig {
            title: "Daniel Vigovszky".to_owned(),
            author: "Daniel Vigovszky".to_owned(),
            base_url: "https://photos.example.com".to_owned(),
            default_theme: StoryTheme::Light,
            output_dir: Some(lib.join("out")),
            ..SiteConfig::default()
        };
        save_site_config(lib, &config).unwrap();
        assert_eq!(load_site_config(lib).unwrap(), config);

        let p1 = lib.join("alpok/day1/a.jpg");
        let p2 = lib.join("alpok/phone/b.jpg");
        touch_file(&p1);
        touch_file(&p2);

        let ids = ensure_asset_ids(lib, &[p1.clone(), p2.clone()]).unwrap();
        let id1 = ids[&p1];
        let id2 = ids[&p2];
        let ids_again = ensure_asset_ids(lib, std::slice::from_ref(&p1)).unwrap();
        assert_eq!(ids_again[&p1], id1);

        let mut story = Story::new_draft("Alpok");
        story.subtitle = "2026 nyár".to_owned();
        story.published_at = Some("2026-08-17".to_owned());
        story.location_label = Some("Alps".to_owned());
        story.location_lat = Some(47.56);
        story.location_lon = Some(13.65);
        story.theme = Some(StoryTheme::Dark);
        story.cover_asset_id = Some(id1);
        // Include a duplicate source to verify deduped return value matches reload.
        story.sources = vec![
            StorySource {
                directory: lib.to_path_buf(),
                default_selection_name: None,
            },
            StorySource {
                directory: lib.join("alpok/day1"),
                default_selection_name: Some("Blog picks".to_owned()),
            },
            StorySource {
                directory: lib.join("alpok/day1"),
                default_selection_name: Some("Ignored dup".to_owned()),
            },
            StorySource {
                directory: lib.join("alpok/phone"),
                default_selection_name: None,
            },
        ];
        story.blocks = vec![
            StoryBlock::new_heading("1. nap — Hallstatt"),
            StoryBlock::new_text("Indulás reggel."),
            StoryBlock::Map {
                id: crate::stories::new_stable_id(),
                title: Some("Day 1 route".to_owned()),
                mode: MapMode::RoadRoute {
                    stops: vec![
                        MapStop {
                            label: "Kosd".to_owned(),
                            lat: Some(47.80),
                            lon: Some(19.18),
                        },
                        MapStop {
                            label: "Hallstatt".to_owned(),
                            lat: Some(47.56),
                            lon: Some(13.65),
                        },
                    ],
                    profile: RouteProfile::Driving,
                },
                cached_route: Some(CachedRoute {
                    geojson_relative_path: "routes/day1.geojson".to_owned(),
                    distance_meters: 522_000.0,
                    duration_seconds: 21_600.0,
                    resolved_stops: vec![],
                    computed_at: "2026-08-17T10:00:00Z".to_owned(),
                    snapshot_theme: None,
                }),
                bounds: Some(MapBounds {
                    min_lat: 47.0,
                    min_lon: 13.0,
                    max_lat: 48.0,
                    max_lon: 19.5,
                }),
            },
            StoryBlock::new_photo_group(
                PhotoGroupLayout::Justified,
                vec![
                    PhotoGroupItem {
                        media: StoryMediaRef::LibraryAsset { asset_id: id1 },
                        full_row: true,
                        caption: Some("Reggeli köd".to_owned()),
                        alt: None,
                    },
                    PhotoGroupItem {
                        media: StoryMediaRef::LibraryAsset { asset_id: id2 },
                        full_row: false,
                        caption: None,
                        alt: None,
                    },
                ],
            ),
            StoryBlock::Video {
                id: crate::stories::new_stable_id(),
                source: VideoSource::External {
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned(),
                    provider: ExternalVideoProvider::YouTube,
                    video_id: "dQw4w9WgXcQ".to_owned(),
                },
                aspect_ratio: Some(16.0 / 9.0),
                poster: Some(StoryMediaRef::LibraryAsset { asset_id: id2 }),
                caption: Some("Pass ride".to_owned()),
            },
        ];

        let saved = save_story(lib, &story).unwrap();
        let story_id = saved.id.unwrap();
        assert_eq!(saved.sources.len(), 3);
        let loaded = load_story(lib, story_id).unwrap().unwrap();
        assert_eq!(loaded, saved);
        assert_eq!(load_story_by_slug(lib, "alpok").unwrap().unwrap(), saved);

        // Update path works and preserves uuid immutability.
        let mut updated = loaded.clone();
        updated.title = "Alpok 2026".to_owned();
        let saved2 = save_story(lib, &updated).unwrap();
        assert_eq!(saved2.title, "Alpok 2026");

        let mut bad_uuid_update = saved2.clone();
        bad_uuid_update.uuid = crate::stories::new_stable_id();
        assert!(save_story(lib, &bad_uuid_update).is_err());

        // Slug collision returns friendly error.
        let dup_slug = Story::new_draft("Alpok");
        assert!(save_story(lib, &dup_slug).is_err());
        assert!(taken_slugs(lib, None).unwrap().contains("alpok"));
        assert!(!taken_slugs(lib, Some(story_id)).unwrap().contains("alpok"));

        let summaries = list_story_summaries(lib).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].photo_count, 2);

        let usage = story_usage_by_path(lib, &[p1.clone(), p2.clone()]).unwrap();
        assert_eq!(usage[&p1], vec![(story_id, "Alpok 2026".to_owned())]);
        assert_eq!(usage[&p2], vec![(story_id, "Alpok 2026".to_owned())]);

        let attach_dir = story_attachments_dir(lib, &saved.uuid).unwrap();
        fs::create_dir_all(&attach_dir).unwrap();
        fs::write(attach_dir.join("note.txt"), b"x").unwrap();
        assert!(delete_story(lib, story_id).unwrap());
        assert!(!attach_dir.exists());
        assert!(load_story(lib, story_id).unwrap().is_none());
        assert!(story_usage_by_path(lib, &[p1]).unwrap().is_empty());
    }

    #[test]
    fn ensure_asset_ids_rejects_directories_internal_paths_and_clears_missing_since() {
        let root = tempfile::tempdir().unwrap();
        let lib = root.path();
        initialize_test_catalog(lib).unwrap();
        fs::create_dir_all(lib.join("trips")).unwrap();
        let photo = lib.join("trips/a.jpg");
        touch_file(&photo);

        // Directory path must be rejected so album_move is never broken.
        assert!(ensure_asset_ids(lib, &[lib.join("trips")]).is_err());
        // Internal .rekesz path must be rejected.
        let internal = lib.join(".rekesz/catalog.sqlite3");
        assert!(ensure_asset_ids(lib, &[internal]).is_err());
        // Non-existent path must be rejected.
        assert!(ensure_asset_ids(lib, &[lib.join("trips/missing.jpg")]).is_err());

        // Previously missing asset gets missing_since cleared when added to a story.
        let id = ensure_asset_ids(lib, std::slice::from_ref(&photo)).unwrap()[&photo];
        {
            let conn = Connection::open(catalog_path(lib)).unwrap();
            conn.execute(
                "UPDATE assets SET missing_since = '2026-01-01' WHERE id = ?1",
                [id],
            )
            .unwrap();
        }
        let id2 = ensure_asset_ids(lib, std::slice::from_ref(&photo)).unwrap()[&photo];
        assert_eq!(id, id2);
        let conn = Connection::open(catalog_path(lib)).unwrap();
        let missing: Option<String> = conn
            .query_row(
                "SELECT missing_since FROM assets WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(missing.is_none());
    }

    #[test]
    fn album_move_preserves_story_assets_and_rewrites_exact_and_nested_story_sources() {
        let root = tempfile::tempdir().unwrap();
        let lib = root.path();
        initialize_test_catalog(lib).unwrap();
        let photo = lib.join("trips/alpok/a.jpg");
        touch_file(&photo);
        let id = ensure_asset_ids(lib, std::slice::from_ref(&photo)).unwrap()[&photo];

        let mut story = Story::new_draft("Alpok");
        story.cover_asset_id = Some(id);
        story.sources = vec![
            StorySource {
                directory: lib.to_path_buf(),
                default_selection_name: None,
            },
            StorySource {
                directory: lib.join("trips"),
                default_selection_name: None,
            },
            StorySource {
                directory: lib.join("trips/alpok"),
                default_selection_name: Some("Picks".to_owned()),
            },
        ];
        story.blocks.push(StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            vec![PhotoGroupItem {
                media: StoryMediaRef::LibraryAsset { asset_id: id },
                full_row: false,
                caption: None,
                alt: None,
            }],
        ));
        let saved = save_story(lib, &story).unwrap();

        fs::create_dir_all(lib.join("archive")).unwrap();
        let begin =
            album_move::begin_album_move(lib, Path::new("trips"), Path::new("archive/trips"))
                .unwrap();
        assert_eq!(begin, album_move::BeginAlbumMove::Journaled);
        fs::rename(lib.join("trips"), lib.join("archive/trips")).unwrap();
        let rewrite = album_move::commit_album_move(
            lib,
            Path::new("trips"),
            Path::new("archive/trips"),
            None,
        )
        .unwrap();
        assert_eq!(rewrite.assets, 1);
        assert_eq!(rewrite.story_sources, 2);

        let reloaded = load_story(lib, saved.id.unwrap()).unwrap().unwrap();
        assert_eq!(reloaded.sources.len(), 3);
        assert_eq!(reloaded.sources[0].directory, lib.to_path_buf());
        assert_eq!(reloaded.sources[1].directory, lib.join("archive/trips"));
        assert_eq!(
            reloaded.sources[2].directory,
            lib.join("archive/trips/alpok")
        );
        let resolved = resolve_asset_paths(lib, &[id]).unwrap();
        assert_eq!(resolved[&id], lib.join("archive/trips/alpok/a.jpg"));
    }

    #[test]
    fn story_referenced_assets_survive_inventory_sync_and_purge_missing() {
        let root = tempfile::tempdir().unwrap();
        let lib = root.path();
        initialize_test_catalog(lib).unwrap();
        let photo = lib.join("trips/a.jpg");
        touch_file(&photo);
        let id = ensure_asset_ids(lib, std::slice::from_ref(&photo)).unwrap()[&photo];

        let mut story = Story::new_draft("Alpok");
        story.cover_asset_id = Some(id);
        story.blocks.push(StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            vec![PhotoGroupItem {
                media: StoryMediaRef::LibraryAsset { asset_id: id },
                full_row: false,
                caption: None,
                alt: None,
            }],
        ));
        let saved = save_story(lib, &story).unwrap();

        // Mark asset missing, then run purge_missing_assets: story-referenced asset must survive.
        {
            let conn = Connection::open(catalog_path(lib)).unwrap();
            conn.execute(
                "UPDATE assets SET missing_since = '2026-01-01' WHERE id = ?1",
                [id],
            )
            .unwrap();
        }
        let purged = crate::catalog::people::purge_missing_assets(lib).unwrap();
        assert_eq!(purged, 0);

        // Story can still be loaded and re-saved cleanly.
        let reloaded = load_story(lib, saved.id.unwrap()).unwrap().unwrap();
        assert_eq!(reloaded.cover_asset_id, Some(id));
        save_story(lib, &reloaded).unwrap();
    }

    #[test]
    fn migrates_v8_catalog_to_v9_and_enables_stories() {
        let root = tempfile::tempdir().unwrap();
        let lib = root.path();
        initialize_test_catalog(lib).unwrap();

        {
            let conn = Connection::open(catalog_path(lib)).unwrap();
            conn.execute_batch(
                "DROP TABLE story_asset_refs;
                 DROP TABLE story_sources;
                 DROP TABLE stories;
                 DROP TABLE site_config;
                 UPDATE catalog_meta SET schema_version = 8 WHERE id = 1;
                 PRAGMA user_version = 8;",
            )
            .unwrap();
        }

        let story = Story::new_draft("Migrated Story");
        let saved = save_story(lib, &story).unwrap();
        assert!(saved.id.is_some());

        let conn = Connection::open(catalog_path(lib)).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn append_paths_to_story_and_targeted_recipe_loader_work() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        initialize_test_catalog(lib).unwrap();
        let p1 = lib.join("Trip/a.jpg");
        let p2 = lib.join("Trip/b.jpg");
        let missing = lib.join("Trip/missing.jpg");
        fs::create_dir_all(p1.parent().unwrap()).unwrap();
        fs::write(&p1, b"jpg1").unwrap();
        fs::write(&p2, b"jpg2").unwrap();

        // Create new draft atomically while skipping nonexistent paths.
        let (story_id, added, title) =
            append_paths_to_story(lib, None, "Trip", &[p1.clone(), missing.clone()]).unwrap();
        assert_eq!(added, 1);
        assert_eq!(title, "Trip");

        // Append a second photo to the existing story.
        let (same_id, added2, _) =
            append_paths_to_story(lib, Some(story_id), "Trip", std::slice::from_ref(&p2)).unwrap();
        assert_eq!(same_id, story_id);
        assert_eq!(added2, 1);

        let loaded = load_story(lib, story_id).unwrap().unwrap();
        assert_eq!(loaded.photo_count(), 2);

        // Save a recipe for p1 only and verify `load_recipes_for_asset_ids` filters cleanly.
        let id_map = ensure_asset_ids(lib, &[p1.clone(), p2.clone()]).unwrap();
        let recipe = crate::catalog::DevelopRecipe {
            exposure_ev: Some(0.75),
            ..Default::default()
        };
        let recipe_json = serde_json::to_string(&recipe).unwrap();
        let recipe_digest = recipe.digest().unwrap();
        {
            let conn = Connection::open(catalog_path(lib)).unwrap();
            conn.execute(
                "INSERT INTO develop_recipes (asset_id, recipe_json, recipe_digest, imported_at) \
                 VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z')",
                rusqlite::params![id_map[&p1], recipe_json, recipe_digest.as_slice()],
            )
            .unwrap();
        }

        let only_p2 = crate::catalog::load_recipes_for_asset_ids(lib, &[id_map[&p2]]).unwrap();
        assert!(only_p2.is_empty());
        let both =
            crate::catalog::load_recipes_for_asset_ids(lib, &[id_map[&p1], id_map[&p2]]).unwrap();
        assert_eq!(both.len(), 1);
        assert!((both[&p1].recipe.exposure_ev.unwrap() - 0.75).abs() < 1e-6);
    }
}
