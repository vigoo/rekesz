//! Read-only catalog asset index, automatic story-to-album scope discovery,
//! and header-only EXIF scanning for candidate narrowing.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{BufReader, Read as _},
    path::{Component, Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, NaiveDateTime};
use rusqlite::{Connection, OpenFlags};

use rekesz::{
    catalog::{self, RecipeEntry},
    formats,
    stories::slugify_title,
};

use super::exposure::{ExposureImageMeta, ExposureStory, normalize_exif_datetime};

#[derive(Clone, Debug)]
pub struct CatalogAsset {
    pub id: i64,
    pub rel_path: PathBuf,
    pub abs_path: PathBuf,
    pub dir_rel: PathBuf,
    pub album_root: PathBuf,
    pub file_name_lower: String,
    pub stem_lower: String,
    pub is_raw: bool,
    pub has_recipe: bool,
    pub path_year: Option<i32>,
    pub path_date: Option<NaiveDate>,
}

/// Lightweight EXIF header summary for one candidate catalog file.
#[derive(Clone, Debug, Default)]
pub struct CatalogFileExif {
    pub capture_datetime: Option<NaiveDateTime>,
    pub camera_model: Option<String>,
    pub focal_length_mm: Option<f64>,
    pub aperture: Option<f64>,
    pub exposure_seconds: Option<f64>,
    pub iso: Option<u32>,
}

/// Read-only in-memory index of the Rekesz library catalog.
pub struct CatalogIndex {
    pub library_root: PathBuf,
    pub assets: Vec<CatalogAsset>,
    pub recipes: HashMap<PathBuf, RecipeEntry>,
    pub by_filename: HashMap<String, Vec<usize>>,
    pub by_stem: HashMap<String, Vec<usize>>,
    pub by_album_root: HashMap<PathBuf, Vec<usize>>,
    pub album_date_ranges: HashMap<PathBuf, (NaiveDate, NaiveDate)>,
    pub dirs_by_date: HashMap<NaiveDate, Vec<PathBuf>>,
    pub album_roots_by_year: HashMap<i32, Vec<PathBuf>>,
}

#[derive(Clone, Debug)]
pub struct ScopedCandidates {
    /// Selected album roots (ordered best-first) with their voting scores.
    pub ranked_album_roots: Vec<(PathBuf, f64)>,
    /// Primary trip album directories to attach as `StorySource`s.
    pub story_source_dirs: Vec<PathBuf>,
    /// All candidate asset indices in the scoped pool (deduped).
    pub candidate_indices: Vec<usize>,
    /// Detected trip date window (if any).
    pub trip_date_range: Option<(NaiveDate, NaiveDate)>,
}

impl CatalogIndex {
    pub fn load(library_root: &Path) -> Result<Self> {
        let db_path = catalog::catalog_path(library_root);
        let conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("cannot open catalog read-only at {}", db_path.display()))?;
        let _ = conn.busy_timeout(Duration::from_secs(5));

        let recipes = match catalog::load_recipes(library_root) {
            Ok(r) => r,
            Err(err) => {
                eprintln!(
                    "  [warn] failed to load develop recipes from catalog ({err:#}); continuing without recipes"
                );
                HashMap::new()
            }
        };

