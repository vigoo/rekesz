//! One-click **Draft Story from Selection / Folders** engine.
//!
//! Reads header-first capture timestamps, GPS coordinates, and dimensions in a
//! single file open per photo (`AGENTS.md` §4), sorts chronologically, groups
//! by calendar day into `Heading` + `PhotoGroup` sections (splitting time gaps
//! above `split_gap_hours` or spatial jumps above `split_gap_km`), selects a
//! landscape cover candidate, and optionally seeds daily [`StoryBlock::Map`]
//! blocks from clustered photo GPS coordinates.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDate};

use crate::{
    catalog,
    metadata::{GeoCoordinate, file_header_meta_single_open, file_time_and_gps},
    scheduler::{ResourceBroker, ResourceKind, TaskPriority, TrackedTaskKind, TrackedTaskStatus},
};

use super::{
    MapStop, PhotoGroupItem, PhotoGroupLayout, RouteProfile, Story, StoryBlock, StoryMediaRef,
    StorySource, StoryTheme, unique_slug,
};

/// Maximum number of photos placed into a single auto-drafted photo group
/// (matching Exposure's crisp 9–12 photo rhythm).
pub const MAX_PHOTOS_PER_GROUP: usize = 9;

/// Already-known per-photo metadata (e.g. from the Main Grid's metadata loader
/// and thumbnail cache) so Auto-Draft avoids redundant disk header opens.
#[derive(Clone, Debug, Default)]
pub struct DraftPreloadedMeta {
    pub capture_time: Option<SystemTime>,
    pub gps: Option<GeoCoordinate>,
    pub dimensions: Option<(u32, u32)>,
}

/// Configuration for automatic story drafting.
#[derive(Clone, Debug)]
pub struct DraftStoryOptions {
    pub title: String,
    pub theme: Option<StoryTheme>,
    pub include_daily_maps: bool,
    pub split_gap_hours: u64,
    pub split_gap_km: f64,
    pub max_photos_per_group: usize,
}

impl Default for DraftStoryOptions {
    fn default() -> Self {
        Self {
            title: "Untitled Story".to_owned(),
            theme: None,
            include_daily_maps: true,
            split_gap_hours: 2,
            split_gap_km: 10.0,
            max_photos_per_group: MAX_PHOTOS_PER_GROUP,
        }
    }
}

#[derive(Clone, Debug)]
struct CandidateMeta {
    path: PathBuf,
    asset_id: i64,
    capture_time: Option<SystemTime>,
    day: Option<NaiveDate>,
    gps: Option<GeoCoordinate>,
    dimensions: Option<(u32, u32)>,
}

/// Shared runtime handles for story auto-drafting.
pub struct DraftStoryRuntime<'a> {
    pub library_root: &'a Path,
    pub broker: &'a ResourceBroker,
    pub cancel: &'a Arc<AtomicBool>,
}

/// Builds a draft [`Story`] from a slice of library photo paths.
///
/// Honors `AGENTS.md`: acquires `ResourceBroker` `DiskIo` permits in bounded
/// batches at [`TaskPriority::UserBatch`], tracks cancellable work via a RAII
/// `TaskGuard`, checks `cancel` between files, and opens each photo file at
/// most once for header metadata.
pub fn draft_story_from_paths(
    library_root: &Path,
    paths: &[PathBuf],
    sources: Vec<StorySource>,
    options: DraftStoryOptions,
    broker: &ResourceBroker,
    cancel: &Arc<AtomicBool>,
) -> Result<Story> {
    let empty = HashMap::new();
    let rt = DraftStoryRuntime {
        library_root,
        broker,
        cancel,
    };
    let (story, _) =
        draft_story_from_paths_with_progress(&rt, paths, sources, options, &empty, |_, _, _| {})?;
    Ok(story)
}

