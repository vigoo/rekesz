//! Reconstructs an Exposure story + matched catalog assets into a validated
//! Rekesz draft `Story`, computing/caching road routes and map snapshots, and
//! safely upserting ONLY stories created by this importer.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail};

use rekesz::{
    catalog,
    config::AppSettings,
    map::OnlineMapAccess,
    scheduler::ResourceBroker,
    stories::{
        MapMode, MapStop, PhotoGroupItem, PhotoGroupLayout, RoutingSettings, Story, StoryBlock,
        StoryMediaRef, StorySource, StoryStatus, StoryTheme, VideoSource, parse_external_video_url,
        resolve_safe_story_attachment, routing, slugify_title, story_attachments_dir, unique_slug,
        validate_published_at,
    },
};

use super::{
    exposure::{ExposureGroup, ExposureStory},
    gmaps::{
        ParsedGoogleMap, decode_html_entities, extract_iframe_src, html_to_markdown,
        parse_google_maps_embed, percent_decode_plus,
    },
    matcher::PhotoMatchResult,
};

#[derive(Clone, Debug)]
pub struct ReconstructOptions {
    pub compute_maps: bool,
    pub recompute_maps: bool,
    pub dry_run: bool,
    pub overwrite_published: bool,
}

#[derive(Clone, Debug)]
pub struct ReconstructOutcome {
    pub story: Story,
    pub skipped_published: bool,
    pub maps_total: usize,
    pub maps_cached: usize,
    pub map_warnings: Vec<String>,
    pub videos_total: usize,
    pub warnings: Vec<String>,
}

/// Deterministic 32-char lowercase hex UUID derived from the Exposure post ID.
/// Guarantees idempotent re-imports without ever colliding with user-created stories.
pub fn deterministic_story_uuid(exposure_post_id: u64) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rekesz-exposure-import-v1:post:");
    hasher.update(&exposure_post_id.to_le_bytes());
    hex::encode(&hasher.finalize().as_bytes()[..16])
}

/// Bundled inputs to keep `reconstruct_story` and helpers ergonomic without wide arg lists.
pub struct ReconstructInput<'a> {
    pub settings: &'a AppSettings,
    pub exposure_story: &'a ExposureStory,
    pub cover_match: Option<&'a PhotoMatchResult>,
    pub photo_matches: &'a HashMap<(u64, usize), PhotoMatchResult>,
    pub story_source_dirs: &'a [PathBuf],
    pub routing_settings: &'a RoutingSettings,
    pub broker: &'a ResourceBroker,
    pub cancelled: &'a Arc<AtomicBool>,
    pub opts: &'a ReconstructOptions,
}

struct GroupBuildCtx<'a> {
    story_uuid: &'a str,
    story_theme: StoryTheme,
    library_root: &'a Path,
    map_cache_root: &'a Path,
    map_cache_bytes: u64,
    online_access: Option<OnlineMapAccess>,
    routing_settings: &'a RoutingSettings,
    broker: &'a ResourceBroker,
    cancelled: &'a Arc<AtomicBool>,
    opts: &'a ReconstructOptions,
    photo_matches: &'a HashMap<(u64, usize), PhotoMatchResult>,
    existing_maps: &'a HashMap<String, StoryBlock>,
    seen_block_ids: HashSet<String>,
    blocks: Vec<StoryBlock>,
    maps_total: usize,
    maps_cached: usize,
    map_warnings: Vec<String>,
    videos_total: usize,
    warnings: Vec<String>,
}

impl GroupBuildCtx<'_> {
    fn unique_block_id(&mut self, base: String) -> String {
        if self.seen_block_ids.insert(base.clone()) {
            return base;
        }
        let mut suffix = 2usize;
        loop {
            let candidate = format!("{base}-{suffix}");
            if self.seen_block_ids.insert(candidate.clone()) {
                return candidate;
            }
            suffix += 1;
        }
    }
}