        let mut stmt = conn.prepare(
            "SELECT id, relative_path FROM assets WHERE missing_since IS NULL ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;

        let mut assets = Vec::with_capacity(160_000);
        let mut by_filename: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_stem: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_album_root: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        let mut album_date_ranges: HashMap<PathBuf, (NaiveDate, NaiveDate)> = HashMap::new();
        let mut dirs_by_date_set: HashMap<NaiveDate, BTreeSet<PathBuf>> = HashMap::new();
        let mut album_roots_by_year_set: HashMap<i32, BTreeSet<PathBuf>> = HashMap::new();

        for row in rows {
            let (id, encoded) = row?;
            let Ok(rel_path) = catalog::decode_relative_path(&encoded) else {
                continue;
            };
            let abs_path = library_root.join(&rel_path);
            let dir_rel = rel_path.parent().unwrap_or(Path::new("")).to_path_buf();
            let album_root = infer_album_root(&dir_rel);
            let file_name_lower = rel_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            let stem_lower = rel_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if file_name_lower.is_empty() {
                continue;
            }
            let is_raw = formats::is_raw(&rel_path);
            let has_recipe = recipes.contains_key(&abs_path);
            let (path_year, path_date) = extract_path_year_and_date(&dir_rel);

            let idx = assets.len();
            assets.push(CatalogAsset {
                id,
                rel_path,
                abs_path,
                dir_rel: dir_rel.clone(),
                album_root: album_root.clone(),
                file_name_lower: file_name_lower.clone(),
                stem_lower: stem_lower.clone(),
                is_raw,
                has_recipe,
                path_year,
                path_date,
            });

            by_filename.entry(file_name_lower).or_default().push(idx);
            by_stem.entry(stem_lower).or_default().push(idx);
            by_album_root
                .entry(album_root.clone())
                .or_default()
                .push(idx);
            if let Some(date) = path_date {
                dirs_by_date_set.entry(date).or_default().insert(dir_rel);
                album_date_ranges
                    .entry(album_root.clone())
                    .and_modify(|(lo, hi)| {
                        if date < *lo {
                            *lo = date;
                        }
                        if date > *hi {
                            *hi = date;
                        }
                    })
                    .or_insert((date, date));
            }
            if let Some(year) = path_year {
                album_roots_by_year_set
                    .entry(year)
                    .or_default()
                    .insert(album_root);
            }
        }

        let dirs_by_date = dirs_by_date_set
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect();
        let album_roots_by_year = album_roots_by_year_set
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect();

        Ok(Self {
            library_root: library_root.to_path_buf(),
            assets,
            recipes,
            by_filename,
            by_stem,
            by_album_root,
            album_date_ranges,
            dirs_by_date,
            album_roots_by_year,
        })
    }