/// Variant of [`draft_story_from_paths`] that reuses caller-cached metadata,
/// emits live progress updates, and returns the resolved `(asset_id -> path)`
/// map so callers can open the story immediately without re-querying SQLite.
pub fn draft_story_from_paths_with_progress<F>(
    rt: &DraftStoryRuntime<'_>,
    paths: &[PathBuf],
    sources: Vec<StorySource>,
    options: DraftStoryOptions,
    preloaded: &HashMap<PathBuf, DraftPreloadedMeta>,
    mut on_progress: F,
) -> Result<(Story, HashMap<i64, PathBuf>)>
where
    F: FnMut(usize, usize, &str),
{
    let library_root = rt.library_root;
    let broker = rt.broker;
    let cancel = rt.cancel;
    let title = if options.title.trim().is_empty() {
        "Untitled Story".to_owned()
    } else {
        options.title.trim().to_owned()
    };

    let task = broker.track_task(
        TrackedTaskKind::StoryBuild,
        format!("Drafting story: {title}"),
        TaskPriority::UserBatch,
        TrackedTaskStatus::Running,
        Some(Arc::clone(cancel)),
    );

    // Deduplicate input paths while preserving caller order as tiebreaker.
    let mut unique_paths = Vec::with_capacity(paths.len());
    let mut seen = HashSet::with_capacity(paths.len());
    for p in paths {
        if seen.insert(p.clone()) {
            unique_paths.push(p.clone());
        }
    }

    if unique_paths.is_empty() {
        bail!("select at least one photo to draft a story");
    }

    let total = unique_paths.len();
    on_progress(0, total, "Registering album photos in catalog…");

    // Best-effort asset registration skips symlinks/deleted files instead of
    // aborting the entire draft on one stale entry.
    let asset_ids = {
        let _io = broker
            .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancel)
            .context("story draft cancelled")?;
        catalog::stories::ensure_asset_ids_best_effort(library_root, &unique_paths)?
    };

    let mut id_to_path: HashMap<i64, PathBuf> = HashMap::with_capacity(asset_ids.len());
    for (p, &id) in &asset_ids {
        id_to_path.insert(id, p.clone());
    }

    // Single-open header metadata pass in small permit-bounded batches.
    // Reuses already-loaded capture_time/gps/dimensions when present so
    // already-opened albums draft almost instantaneously.
    let mut candidates = Vec::with_capacity(asset_ids.len());
    let mut processed = 0usize;
    for chunk in unique_paths.chunks(8) {
        if cancel.load(Ordering::Acquire) {
            bail!("story draft cancelled");
        }
        let needs_disk = chunk.iter().any(|p| {
            asset_ids.contains_key(p)
                && preloaded
                    .get(p)
                    .is_none_or(|m| m.capture_time.is_none() || m.dimensions.is_none())
        });
        let _io = if needs_disk {
            Some(
                broker
                    .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancel)
                    .context("story draft cancelled")?,
            )
        } else {
            None
        };
        for path in chunk {
            if cancel.load(Ordering::Acquire) {
                bail!("story draft cancelled");
            }
            processed += 1;
            let Some(&asset_id) = asset_ids.get(path) else {
                continue;
            };
            let (effective_time, gps, dimensions) = if let Some(cached) = preloaded.get(path)
                && cached.capture_time.is_some()
                && cached.dimensions.is_some()
            {
                (cached.capture_time, cached.gps, cached.dimensions)
            } else {
                let (t, g, d) = file_header_meta_single_open(path);
                if let Some(cached) = preloaded.get(path) {
                    (
                        cached.capture_time.or(t),
                        cached.gps.or(g),
                        cached.dimensions.or(d),
                    )
                } else {
                    (t, g, d)
                }
            };
            let day = effective_time.map(|t| DateTime::<Local>::from(t).date_naive());
            candidates.push(CandidateMeta {
                path: path.clone(),
                asset_id,
                capture_time: effective_time,
                day,
                gps,
                dimensions,
            });
        }
        let label = format!("Reading photo metadata ({processed}/{total})…");
        task.set_label(format!("Drafting {title} ({processed}/{total})"));
        on_progress(processed, total, &label);
    }

    if candidates.is_empty() {
        bail!("none of the selected files are valid library images");
    }

    // Sort chronologically (timestamp first, then path for deterministic ties).
    candidates.sort_by(|a, b| {
        a.capture_time
            .cmp(&b.capture_time)
            .then_with(|| a.path.cmp(&b.path))
    });

    // Pick a strong landscape cover candidate (highest area among landscape photos),
    // falling back to the first photo.
    let cover_asset_id = candidates
        .iter()
        .filter(|c| c.dimensions.is_some_and(|(w, h)| w >= h))
        .max_by_key(|c| {
            c.dimensions
                .map_or(0u64, |(w, h)| u64::from(w) * u64::from(h))
        })
        .or_else(|| candidates.first())
        .map(|c| c.asset_id);

    // Group chronologically by capture day; keep undated photos last so dated
    // days always start at "Day 1".
    let mut dated_days: BTreeMap<NaiveDate, Vec<CandidateMeta>> = BTreeMap::new();
    let mut undated: Vec<CandidateMeta> = Vec::new();
    for cand in candidates {
        match cand.day {
            Some(day) => dated_days.entry(day).or_default().push(cand),
            None => undated.push(cand),
        }
    }

    let gap_secs = options.split_gap_hours.max(1).saturating_mul(3600);
    let gap_km = options.split_gap_km.max(0.5);
    let max_per_group = options.max_photos_per_group.clamp(3, 18);

    let taken = {
        let _io = broker
            .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancel)
            .context("story draft cancelled")?;
        catalog::stories::taken_slugs(library_root, None).unwrap_or_default()
    };

    // Normalize and filter valid library-absolute sources.
    let normalized_sources: Vec<StorySource> = sources
        .into_iter()
        .filter_map(|s| {
            catalog::stories::validate_story_source_dir(library_root, &s.directory)
                .ok()
                .map(|directory| StorySource {
                    directory,
                    default_selection_name: s.default_selection_name,
                })
        })
        .collect();

    let mut story = Story::new_draft(&title);
    story.slug = unique_slug(&title, &taken);
    story.theme = options.theme;
    story.cover_asset_id = cover_asset_id;
    story.sources = normalized_sources;
    story.published_at = dated_days
        .keys()
        .next()
        .map(|d| d.format("%Y-%m-%d").to_string());

    // Derive overall story centroid from the first GPS-tagged photo (if any).
    if let Some(first_gps) = dated_days
        .values()
        .flat_map(|v| v.iter())
        .chain(undated.iter())
        .find_map(|c| c.gps)
    {
        story.location_lat = Some(first_gps.latitude());
        story.location_lon = Some(first_gps.longitude());
    }

    let multi_day = dated_days.len() > 1;
    let mut sections: Vec<(String, Vec<CandidateMeta>)> = dated_days
        .into_iter()
        .enumerate()
        .map(|(day_idx, (date, photos))| {
            let heading = if multi_day {
                format!("Day {} — {}", day_idx + 1, date.format("%Y-%m-%d"))
            } else {
                date.format("%Y-%m-%d").to_string()
            };
            (heading, photos)
        })
        .collect();
    if !undated.is_empty() {
        let label = if sections.is_empty() {
            "Section 1".to_owned()
        } else {
            "Undated Photos".to_owned()
        };
        sections.push((label, undated));
    }

    for (heading, day_photos) in sections {
        story.blocks.push(StoryBlock::new_heading(heading));

        if options.include_daily_maps {
            let stops = extract_clustered_stops(&day_photos, 3.0, 8);
            if stops.len() >= 2 {
                story
                    .blocks
                    .push(StoryBlock::new_road_map(stops, RouteProfile::Driving));
            }
        }

        // Split photos within the day into PhotoGroups on time or spatial gaps.
        let mut current_group: Vec<PhotoGroupItem> = Vec::new();
        let mut prev: Option<&CandidateMeta> = None;

        for photo in &day_photos {
            let should_split = if let Some(p) = prev {
                let time_jump = match (p.capture_time, photo.capture_time) {
                    (Some(t1), Some(t2)) => {
                        t2.duration_since(t1).is_ok_and(|d| d.as_secs() >= gap_secs)
                    }
                    _ => false,
                };
                let dist_jump = match (p.gps, photo.gps) {
                    (Some(g1), Some(g2)) => {
                        haversine_km(g1.latitude(), g1.longitude(), g2.latitude(), g2.longitude())
                            >= gap_km
                    }
                    _ => false,
                };
                time_jump || dist_jump || current_group.len() >= max_per_group
            } else {
                false
            };

            if should_split && !current_group.is_empty() {
                story.blocks.push(StoryBlock::new_photo_group(
                    PhotoGroupLayout::Justified,
                    std::mem::take(&mut current_group),
                ));
            }

            current_group.push(PhotoGroupItem {
                media: StoryMediaRef::LibraryAsset {
                    asset_id: photo.asset_id,
                },
                full_row: false,
                caption: None,
                alt: None,
            });
            prev = Some(photo);
        }

        if !current_group.is_empty() {
            story.blocks.push(StoryBlock::new_photo_group(
                PhotoGroupLayout::Justified,
                current_group,
            ));
        }
    }

    Ok((story, id_to_path))
}