pub fn reconstruct_story(input: &ReconstructInput<'_>) -> Result<ReconstructOutcome> {
    if input.cancelled.load(Ordering::Acquire) {
        bail!("story reconstruction cancelled");
    }
    let settings = input.settings;
    let exposure_story = input.exposure_story;
    let opts = input.opts;
    let library_root = &settings.root;
    let uuid = deterministic_story_uuid(exposure_story.post_id);

    // Check whether we previously imported this Exposure story.
    let existing_summary = catalog::stories::list_story_summaries(library_root)?
        .into_iter()
        .find(|s| s.uuid == uuid);

    let existing_story = if let Some(ref summary) = existing_summary {
        catalog::stories::load_story(library_root, summary.id)?
    } else {
        None
    };

    if let Some(ref summary) = existing_summary
        && summary.status == StoryStatus::Published
        && !opts.overwrite_published
    {
        return Ok(ReconstructOutcome {
            story: existing_story.unwrap_or_else(|| Story::new_draft(&exposure_story.title)),
            skipped_published: true,
            maps_total: 0,
            maps_cached: 0,
            map_warnings: Vec::new(),
            videos_total: 0,
            warnings: vec![format!(
                "story {:?} (id={}) was published by the user; skipping (pass --overwrite-published to override)",
                summary.slug, summary.id
            )],
        });
    }

    // Index any previously cached map blocks so re-runs don't redundantly call OSRM.
    let mut existing_maps_by_block_id: HashMap<String, StoryBlock> = HashMap::new();
    if let Some(ref prev) = existing_story {
        for block in &prev.blocks {
            if matches!(block, StoryBlock::Map { .. }) {
                existing_maps_by_block_id.insert(block.id().to_owned(), block.clone());
            }
        }
    }

    let safe_title = if exposure_story.title.trim().is_empty() {
        if exposure_story.slug.trim().is_empty() {
            "Untitled".to_owned()
        } else {
            exposure_story.slug.trim().to_owned()
        }
    } else {
        exposure_story.title.trim().to_owned()
    };

    let existing_id = existing_summary.as_ref().map(|s| s.id);
    let taken = catalog::stories::taken_slugs(library_root, existing_id)?;
    let desired_slug = slugify_title(&safe_title);
    let slug = if let Some(ref prev) = existing_summary
        && !taken.contains(&prev.slug)
    {
        prev.slug.clone()
    } else {
        unique_slug(&desired_slug, &taken)
    };

    let published_at = exposure_story
        .published_at_unix
        .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .filter(|s| validate_published_at(s).is_ok());

    let effective_theme = if exposure_story.dark_theme {
        StoryTheme::Dark
    } else {
        StoryTheme::Light
    };
    let theme = Some(effective_theme);

    let online_access = OnlineMapAccess::from_permission(settings.online_map_permission);
    let map_cache_root = settings.cache_root.join("map");

    let mut ctx = GroupBuildCtx {
        story_uuid: &uuid,
        story_theme: effective_theme,
        library_root,
        map_cache_root: &map_cache_root,
        map_cache_bytes: settings.map_cache_bytes,
        online_access,
        routing_settings: input.routing_settings,
        broker: input.broker,
        cancelled: input.cancelled,
        opts,
        photo_matches: input.photo_matches,
        existing_maps: &existing_maps_by_block_id,
        seen_block_ids: HashSet::new(),
        blocks: Vec::new(),
        maps_total: 0,
        maps_cached: 0,
        map_warnings: Vec::new(),
        videos_total: 0,
        warnings: Vec::new(),
    };

    for group in &exposure_story.groups {
        if input.cancelled.load(Ordering::Acquire) {
            bail!("story reconstruction cancelled");
        }
        reconstruct_group(group, &mut ctx)?;
    }
    if input.cancelled.load(Ordering::Acquire) {
        bail!("story reconstruction cancelled");
    }

    let GroupBuildCtx {
        blocks,
        maps_total,
        maps_cached,
        map_warnings,
        videos_total,
        mut warnings,
        ..
    } = ctx;

    // Validate & collect story source directories inside library_root.
    let mut sources = Vec::new();
    let mut seen_dirs = HashSet::new();
    for dir in input.story_source_dirs {
        if let Ok(valid_dir) = catalog::stories::validate_story_source_dir(library_root, dir)
            && seen_dirs.insert(valid_dir.clone())
        {
            sources.push(StorySource {
                directory: valid_dir,
                default_selection_name: None,
            });
        }
    }

    let (location_lat, location_lon) = match (exposure_story.lat, exposure_story.lon) {
        (Some(lat), Some(lon))
            if lat.is_finite()
                && lon.is_finite()
                && (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon) =>
        {
            (Some(lat), Some(lon))
        }
        (Some(lat), Some(lon)) => {
            warnings.push(format!(
                "dropped out-of-range story coordinates ({lat}, {lon})"
            ));
            (None, None)
        }
        _ => (None, None),
    };

    // Preserve Published status if the user explicitly passed --overwrite-published.
    let status = existing_summary
        .as_ref()
        .map_or(StoryStatus::Draft, |s| s.status);

    let story = Story {
        id: existing_id,
        uuid,
        slug,
        title: safe_title,
        subtitle: exposure_story.subtitle.clone(),
        location_label: exposure_story.location.clone(),
        location_lat,
        location_lon,
        published_at,
        status,
        theme,
        cover_asset_id: input.cover_match.and_then(|m| m.matched_asset_id),
        cover_scrim: 0.35,
        blocks,
        sources,
        created_at: existing_story
            .as_ref()
            .map_or_else(String::new, |s| s.created_at.clone()),
        updated_at: String::new(),
    };

    story
        .validate()
        .context("reconstructed story failed Story::validate()")?;

    let saved = if opts.dry_run {
        story
    } else {
        let persisted = catalog::stories::save_story(library_root, &story)
            .context("failed to persist reconstructed draft story")?;
        prune_orphan_importer_map_files(library_root, &persisted);
        persisted
    };

    Ok(ReconstructOutcome {
        story: saved,
        skipped_published: false,
        maps_total,
        maps_cached,
        map_warnings,
        videos_total,
        warnings,
    })
}