    /// Automatically narrows the 150k+ photo catalog down to the relevant album(s)
    /// and date-matched folders for `story`, with zero manual folder mapping.
    pub fn discover_scope(
        &self,
        story: &ExposureStory,
        photo_metas: &HashMap<String, ExposureImageMeta>,
    ) -> ScopedCandidates {
        // 1. Collect capture dates from all story photos (plus cover) and find main trip date cluster.
        let mut capture_dates: Vec<NaiveDate> = photo_metas
            .values()
            .filter_map(ExposureImageMeta::parsed_date)
            .collect();
        capture_dates.sort();

        let raw_cluster = dominant_date_cluster(&capture_dates);
        let subtitle_years = extract_years_from_text(&story.subtitle);
        let title_years = extract_years_from_text(&story.title);
        let mut target_years: BTreeSet<i32> = BTreeSet::new();
        for &y in subtitle_years.iter().chain(title_years.iter()) {
            target_years.insert(y);
        }
        // Only treat a single-photo EXIF date as an authoritative trip range when it
        // agrees with explicit story years (or when no explicit year exists and it is
        // plausible relative to published_at), preventing a single bogus 1970 EXIF date
        // from poisoning disjoint-album pruning.
        let trip_date_range = raw_cluster.filter(|&(lo, hi)| {
            if capture_dates.len() >= 2 {
                return true;
            }
            if !target_years.is_empty() {
                return target_years.contains(&lo.year()) || target_years.contains(&hi.year());
            }
            if let Some(ts) = story.published_at_unix
                && let Some(dt) = chrono::DateTime::from_timestamp(ts, 0)
            {
                return (dt.year() - lo.year()).abs() <= 5;
            }
            true
        });
        if let Some((min_d, max_d)) = trip_date_range {
            target_years.insert(min_d.year());
            target_years.insert(max_d.year());
        }
        if target_years.is_empty()
            && let Some(ts) = story.published_at_unix
            && let Some(dt) = chrono::DateTime::from_timestamp(ts, 0)
        {
            target_years.insert(dt.year());
            target_years.insert(dt.year() - 1);
        }

        // 2. Vote for album_roots using filename hits, date folder hits, and title/location tokens.
        let mut votes: HashMap<PathBuf, f64> = HashMap::new();
        let mut strong_filename_hits: HashMap<PathBuf, usize> = HashMap::new();

        // Signal A: Preserved RawFileName / PreservedFileName hits (from Lightroom XMP).
        for meta in photo_metas.values() {
            let Some(preserved) = &meta.preserved_file_name else {
                continue;
            };
            let lower = preserved.to_lowercase();
            let stem = Path::new(&lower)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_owned();
            let capture_year = meta.parsed_date().map(|d| d.year());
            let capture_date = meta.parsed_date();

            let mut matched_indices: Vec<usize> =
                self.by_filename.get(&lower).cloned().unwrap_or_default();
            if matched_indices.is_empty() && !stem.is_empty() {
                matched_indices = self.by_stem.get(&stem).cloned().unwrap_or_default();
            }

            // Filter by year if we know the capture year or target years.
            let year_filtered: Vec<usize> = matched_indices
                .iter()
                .copied()
                .filter(|&idx| {
                    let asset = &self.assets[idx];
                    match (capture_year, asset.path_year) {
                        (Some(cy), Some(ay)) => (cy - ay).abs() <= 1,
                        (None, Some(ay)) if !target_years.is_empty() => target_years.contains(&ay),
                        _ => true,
                    }
                })
                .collect();
            let active = if year_filtered.is_empty() {
                &matched_indices
            } else {
                &year_filtered
            };

            let matching_roots: HashSet<PathBuf> = active
                .iter()
                .map(|&idx| self.assets[idx].album_root.clone())
                .collect();
            if matching_roots.is_empty() {
                continue;
            }
            let base_weight = 12.0 / (matching_roots.len() as f64).sqrt();
            for &idx in active {
                let asset = &self.assets[idx];
                let mut w = base_weight;
                if let (Some(cd), Some(ad)) = (capture_date, asset.path_date) {
                    let delta = (cd - ad).num_days().abs();
                    if delta <= 1 {
                        w *= 2.0;
                    } else if delta > 45 {
                        w *= 0.15;
                    }
                }
                if asset.has_recipe {
                    w *= 1.3;
                }
                *votes.entry(asset.album_root.clone()).or_default() += w;
                if active.len() <= 2 {
                    *strong_filename_hits
                        .entry(asset.album_root.clone())
                        .or_default() += 1;
                }
            }
        }

        // Signal B: Exact trip date folder matches.
        if let Some((min_d, max_d)) = trip_date_range {
            let start = min_d - ChronoDuration::days(1);
            let end = max_d + ChronoDuration::days(1);
            let mut d = start;
            while d <= end {
                if let Some(dirs) = self.dirs_by_date.get(&d) {
                    for dir in dirs {
                        let root = infer_album_root(dir);
                        let is_mobil = is_mobil_path(&root);
                        *votes.entry(root).or_default() += if is_mobil { 6.0 } else { 18.0 };
                    }
                }
                d += ChronoDuration::days(1);
            }
        }

        // Signal C: Folder name similarity with story title, subtitle, and location
        // (tokenized separately so long titles never truncate `location` at 120 chars).
        let mut story_tokens = normalized_tokens(&story.title);
        story_tokens.extend(normalized_tokens(&story.subtitle));
        if let Some(loc) = story.location.as_deref() {
            story_tokens.extend(normalized_tokens(loc));
        }
        let mut token_matched_roots: HashSet<PathBuf> = HashSet::new();
        for &year in &target_years {
            if let Some(roots) = self.album_roots_by_year.get(&year) {
                for root in roots {
                    if is_mobil_path(root) {
                        if let Some((min_d, max_d)) = trip_date_range
                            && let Some(m) = extract_mobil_year_month(root)
                            && m >= (min_d.year(), min_d.month())
                            && m <= (max_d.year(), max_d.month())
                        {
                            *votes.entry(root.clone()).or_default() += 8.0;
                        }
                        continue;
                    }
                    let root_str = root.to_string_lossy();
                    let root_tokens = normalized_tokens(&root_str);
                    let overlap = token_overlap_score(&story_tokens, &root_tokens);
                    if overlap > 0.0 {
                        *votes.entry(root.clone()).or_default() += overlap * 25.0;
                        if overlap >= 0.45 {
                            token_matched_roots.insert(root.clone());
                        }
                    }
                    // Also check year/month folders like `2014/06/...` when subtitle or dates match month.
                    if let Some((min_d, max_d)) = trip_date_range
                        && let Some(m) = extract_year_month_from_path(root)
                        && m >= (min_d.year(), min_d.month())
                        && m <= (max_d.year(), max_d.month())
                    {
                        *votes.entry(root.clone()).or_default() += 14.0;
                    }
                }
            }
        }
        // Also scan undated albums (path_year == None) for strong title/location matches.
        for (root, indices) in &self.by_album_root {
            if is_mobil_path(root)
                || indices
                    .first()
                    .is_some_and(|&i| self.assets[i].path_year.is_some())
            {
                continue;
            }
            let root_tokens = normalized_tokens(&root.to_string_lossy());
            let overlap = token_overlap_score(&story_tokens, &root_tokens);
            if overlap >= 0.45 {
                *votes.entry(root.clone()).or_default() += overlap * 25.0;
                token_matched_roots.insert(root.clone());
            }
        }

        // Strongly penalize (or drop weak) albums whose dated subfolder range is disjoint (> 14 days)
        // from the story's detected trip date cluster, while preserving albums backed by strong
        // unique filename hits or strong title token overlap (e.g. import-dated folders or multi-month stories).
        if let Some((trip_min, trip_max)) = trip_date_range {
            let win_start = trip_min - ChronoDuration::days(14);
            let win_end = trip_max + ChronoDuration::days(14);
            let mut adjusted: HashMap<PathBuf, f64> = HashMap::with_capacity(votes.len());
            for (root, score) in votes {
                let disjoint = self
                    .album_date_ranges
                    .get(&root)
                    .is_some_and(|(a_min, a_max)| *a_max < win_start || *a_min > win_end);
                if disjoint {
                    let unique_hits = strong_filename_hits.get(&root).copied().unwrap_or(0);
                    let title_hit = token_matched_roots.contains(&root);
                    if unique_hits >= 3 || title_hit {
                        adjusted.insert(root, score * 0.55);
                    }
                } else {
                    adjusted.insert(root, score);
                }
            }
            votes = adjusted;
        }

        // Rank album roots.
        let mut ranked: Vec<(PathBuf, f64)> = votes.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut selected_roots: BTreeSet<PathBuf> = BTreeSet::new();
        let mut story_source_dirs: Vec<PathBuf> = Vec::new();
        if let Some((best_root, best_score)) = ranked.first() {
            let threshold = (best_score * 0.35).max(12.0);
            selected_roots.insert(best_root.clone());
            story_source_dirs.push(self.library_root.join(best_root));
            for (root, score) in ranked.iter().skip(1) {
                if *score >= threshold && selected_roots.len() < 16 {
                    selected_roots.insert(root.clone());
                    if !is_mobil_path(root) && story_source_dirs.len() < 3 {
                        story_source_dirs.push(self.library_root.join(root));
                    }
                }
            }
        }

        // Always include date-matched `mobil/` folders (both daily `mobil/YYYY/YYYY-MM-DD`
        // and monthly `mobil/YYYY/MM`) and any non-mobil folder with exact trip dates.
        if let Some((min_d, max_d)) = trip_date_range {
            let mut d = min_d - ChronoDuration::days(1);
            let end = max_d + ChronoDuration::days(1);
            while d <= end {
                if let Some(dirs) = self.dirs_by_date.get(&d) {
                    for dir in dirs {
                        selected_roots.insert(infer_album_root(dir));
                    }
                }
                d += ChronoDuration::days(1);
            }
            for year in min_d.year()..=max_d.year() {
                if let Some(roots) = self.album_roots_by_year.get(&year) {
                    for root in roots {
                        if is_mobil_path(root)
                            && let Some(m) = extract_mobil_year_month(root)
                            && m >= (min_d.year(), min_d.month())
                            && m <= (max_d.year(), max_d.month())
                        {
                            selected_roots.insert(root.clone());
                        }
                    }
                }
            }
        }

        // Fallback: if nothing scored at all, include all album roots in target_years.
        if selected_roots.is_empty() {
            for &year in &target_years {
                if let Some(roots) = self.album_roots_by_year.get(&year) {
                    for root in roots {
                        if !is_mobil_path(root) {
                            selected_roots.insert(root.clone());
                        }
                    }
                }
            }
        }

        // Collect all candidate asset indices across selected_roots.
        let mut candidate_set: BTreeSet<usize> = BTreeSet::new();
        for root in &selected_roots {
            if let Some(indices) = self.by_album_root.get(root) {
                candidate_set.extend(indices.iter().copied());
            }
        }

        // Also include exact `preserved_file_name` matches when date-compatible
        // (or when uniquely matching <= 2 assets across the catalog).
        for meta in photo_metas.values() {
            if let Some(preserved) = &meta.preserved_file_name {
                let lower = preserved.to_lowercase();
                if let Some(indices) = self.by_filename.get(&lower) {
                    let unique_match = indices.len() <= 2;
                    for &idx in indices {
                        let asset = &self.assets[idx];
                        let date_ok = unique_match
                            || if let Some((trip_min, trip_max)) = trip_date_range {
                                let win_start = trip_min - ChronoDuration::days(14);
                                let win_end = trip_max + ChronoDuration::days(14);
                                match self.album_date_ranges.get(&asset.album_root) {
                                    Some((a_min, a_max)) => {
                                        *a_max >= win_start && *a_min <= win_end
                                    }
                                    None => match (
                                        meta.parsed_date().map(|d| d.year()),
                                        asset.path_year,
                                    ) {
                                        (Some(cy), Some(ay)) => (cy - ay).abs() <= 1,
                                        _ => true,
                                    },
                                }
                            } else {
                                match (meta.parsed_date().map(|d| d.year()), asset.path_year) {
                                    (Some(cy), Some(ay)) => (cy - ay).abs() <= 1,
                                    _ => true,
                                }
                            };
                        if date_ok {
                            candidate_set.insert(idx);
                        }
                    }
                }
            }
        }

        let candidate_indices: Vec<usize> = candidate_set.into_iter().collect();

        ScopedCandidates {
            ranked_album_roots: ranked.into_iter().take(10).collect(),
            story_source_dirs,
            candidate_indices,
            trip_date_range,
        }
    }
}