/// Extracts ordered distinct GPS stops separated by at least `min_sep_km`
/// (up to `max_stops`) from chronologically ordered candidates.
fn extract_clustered_stops(
    candidates: &[CandidateMeta],
    min_sep_km: f64,
    max_stops: usize,
) -> Vec<MapStop> {
    let mut stops: Vec<MapStop> = Vec::new();
    let mut last_coord: Option<(f64, f64)> = None;

    for cand in candidates {
        let Some(gps) = cand.gps else {
            continue;
        };
        let lat = gps.latitude();
        let lon = gps.longitude();
        let far_enough =
            last_coord.is_none_or(|(plat, plon)| haversine_km(plat, plon, lat, lon) >= min_sep_km);
        if far_enough {
            let idx = stops.len() + 1;
            stops.push(MapStop {
                label: format!("Stop {idx} ({lat:.4}, {lon:.4})"),
                lat: Some(lat),
                lon: Some(lon),
            });
            last_coord = Some((lat, lon));
            if stops.len() >= max_stops {
                break;
            }
        }
    }
    stops
}

/// Extracts ordered GPS stops from arbitrary photo paths (reused by Stage 5's
/// `"Seed from Section Photos"` map action), holding `ResourceKind::DiskIo` in
/// small batches and checking `cancel` between files.
pub fn extract_gps_stops_from_paths_cancellable(
    paths: &[PathBuf],
    min_sep_km: f64,
    max_stops: usize,
    broker: &ResourceBroker,
    cancel: &AtomicBool,
) -> Result<Vec<MapStop>> {
    let mut items: Vec<(Option<SystemTime>, PathBuf, GeoCoordinate)> = Vec::new();
    for chunk in paths.chunks(16) {
        if cancel.load(Ordering::Acquire) {
            bail!("GPS stop seeding cancelled");
        }
        let Some(_io) = broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, cancel) else {
            bail!("GPS stop seeding cancelled");
        };
        for path in chunk {
            if cancel.load(Ordering::Acquire) {
                bail!("GPS stop seeding cancelled");
            }
            let (time, gps) = file_time_and_gps(path);
            if let Some(coord) = gps {
                items.push((time, path.clone(), coord));
            }
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut stops: Vec<MapStop> = Vec::new();
    let mut last_coord: Option<(f64, f64)> = None;
    for (_, _, gps) in items {
        let lat = gps.latitude();
        let lon = gps.longitude();
        if last_coord.is_none_or(|(plat, plon)| haversine_km(plat, plon, lat, lon) >= min_sep_km) {
            let idx = stops.len() + 1;
            stops.push(MapStop {
                label: format!("Stop {idx} ({lat:.4}, {lon:.4})"),
                lat: Some(lat),
                lon: Some(lon),
            });
            last_coord = Some((lat, lon));
            if stops.len() >= max_stops {
                break;
            }
        }
    }
    Ok(stops)
}

/// Great-circle Haversine distance in kilometers between two WGS-84 coordinates.
pub fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const EARTH_RADIUS_KM: f64 = 6371.0088;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let a = (d_lat * 0.5).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (d_lon * 0.5).sin().powi(2);
    let c = 2.0 * a.sqrt().clamp(0.0, 1.0).asin();
    EARTH_RADIUS_KM * c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::initialize_test_catalog;
    use test_r::test;

    fn write_xmp(path: &Path, iso_date: &str, gps_lat: Option<&str>, gps_lon: Option<&str>) {
        let gps_attrs = match (gps_lat, gps_lon) {
            (Some(lat), Some(lon)) => {
                format!(r#" exif:GPSLatitude="{lat}" exif:GPSLongitude="{lon}""#)
            }
            _ => String::new(),
        };
        let xml = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:DateTimeOriginal="{iso_date}"{gps_attrs}/></rdf:RDF></x:xmpmeta>"#
        );
        std::fs::write(path.with_extension("xmp"), xml).unwrap();
    }

    #[test]
    fn drafts_multi_day_story_splits_time_and_gps_gaps_and_persists_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path();
        initialize_test_catalog(lib).unwrap();

        let dir = lib.join("2026-Alps");
        std::fs::create_dir_all(&dir).unwrap();

        let p1 = dir.join("01_morning_portrait.jpg");
        let p2 = dir.join("02_morning_wide.jpg");
        let p3 = dir.join("03_afternoon_pass.jpg");
        let p4 = dir.join("04_day2.jpg");
        let missing = dir.join("ghost_missing.jpg");

        image::RgbImage::from_pixel(400, 600, image::Rgb([10, 20, 30]))
            .save(&p1)
            .unwrap();
        image::RgbImage::from_pixel(800, 500, image::Rgb([40, 50, 60]))
            .save(&p2)
            .unwrap();
        image::RgbImage::from_pixel(600, 400, image::Rgb([70, 80, 90]))
            .save(&p3)
            .unwrap();
        image::RgbImage::from_pixel(600, 400, image::Rgb([100, 110, 120]))
            .save(&p4)
            .unwrap();

        write_xmp(
            &p1,
            "2026-07-10T08:00:00",
            Some("47,16.0N"),
            Some("11,24.0E"),
        );
        write_xmp(
            &p2,
            "2026-07-10T08:30:00",
            Some("47,16.5N"),
            Some("11,24.2E"),
        );
        write_xmp(
            &p3,
            "2026-07-10T14:00:00",
            Some("46,55.0N"),
            Some("11,15.0E"),
        );
        write_xmp(
            &p4,
            "2026-07-11T09:00:00",
            Some("46,30.0N"),
            Some("11,45.0E"),
        );

        let broker = ResourceBroker::new(2, 1, 2);
        let cancel = Arc::new(AtomicBool::new(false));
        // Include a missing file and unsorted order to verify best-effort + chronological sorting.
        let story = draft_story_from_paths(
            lib,
            &[missing, p4.clone(), p3.clone(), p2.clone(), p1.clone()],
            vec![StorySource {
                directory: dir.clone(),
                default_selection_name: None,
            }],
            DraftStoryOptions {
                title: "Alpok 2026".to_owned(),
                theme: Some(StoryTheme::Dark),
                include_daily_maps: true,
                split_gap_hours: 2,
                split_gap_km: 10.0,
                ..Default::default()
            },
            &broker,
            &cancel,
        )
        .unwrap();

        // End-to-end save_story + load_story round-trip validates StorySource absolute path contract!
        let saved = catalog::stories::save_story(lib, &story).unwrap();
        let reloaded = catalog::stories::load_story(lib, saved.id.unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(reloaded.slug, "alpok-2026");
        assert_eq!(reloaded.theme, Some(StoryTheme::Dark));
        assert_eq!(reloaded.photo_count(), 4);
        assert_eq!(reloaded.sources.len(), 1);
        assert_eq!(reloaded.sources[0].directory, dir);

        // Largest landscape photo (p2: 800x500) must be chosen as cover.
        let ids = catalog::stories::ensure_asset_ids(lib, std::slice::from_ref(&p2)).unwrap();
        assert_eq!(reloaded.cover_asset_id, Some(ids[&p2]));

        let headings: Vec<&str> = reloaded
            .blocks
            .iter()
            .filter_map(|b| match b {
                StoryBlock::Heading { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(headings.len(), 2);
        assert!(headings[0].starts_with("Day 1"));
        assert!(headings[1].starts_with("Day 2"));

        let maps_count = reloaded
            .blocks
            .iter()
            .filter(|b| matches!(b, StoryBlock::Map { .. }))
            .count();
        assert_eq!(maps_count, 1);

        let group_sizes: Vec<usize> = reloaded
            .blocks
            .iter()
            .filter_map(|b| match b {
                StoryBlock::PhotoGroup { items, .. } => Some(items.len()),
                _ => None,
            })
            .collect();
        assert_eq!(group_sizes, vec![2, 1, 1]);
    }

    #[test]
    fn draft_story_caps_groups_at_nine_and_reports_progress() {
        let lib_dir = tempfile::tempdir().unwrap();
        let lib = lib_dir.path();
        catalog::initialize_test_catalog(lib).unwrap();
        let dir = lib.join("alps");
        std::fs::create_dir_all(&dir).unwrap();

        let mut paths = Vec::new();
        let mut preloaded = HashMap::new();
        let base_time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_750_000_000);
        for i in 0..12u64 {
            let p = dir.join(format!("p{i:02}.jpg"));
            image::RgbImage::from_pixel(300, 200, image::Rgb([10, 20, 30]))
                .save(&p)
                .unwrap();
            preloaded.insert(
                p.clone(),
                DraftPreloadedMeta {
                    capture_time: Some(base_time + std::time::Duration::from_secs(i * 60)),
                    gps: None,
                    dimensions: Some((300, 200)),
                },
            );
            paths.push(p);
        }

        let broker = ResourceBroker::new(2, 1, 2);
        let cancel = Arc::new(AtomicBool::new(false));
        let rt = DraftStoryRuntime {
            library_root: lib,
            broker: &broker,
            cancel: &cancel,
        };
        let mut ticks = Vec::new();
        let (story, asset_paths) = draft_story_from_paths_with_progress(
            &rt,
            &paths,
            vec![],
            DraftStoryOptions {
                title: "Twelve Photos".to_owned(),
                include_daily_maps: false,
                ..Default::default()
            },
            &preloaded,
            |done, total, _| ticks.push((done, total)),
        )
        .unwrap();

        assert_eq!(asset_paths.len(), 12);
        assert!(ticks.last() == Some(&(12, 12)));
        let group_sizes: Vec<usize> = story
            .blocks
            .iter()
            .filter_map(|b| match b {
                StoryBlock::PhotoGroup { items, .. } => Some(items.len()),
                _ => None,
            })
            .collect();
        assert_eq!(group_sizes, vec![9, 3]);
    }
}