fn reconstruct_group(group: &ExposureGroup, ctx: &mut GroupBuildCtx<'_>) -> Result<()> {
    let gid = group.id;
    let heading_id = ctx.unique_block_id(format!("exp-g{gid}-h"));
    let text_id = ctx.unique_block_id(format!("exp-g{gid}-t"));
    let photos_id = ctx.unique_block_id(format!("exp-g{gid}-p"));
    let caption_id = ctx.unique_block_id(format!("exp-g{gid}-c"));
    let map_id = ctx.unique_block_id(format!("exp-g{gid}-m"));
    let video_id = ctx.unique_block_id(format!("exp-g{gid}-v"));

    // 1. Optional group heading.
    if let Some(title) = &group.title {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            ctx.blocks.push(StoryBlock::Heading {
                id: heading_id,
                text: trimmed.to_owned(),
            });
        }
    }

    // 2. Optional group prose text.
    if let Some(html) = &group.content_html
        && let Some(md) = html_to_markdown(html)
    {
        ctx.blocks.push(StoryBlock::Text {
            id: text_id,
            markdown: md,
        });
    }

    match group.group_type.as_str() {
        "text" => {}
        "set" | "single" | "captioned-single" => {
            let mut items = Vec::with_capacity(group.photos.len());
            for (photo_idx, photo) in group.photos.iter().enumerate() {
                if let Some(m) = ctx.photo_matches.get(&(gid, photo_idx))
                    && let Some(asset_id) = m.matched_asset_id
                {
                    let force_full_row =
                        photo.fill_width || (group.group_type == "single" && !group.full_width);
                    items.push(PhotoGroupItem {
                        media: StoryMediaRef::LibraryAsset { asset_id },
                        full_row: force_full_row,
                        caption: photo.caption.clone().or_else(|| {
                            if group.photos.len() == 1 {
                                group.caption.clone()
                            } else {
                                None
                            }
                        }),
                        alt: photo.alt_text.clone(),
                    });
                } else {
                    ctx.warnings.push(format!(
                        "group {gid}: unmatched photo {} (skipped from PhotoGroup)",
                        photo.photo_key
                    ));
                }
            }
            if !items.is_empty() {
                let layout = match group.group_type.as_str() {
                    "single" if group.full_width => PhotoGroupLayout::FullBleed,
                    "captioned-single" => match group.align.as_deref() {
                        Some("left") => PhotoGroupLayout::InsetLeft,
                        Some("right") => PhotoGroupLayout::InsetRight,
                        _ => PhotoGroupLayout::InsetCenter,
                    },
                    _ => PhotoGroupLayout::Justified,
                };
                ctx.blocks.push(StoryBlock::PhotoGroup {
                    id: photos_id,
                    layout,
                    items,
                });
                // Preserve group-level captions on multi-photo groups as a subtle italic caption block,
                // escaping Markdown metacharacters and italicizing each non-empty line independently.
                if group.photos.len() > 1
                    && let Some(cap) = group
                        .caption
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    let italic_md = cap
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(|l| {
                            let escaped = l
                                .replace('\\', "\\\\")
                                .replace('*', "\\*")
                                .replace('`', "\\`")
                                .replace('[', "\\[");
                            format!("*{escaped}*")
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !italic_md.is_empty() {
                        ctx.blocks.push(StoryBlock::Text {
                            id: caption_id,
                            markdown: italic_md,
                        });
                    }
                }
            }
        }
        "video" => {
            let embed_html = group.video_embed_html.as_deref().unwrap_or("");
            let map_payload = if is_google_maps_embed(embed_html) {
                Some(embed_html.to_owned())
            } else if let Some(url) = group.video_url.as_deref()
                && is_google_maps_embed(url)
            {
                Some(url.to_owned())
            } else {
                None
            };
            if let Some(payload) = map_payload {
                ctx.maps_total += 1;
                match parse_google_maps_embed(&payload) {
                    Ok(parsed_map) => {
                        let map_block =
                            build_map_block(&map_id, group.caption.clone(), parsed_map, ctx);
                        ctx.blocks.push(map_block);
                    }
                    Err(err) => {
                        ctx.map_warnings.push(format!(
                            "group {gid}: failed to parse Google Map embed: {err:#}"
                        ));
                    }
                }
            } else if let Some(yt_block) = parse_video_block(&video_id, group) {
                ctx.videos_total += 1;
                ctx.blocks.push(yt_block);
            } else {
                ctx.warnings.push(format!(
                    "group {gid}: unrecognized embed/video block (url={:?})",
                    group.video_url
                ));
            }
        }
        other => {
            ctx.warnings.push(format!(
                "group {gid}: unknown Exposure group_type {other:?}"
            ));
        }
    }

    Ok(())
}