/// Header-only EXIF/XMP reader for a single catalog file.
///
/// Checks tiny adjacent `.xmp`/`.XMP` sidecars first (bounded to 512 KiB) for
/// capture timestamp + exposure fields, and falls back to streaming `Seek`-based
/// `kamadak-exif` over `BufReader<File>` (which skips pixel payloads without
/// reading them, works on iOS HEIC and RAWs whose EXIF lives past 256 KiB, and
/// strictly honors `AGENTS.md` §4).
pub fn read_catalog_file_exif(path: &Path) -> CatalogFileExif {
    let mut info = read_adjacent_xmp_exif(path);
    if info.capture_datetime.is_some()
        && info.focal_length_mm.is_some()
        && info.iso.is_some()
        && info.exposure_seconds.is_some()
    {
        return info;
    }

    let Ok(file) = fs::File::open(path) else {
        return info;
    };
    let mut reader = BufReader::new(file);
    if let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) {
        if info.capture_datetime.is_none()
            && let Some(field) = exif
                .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
                .or_else(|| exif.get_field(exif::Tag::DateTimeDigitized, exif::In::PRIMARY))
        {
            let raw = field.display_value().to_string();
            if let Some(norm) = normalize_exif_datetime(&raw) {
                info.capture_datetime =
                    NaiveDateTime::parse_from_str(&norm, "%Y-%m-%d %H:%M:%S").ok();
            }
        }
        if info.camera_model.is_none()
            && let Some(field) = exif.get_field(exif::Tag::Model, exif::In::PRIMARY)
        {
            let s = field
                .display_value()
                .to_string()
                .trim()
                .trim_matches('"')
                .trim()
                .to_owned();
            if !s.is_empty() {
                info.camera_model = Some(s);
            }
        }
        if info.focal_length_mm.is_none()
            && let Some(field) = exif.get_field(exif::Tag::FocalLength, exif::In::PRIMARY)
            && let exif::Value::Rational(ref r) = field.value
            && let Some(first) = r.first()
            && first.denom != 0
        {
            info.focal_length_mm = Some(first.to_f64());
        }
        if info.aperture.is_none()
            && let Some(field) = exif.get_field(exif::Tag::FNumber, exif::In::PRIMARY)
            && let exif::Value::Rational(ref r) = field.value
            && let Some(first) = r.first()
            && first.denom != 0
        {
            info.aperture = Some(first.to_f64());
        }
        if info.exposure_seconds.is_none()
            && let Some(field) = exif.get_field(exif::Tag::ExposureTime, exif::In::PRIMARY)
            && let exif::Value::Rational(ref r) = field.value
            && let Some(first) = r.first()
            && first.denom != 0
        {
            info.exposure_seconds = Some(first.to_f64());
        }
        if info.iso.is_none()
            && let Some(field) =
                exif.get_field(exif::Tag::PhotographicSensitivity, exif::In::PRIMARY)
            && let Some(v) = field.value.get_uint(0)
        {
            info.iso = Some(v);
        }
    }

    info
}

fn read_adjacent_xmp_exif(path: &Path) -> CatalogFileExif {
    const MAX_XMP_BYTES: u64 = 512 * 1024;
    let mut info = CatalogFileExif::default();
    let mut app_lower = path.as_os_str().to_os_string();
    app_lower.push(".xmp");
    let mut app_upper = path.as_os_str().to_os_string();
    app_upper.push(".XMP");
    let candidates = [
        PathBuf::from(app_lower),
        PathBuf::from(app_upper),
        path.with_extension("xmp"),
        path.with_extension("XMP"),
    ];
    for xmp_path in candidates {
        let Ok(file) = fs::File::open(&xmp_path) else {
            continue;
        };
        let mut buf = Vec::with_capacity(16 * 1024);
        if file.take(MAX_XMP_BYTES).read_to_end(&mut buf).is_err() || buf.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        if info.capture_datetime.is_none() {
            for key in [
                "exif:DateTimeOriginal",
                "xmp:CreateDate",
                "photoshop:DateCreated",
            ] {
                if let Some(val) = extract_xmp_field(&text, key)
                    && let Some(norm) = normalize_exif_datetime(val)
                    && let Ok(dt) = NaiveDateTime::parse_from_str(&norm, "%Y-%m-%d %H:%M:%S")
                {
                    info.capture_datetime = Some(dt);
                    break;
                }
            }
        }
        if info.camera_model.is_none()
            && let Some(val) = extract_xmp_field(&text, "tiff:Model")
        {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                info.camera_model = Some(trimmed.to_owned());
            }
        }
        if info.focal_length_mm.is_none()
            && let Some(val) = extract_xmp_field(&text, "exif:FocalLength")
        {
            info.focal_length_mm = parse_xmp_rational(val);
        }
        if info.aperture.is_none()
            && let Some(val) = extract_xmp_field(&text, "exif:FNumber")
        {
            info.aperture = parse_xmp_rational(val);
        }
        if info.exposure_seconds.is_none()
            && let Some(val) = extract_xmp_field(&text, "exif:ExposureTime")
        {
            info.exposure_seconds = parse_xmp_rational(val);
        }
        if info.iso.is_none() {
            info.iso = extract_xmp_seq_first(&text, "exif:ISOSpeedRatings")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .or_else(|| {
                    extract_xmp_field(&text, "exif:ISOSpeedRatings")
                        .and_then(|v| v.trim().parse::<u32>().ok())
                });
        }
        if info.capture_datetime.is_some() {
            break;
        }
    }
    info
}