fn is_google_maps_embed(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("google.") && lower.contains("/maps/embed")
}

/// Directional equivalence: `parsed` comes from the Google Maps embed (where name-only
/// stops may have `lat/lon = None`), while `cached` holds the geocoded stops saved in SQLite.
fn stops_equivalent(parsed: &[MapStop], cached: &[MapStop]) -> bool {
    if parsed.len() != cached.len() {
        return false;
    }
    parsed.iter().zip(cached.iter()).all(|(p, c)| {
        let label_same = p.label.trim() == c.label.trim();
        let coord_same = match (p.lat, p.lon, c.lat, c.lon) {
            (Some(la), Some(lo), Some(lb), Some(lob)) => {
                (la - lb).abs() < 1e-4 && (lo - lob).abs() < 1e-4
            }
            (None, None, _, _) => true,
            _ => false,
        };
        label_same && coord_same
    })
}

fn cached_map_files_exist(
    library_root: &Path,
    story_uuid: &str,
    block_id: &str,
    geojson_rel: &str,
) -> bool {
    let Ok(attach_dir) = story_attachments_dir(library_root, story_uuid) else {
        return false;
    };
    let geo_ok = resolve_safe_story_attachment(&attach_dir, geojson_rel)
        .map(|p| p.is_file())
        .unwrap_or(false);
    let snap_rel = format!("maps/{block_id}.jpg");
    let snap_ok = resolve_safe_story_attachment(&attach_dir, &snap_rel)
        .map(|p| p.is_file())
        .unwrap_or(false);
    geo_ok && snap_ok
}