fn extract_xmp_field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let attr = format!("{name}=\"");
    if let Some(pos) = text.find(&attr) {
        let rest = &text[pos + attr.len()..];
        if let Some(end) = rest.find('"') {
            return Some(&rest[..end]);
        }
    }
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    if let Some(pos) = text.find(&open) {
        let rest = &text[pos + open.len()..];
        if let Some(end) = rest.find(&close) {
            return Some(rest[..end].trim());
        }
    }
    None
}

fn extract_xmp_seq_first<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let pos = text.find(&open)?;
    let rest = &text[pos + open.len()..];
    let block_end = rest.find(&close)?;
    let block = &rest[..block_end];
    let li_pos = block.find("<rdf:li>")?;
    let li_rest = &block[li_pos + "<rdf:li>".len()..];
    let li_end = li_rest.find("</rdf:li>")?;
    Some(li_rest[..li_end].trim())
}

fn parse_xmp_rational(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let val = if let Some((num, den)) = trimmed.split_once('/') {
        let n: f64 = num.trim().parse().ok()?;
        let d: f64 = den.trim().parse().ok()?;
        if n.is_finite() && d.is_finite() && d.abs() > f64::EPSILON {
            n / d
        } else {
            return None;
        }
    } else {
        trimmed.parse::<f64>().ok()?
    };
    if val.is_finite() && val > 0.0 {
        Some(val)
    } else {
        None
    }
}

fn infer_album_root(dir_rel: &Path) -> PathBuf {
    let comps: Vec<String> = dir_rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if comps.is_empty() {
        return PathBuf::new();
    }
    // `mobil/YYYY/YYYY-MM-DD` -> keep daily folder granularity so we don't scoop whole year of phone pics
    if comps[0].eq_ignore_ascii_case("mobil") {
        return dir_rel.to_path_buf();
    }
    // `YYYY/<Trip>/<YYYY-MM-DD>` or `YYYY/<Trip>/...` where `<Trip>` is not a 2-digit month
    if comps.len() >= 2 && is_four_digit_year(&comps[0]) && !is_two_digit_month(&comps[1]) {
        return PathBuf::from(&comps[0]).join(&comps[1]);
    }
    dir_rel.to_path_buf()
}

fn is_mobil_path(path: &Path) -> bool {
    path.components().next().is_some_and(|c| match c {
        Component::Normal(os) => os.to_string_lossy().eq_ignore_ascii_case("mobil"),
        _ => false,
    })
}

fn is_four_digit_year(s: &str) -> bool {
    s.len() == 4
        && s.bytes().all(|b| b.is_ascii_digit())
        && matches!(s.parse::<i32>(), Ok(1990..=2035))
}

fn is_two_digit_month(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()) && matches!(s.parse::<u32>(), Ok(1..=12))
}

fn extract_path_year_and_date(dir_rel: &Path) -> (Option<i32>, Option<NaiveDate>) {
    let comps: Vec<String> = dir_rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let mut year: Option<i32> = None;
    let mut date: Option<NaiveDate> = None;

    for c in &comps {
        if year.is_none() && is_four_digit_year(c) {
            year = c.parse().ok();
        }
        if let Some(prefix) = c.get(..10)
            && let Ok(d) = NaiveDate::parse_from_str(prefix, "%Y-%m-%d")
        {
            date = Some(d);
            year.get_or_insert(d.year());
        }
    }

    // Handle `YYYY/MM/DD/...` layout (e.g. `2014/06/29/Olaszország 2014`)
    if date.is_none()
        && comps.len() >= 3
        && is_four_digit_year(&comps[0])
        && is_two_digit_month(&comps[1])
        && comps[2].len() == 2
        && let (Ok(y), Ok(m), Ok(d)) = (
            comps[0].parse::<i32>(),
            comps[1].parse::<u32>(),
            comps[2].parse::<u32>(),
        )
    {
        date = NaiveDate::from_ymd_opt(y, m, d);
    }

    (year, date)
}

fn extract_year_month_from_path(dir_rel: &Path) -> Option<(i32, u32)> {
    let comps: Vec<String> = dir_rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if comps.len() >= 2 && is_four_digit_year(&comps[0]) && is_two_digit_month(&comps[1]) {
        return Some((comps[0].parse().ok()?, comps[1].parse().ok()?));
    }
    None
}

fn extract_mobil_year_month(dir_rel: &Path) -> Option<(i32, u32)> {
    let comps: Vec<String> = dir_rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if comps.len() >= 3
        && comps[0].eq_ignore_ascii_case("mobil")
        && is_four_digit_year(&comps[1])
        && is_two_digit_month(&comps[2])
    {
        return Some((comps[1].parse().ok()?, comps[2].parse().ok()?));
    }
    None
}

/// Finds the densest <= 45-day window containing the majority of capture dates
/// so a single photo with a bogus EXIF date (e.g. 1970 or wrong camera clock)
/// doesn't blow up the trip date range. Breaks ties in favor of the tightest
/// span and avoids treating a lone disparate date as an authoritative cluster.
fn dominant_date_cluster(sorted_dates: &[NaiveDate]) -> Option<(NaiveDate, NaiveDate)> {
    if sorted_dates.is_empty() {
        return None;
    }
    let mut best_start = 0usize;
    let mut best_end = 0usize;
    let mut best_span = i64::MAX;
    let mut right = 0usize;
    for left in 0..sorted_dates.len() {
        while right + 1 < sorted_dates.len()
            && (sorted_dates[right + 1] - sorted_dates[left]).num_days() <= 45
        {
            right += 1;
        }
        let count = right - left + 1;
        let best_count = best_end - best_start + 1;
        let span = (sorted_dates[right] - sorted_dates[left]).num_days();
        if count > best_count || (count == best_count && span < best_span) {
            best_start = left;
            best_end = right;
            best_span = span;
        }
    }
    if sorted_dates.len() >= 2 && best_end == best_start {
        return None;
    }
    Some((sorted_dates[best_start], sorted_dates[best_end]))
}