fn build_map_block(
    block_id: &str,
    title: Option<String>,
    parsed: ParsedGoogleMap,
    ctx: &mut GroupBuildCtx<'_>,
) -> StoryBlock {
    // Reuse an already-cached map block on re-import unless --recompute-maps is requested,
    // verifying both exact route/area equivalence AND that cached files still exist on disk.
    if !ctx.opts.recompute_maps
        && let Some(StoryBlock::Map {
            cached_route: Some(prev_route),
            bounds: prev_bounds,
            mode: prev_mode,
            ..
        }) = ctx.existing_maps.get(block_id)
    {
        let mode_matches = match (&parsed, prev_mode) {
            (
                ParsedGoogleMap::RoadRoute { stops, profile },
                MapMode::RoadRoute {
                    stops: ps,
                    profile: pp,
                },
            ) => profile == pp && stops_equivalent(stops, ps),
            (
                ParsedGoogleMap::AreaView {
                    center_lat,
                    center_lon,
                    zoom,
                    pins,
                },
                MapMode::AreaPins {
                    center_lat: plat,
                    center_lon: plon,
                    zoom: pzoom,
                    pins: ppins,
                },
            ) => {
                (center_lat - plat).abs() < 1e-4
                    && (center_lon - plon).abs() < 1e-4
                    && (zoom - pzoom).abs() < 0.25
                    && stops_equivalent(pins, ppins)
            }
            _ => false,
        };
        if mode_matches
            && cached_map_files_exist(
                ctx.library_root,
                ctx.story_uuid,
                block_id,
                &prev_route.geojson_relative_path,
            )
        {
            let prev_theme = prev_route.snapshot_theme.unwrap_or(StoryTheme::Dark);
            if prev_theme == ctx.story_theme {
                ctx.maps_cached += 1;
                return StoryBlock::Map {
                    id: block_id.to_owned(),
                    title,
                    mode: prev_mode.clone(),
                    cached_route: Some(prev_route.clone()),
                    bounds: *prev_bounds,
                };
            }
            // Route geometry already cached on disk, only the snapshot theme changed:
            // re-render the JPEG locally in the new theme without re-calling OSRM.
            if !ctx.opts.dry_run
                && let Ok(attach_dir) = story_attachments_dir(ctx.library_root, ctx.story_uuid)
                && let Ok(geo_path) =
                    resolve_safe_story_attachment(&attach_dir, &prev_route.geojson_relative_path)
            {
                let pts = routing::load_route_points_from_geojson(&geo_path).unwrap_or_default();
                let snap_path = attach_dir.join("maps").join(format!("{block_id}.jpg"));
                if routing::render_story_map_snapshot(
                    &pts,
                    &prev_route.resolved_stops,
                    &snap_path,
                    &ctx.map_cache_root.join("ambient.sqlite3"),
                    ctx.map_cache_bytes,
                    rekesz::map::MapTheme::from(ctx.story_theme),
                    ctx.online_access,
                    ctx.broker,
                    ctx.cancelled,
                )
                .is_ok()
                {
                    let mut updated_route = prev_route.clone();
                    updated_route.snapshot_theme = Some(ctx.story_theme);
                    updated_route.computed_at = chrono::Utc::now().to_rfc3339();
                    ctx.maps_cached += 1;
                    return StoryBlock::Map {
                        id: block_id.to_owned(),
                        title,
                        mode: prev_mode.clone(),
                        cached_route: Some(updated_route),
                        bounds: *prev_bounds,
                    };
                }
            }
        }
    }

    match parsed {
        ParsedGoogleMap::RoadRoute { stops, profile } => {
            if ctx.opts.compute_maps && !ctx.opts.dry_run {
                if let Some(access) = ctx.online_access {
                    match routing::compute_and_cache_road_route(
                        ctx.library_root,
                        ctx.story_uuid,
                        block_id,
                        stops.clone(),
                        profile,
                        ctx.routing_settings,
                        ctx.map_cache_root,
                        ctx.map_cache_bytes,
                        ctx.story_theme,
                        access,
                        ctx.broker,
                        ctx.cancelled,
                    ) {
                        Ok(outcome) => {
                            ctx.maps_cached += 1;
                            return StoryBlock::Map {
                                id: block_id.to_owned(),
                                title,
                                mode: MapMode::RoadRoute {
                                    stops: outcome.stops,
                                    profile,
                                },
                                cached_route: Some(outcome.cached_route),
                                bounds: outcome.bounds,
                            };
                        }
                        Err(err) => {
                            ctx.map_warnings.push(format!(
                                "map {block_id}: road route computation failed ({err:#}); saving stops uncached"
                            ));
                        }
                    }
                } else {
                    ctx.map_warnings.push(format!(
                        "map {block_id}: online_map_permission is disabled; saving stops uncached"
                    ));
                }
            }
            StoryBlock::Map {
                id: block_id.to_owned(),
                title,
                mode: MapMode::RoadRoute { stops, profile },
                cached_route: None,
                bounds: None,
            }
        }
        ParsedGoogleMap::AreaView {
            center_lat,
            center_lon,
            zoom,
            pins,
        } => {
            if ctx.opts.compute_maps && !ctx.opts.dry_run {
                match routing::cache_area_pins_and_snapshot(
                    ctx.library_root,
                    ctx.story_uuid,
                    block_id,
                    pins.clone(),
                    ctx.routing_settings,
                    ctx.map_cache_root,
                    ctx.map_cache_bytes,
                    ctx.story_theme,
                    ctx.online_access,
                    ctx.broker,
                    ctx.cancelled,
                ) {
                    Ok(outcome) => {
                        ctx.maps_cached += 1;
                        return StoryBlock::Map {
                            id: block_id.to_owned(),
                            title,
                            mode: MapMode::AreaPins {
                                center_lat,
                                center_lon,
                                zoom,
                                pins: outcome.pins,
                            },
                            cached_route: Some(outcome.cached_route),
                            bounds: outcome.bounds,
                        };
                    }
                    Err(err) => {
                        ctx.map_warnings.push(format!(
                            "map {block_id}: area snapshot render failed ({err:#}); saving uncached"
                        ));
                    }
                }
            }
            StoryBlock::Map {
                id: block_id.to_owned(),
                title,
                mode: MapMode::AreaPins {
                    center_lat,
                    center_lon,
                    zoom,
                    pins,
                },
                cached_route: None,
                bounds: None,
            }
        }
    }
}