fn extract_years_from_text(text: &str) -> Vec<i32> {
    let mut years = Vec::new();
    for tok in text.split(|c: char| !c.is_ascii_digit()) {
        if is_four_digit_year(tok)
            && let Ok(y) = tok.parse::<i32>()
        {
            years.push(y);
        }
    }
    years
}

fn normalized_tokens(text: &str) -> BTreeSet<String> {
    let slug = slugify_title(text);
    let stop: HashSet<&str> = [
        "es",
        "the",
        "and",
        "of",
        "in",
        "to",
        "a",
        "az",
        "tura",
        "tour",
        "story",
        "januar",
        "februar",
        "marcius",
        "aprilis",
        "majus",
        "junius",
        "julius",
        "augusztus",
        "szeptember",
        "oktober",
        "november",
        "december",
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
    ]
    .into_iter()
    .collect();
    slug.split('-')
        .filter(|t| t.len() >= 2 && !stop.contains(t) && !is_four_digit_year(t))
        .map(str::to_owned)
        .collect()
}

fn token_overlap_score(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut hits = 0.0;
    for ta in a {
        if b.contains(ta) {
            hits += 1.0;
        } else if ta.len() >= 4
            && b.iter()
                .any(|tb| tb.len() >= 4 && (tb.starts_with(ta) || ta.starts_with(tb)))
        {
            hits += 0.6;
        }
    }
    let denom = (a.len().min(b.len()) as f64).max(1.0);
    (hits / denom).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn infers_album_roots_across_all_library_layouts() {
        assert_eq!(
            infer_album_root(Path::new("2025/Outer Banks/2025-08-16")),
            PathBuf::from("2025/Outer Banks")
        );
        assert_eq!(
            infer_album_root(Path::new("2017/Nordkapp/Nordkapp")),
            PathBuf::from("2017/Nordkapp")
        );
        assert_eq!(
            infer_album_root(Path::new("2014/06/29/Olaszország 2014")),
            PathBuf::from("2014/06/29/Olaszország 2014")
        );
        assert_eq!(
            infer_album_root(Path::new("mobil/2025/2025-08-16")),
            PathBuf::from("mobil/2025/2025-08-16")
        );
    }

    #[test]
    fn dominant_date_cluster_ignores_single_outlier() {
        let dates = vec![
            NaiveDate::from_ymd_opt(2019, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 8, 16).unwrap(),
            NaiveDate::from_ymd_opt(2025, 8, 17).unwrap(),
            NaiveDate::from_ymd_opt(2025, 8, 20).unwrap(),
        ];
        assert_eq!(
            dominant_date_cluster(&dates),
            Some((
                NaiveDate::from_ymd_opt(2025, 8, 16).unwrap(),
                NaiveDate::from_ymd_opt(2025, 8, 20).unwrap(),
            ))
        );
    }

    #[test]
    fn reads_xmp_sidecar_datetime_and_seq_iso() {
        let dir = tempfile::tempdir().unwrap();
        let raw_path = dir.path().join("IMG_0001.CR3");
        let xmp_path = dir.path().join("IMG_0001.xmp");
        fs::write(&raw_path, b"").unwrap();
        fs::write(
            &xmp_path,
            r#"<x:xmpmeta><rdf:Description exif:DateTimeOriginal="2023-08-16T14:22:10" exif:FocalLength="35/1" exif:FNumber="28/10" exif:ExposureTime="1/250"><exif:ISOSpeedRatings><rdf:Seq><rdf:li>400</rdf:li></rdf:Seq></exif:ISOSpeedRatings></rdf:Description></x:xmpmeta>"#,
        )
        .unwrap();
        let exif = read_catalog_file_exif(&raw_path);
        assert_eq!(
            exif.capture_datetime,
            NaiveDateTime::parse_from_str("2023-08-16 14:22:10", "%Y-%m-%d %H:%M:%S").ok()
        );
        assert_eq!(exif.iso, Some(400));
        assert_eq!(exif.focal_length_mm, Some(35.0));
        assert_eq!(exif.aperture, Some(2.8));
    }
}