/// Removes orphaned `exp-g*-m.{geojson,jpg}` attachments left behind if a map
/// group was deleted from the remote Exposure story between re-imports.
fn prune_orphan_importer_map_files(library_root: &Path, story: &Story) {
    let Ok(attach_dir) = story_attachments_dir(library_root, &story.uuid) else {
        return;
    };
    let active_map_ids: HashSet<&str> = story
        .blocks
        .iter()
        .filter_map(|b| match b {
            StoryBlock::Map { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    for (subdir, ext) in [("maps", ".jpg"), ("routes", ".geojson")] {
        let dir = attach_dir.join(subdir);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if let Some(stem) = name_str.strip_suffix(ext)
                && stem.starts_with("exp-g")
                && !active_map_ids.contains(stem)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn normalize_embed_url(raw: &str) -> String {
    let decoded = decode_html_entities(raw).trim().to_owned();
    if decoded.starts_with("//") {
        format!("https:{decoded}")
    } else {
        decoded
    }
}

fn extract_video_candidates(group: &ExposureGroup) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(url) = &group.video_url {
        out.push(normalize_embed_url(url));
    }
    if let Some(html) = group.video_embed_html.as_deref() {
        let mut raw_srcs = crate::gmaps::extract_iframe_srcs(html);
        if raw_srcs.is_empty()
            && let Some(fallback) = extract_iframe_src(html)
        {
            raw_srcs.push(fallback);
        }
        for raw_src in raw_srcs {
            let src = normalize_embed_url(raw_src);
            let src_no_frag = src.split('#').next().unwrap_or(&src);
            // Handle embedly wrapper: `https://cdn.embedly.com/...?key=...&url=...` or `&src=...`
            if let Some((_, query)) = src_no_frag.split_once('?') {
                for pair in query.split('&') {
                    if let Some(encoded_url) = pair
                        .strip_prefix("url=")
                        .or_else(|| pair.strip_prefix("src="))
                    {
                        out.push(normalize_embed_url(&percent_decode_plus(encoded_url)));
                    }
                }
            }
            out.push(src);
        }
    }
    out
}

fn parse_video_block(block_id: &str, group: &ExposureGroup) -> Option<StoryBlock> {
    for candidate_url in extract_video_candidates(group) {
        if let Ok((provider, video_id, canonical_url)) = parse_external_video_url(&candidate_url) {
            return Some(StoryBlock::Video {
                id: block_id.to_owned(),
                source: VideoSource::External {
                    url: canonical_url,
                    provider,
                    video_id,
                },
                aspect_ratio: Some(16.0 / 9.0),
                poster: None,
                caption: group.caption.clone(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn stops_equivalent_reuses_geocoded_cached_stops() {
        let parsed = vec![MapStop {
            label: "San Marino".to_owned(),
            lat: None,
            lon: None,
        }];
        let cached = vec![MapStop {
            label: "San Marino".to_owned(),
            lat: Some(43.9424),
            lon: Some(12.4578),
        }];
        assert!(stops_equivalent(&parsed, &cached));
        // Opposite direction (parsed has coords, cached lacks them) must recompute.
        assert!(!stops_equivalent(&cached, &parsed));
    }
}
