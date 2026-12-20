// A custom test harness does not apply libtest's implicit dead-code and
// unused-import allowances to the binary under test.
#![cfg_attr(test, allow(dead_code, unused_imports))]

#[path = "exposure_import/catalog_index.rs"]
mod catalog_index;
#[path = "exposure_import/exposure.rs"]
mod exposure;
#[path = "exposure_import/gmaps.rs"]
mod gmaps;
#[path = "exposure_import/matcher.rs"]
mod matcher;
#[path = "exposure_import/reconstruct.rs"]
mod reconstruct;
#[path = "exposure_import/report.rs"]
mod report;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

use anyhow::{Context, Result};
use clap::Parser;

use rekesz::{catalog, config, rendering::pipeline::RenderPipeline, scheduler::ResourceBroker};

use crate::{
    catalog_index::CatalogIndex,
    exposure::{ExposureClient, ExposureImageMeta},
    matcher::{MatchConfidence, PhotoMatchResult, StoryMatcher},
    reconstruct::{ReconstructOptions, reconstruct_story},
    report::{StoryReportInput, write_html_report},
};

#[cfg(test)]
test_r::enable!();

#[derive(Debug, Parser)]
#[command(
    name = "exposure-import",
    about = "Imports stories from an Exposure.co site into Rekesz draft stories without duplicating catalog photos."
)]
struct Cli {
    /// Base URL of the Exposure site.
    #[arg(long, default_value = "https://vigoo.exposure.co")]
    site: String,

    /// One or more story slugs or full URLs to import (e.g. `corolla-outer-banks-nc`).
    #[arg(long = "story")]
    stories: Vec<String>,

    /// Import all stories listed on the Exposure site.
    #[arg(long)]
    all: bool,

    /// Optional override for the Rekesz library root (defaults to the configured Rekesz library).
    #[arg(long)]
    library: Option<PathBuf>,

    /// Match, reconstruct, validate, and write the HTML verification report without modifying the catalog.
    #[arg(long)]
    dry_run: bool,

    /// Skip calling online routing / rendering map snapshots (still saves parsed stops/pins).
    #[arg(long)]
    no_maps: bool,

    /// Recompute cached map routes even if a previous import already cached them.
    #[arg(long)]
    recompute_maps: bool,

    /// Re-fetch story HTML and site index instead of using the local disk cache.
    #[arg(long)]
    refresh: bool,

    /// Allow overwriting an imported story that the user has already marked Published.
    #[arg(long)]
    overwrite_published: bool,

    /// Directory where side-by-side HTML match verification reports are written.
    #[arg(long)]
    report_dir: Option<PathBuf>,
}

#[cfg(not(test))]
fn main() -> Result<()> {
    let cli = Cli::parse();

    // Load Rekesz's default configured settings (ignoring CLI args since clap already parsed ours).
    let mut app_config = config::load_default().context("failed to load Rekesz configuration")?;
    if let Some(root) = cli.library {
        app_config.settings.root = std::path::absolute(&root).unwrap_or(root);
    }

    let settings = &app_config.settings;
    let client = ExposureClient::new(&settings.cache_root)?;
    exposure::validate_http_url(&cli.site)?;

    let target_urls: Vec<String> = if cli.all {
        client.discover_story_urls(&cli.site, cli.refresh)?
    } else if !cli.stories.is_empty() {
        let base = cli.site.trim_end_matches('/');
        let mut urls = Vec::with_capacity(cli.stories.len());
        for s in &cli.stories {
            let url = if s.starts_with("http://") || s.starts_with("https://") {
                s.clone()
            } else {
                format!("{base}/{}", s.trim_start_matches('/'))
            };
            exposure::validate_http_url(&url)?;
            urls.push(url);
        }
        urls
    } else {
        let urls = client.discover_story_urls(&cli.site, cli.refresh)?;
        println!(
            "Discovered {} stories on {} (pass --story <slug> or --all to import):",
            urls.len(),
            cli.site
        );
        for url in &urls {
            println!("  {url}");
        }
        return Ok(());
    };

    println!("Library root : {}", settings.root.display());
    println!("Cache root   : {}", settings.cache_root.display());
    println!(
        "Mode         : {}",
        if cli.dry_run {
            "DRY RUN (catalog will not be modified)"
        } else {
            "WRITE DRAFTS (only importer-owned stories touched)"
        }
    );

    let t0 = Instant::now();
    let catalog_index = CatalogIndex::load(&settings.root)?;
    println!(
        "Loaded catalog index: {} active assets, {} develop recipes in {:.2}s",
        catalog_index.assets.len(),
        catalog_index.recipes.len(),
        t0.elapsed().as_secs_f32()
    );

    let broker = ResourceBroker::for_parallelism(
        settings.job_parallelism.max(2),
        settings.raw_parallelism.max(1),
    );
    let pipeline = RenderPipeline::with_broker_and_disk_cache_limit(
        settings.cache_root.clone(),
        broker.clone(),
        settings.image_cache_size.max(4),
        settings.render_cache_bytes,
    );
    let site_config = catalog::stories::load_site_config(&settings.root).unwrap_or_default();
    let report_dir = cli
        .report_dir
        .unwrap_or_else(|| settings.cache_root.join("exposure-import-reports"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let opts = ReconstructOptions {
        compute_maps: !cli.no_maps,
        recompute_maps: cli.recompute_maps,
        dry_run: cli.dry_run,
        overwrite_published: cli.overwrite_published,
    };

    let mut total_photos = 0usize;
    let mut total_exact_high = 0usize;
    let mut total_medium_low = 0usize;
    let mut total_unmatched = 0usize;

    for url in &target_urls {
        let story_started = Instant::now();
        println!("\n================================================================");
        println!("Importing: {url}");
        let story = client.fetch_story(url, cli.refresh)?;
        let body_photo_count: usize = story.groups.iter().map(|g| g.photos.len()).sum();
        println!(
            "  Title: {:?} | Subtitle: {:?} | Groups: {} | Body photos: {}",
            story.title,
            story.subtitle,
            story.groups.len(),
            body_photo_count
        );

        // 1. Parallel Range-fetch EXIF/XMP headers (128 KiB each) + 256px thumbnails (cached on disk).
        let mut fetch_items: Vec<(String, String)> = Vec::with_capacity(body_photo_count + 1);
        let mut seen_keys: HashSet<String> = HashSet::new();
        let cover_cache_key = story.cover_url.as_deref().map(|u| {
            let h = hex::encode(&blake3::hash(u.as_bytes()).as_bytes()[..6]);
            format!("cover_{}_{}", story.post_id, h)
        });
        if let (Some(cover_url), Some(key)) = (&story.cover_url, &cover_cache_key)
            && seen_keys.insert(key.clone())
        {
            fetch_items.push((key.clone(), cover_url.clone()));
        }
        for group in &story.groups {
            for photo in &group.photos {
                if seen_keys.insert(photo.photo_key.clone()) {
                    fetch_items.push((photo.photo_key.clone(), photo.asset_url.clone()));
                }
            }
        }
        let header_metas: HashMap<String, ExposureImageMeta> =
            client.prefetch_headers_and_thumbs(&fetch_items, &broker, &cancelled)?;

        // 2. Automatically discover candidate album scope.
        let scope = catalog_index.discover_scope(&story, &header_metas);
        println!(
            "  Trip dates : {:?} | Scoped pool: {} catalog files",
            scope.trip_date_range,
            scope.candidate_indices.len()
        );
        for (root, score) in scope.ranked_album_roots.iter().take(4) {
            println!("    album vote: {:>6.1}  {}", score, root.display());
        }

        // 3. Match every body photo + cover photo with visual verification.
        let mut matcher =
            StoryMatcher::new(&catalog_index, &scope, &pipeline, &client, &cancelled)?;
        let mut used_assets: HashSet<i64> = HashSet::new();
        let mut body_matches_vec: Vec<PhotoMatchResult> = Vec::with_capacity(body_photo_count);
        let mut body_matches_map: HashMap<(u64, usize), PhotoMatchResult> = HashMap::new();
        let mut seen_photo_key_match: HashMap<String, PhotoMatchResult> = HashMap::new();
        let mut matched_body_for_cover: Vec<(Option<String>, usize)> = Vec::new();

        for group in &story.groups {
            for (photo_idx, photo) in group.photos.iter().enumerate() {
                let res = if let Some(prev) = seen_photo_key_match.get(&photo.photo_key) {
                    prev.clone()
                } else {
                    let meta = header_metas
                        .get(&photo.photo_key)
                        .cloned()
                        .unwrap_or_default();
                    let matched = matcher.match_body_photo(photo, &meta, &used_assets)?;
                    if let Some(asset_id) = matched.matched_asset_id {
                        used_assets.insert(asset_id);
                        if let Ok(idx) = catalog_index
                            .assets
                            .binary_search_by_key(&asset_id, |a| a.id)
                        {
                            matched_body_for_cover.push((photo.upload_file_name.clone(), idx));
                        }
                    }
                    seen_photo_key_match.insert(photo.photo_key.clone(), matched.clone());
                    matched
                };
                body_matches_map.insert((group.id, photo_idx), res.clone());
                body_matches_vec.push(res);
            }
        }

        let mut cover_match =
            if let (Some(cover_url), Some(key)) = (&story.cover_url, &cover_cache_key) {
                let meta = header_metas.get(key).cloned().unwrap_or_default();
                Some(matcher.match_cover_photo(
                    key,
                    cover_url,
                    story.cover_file_name.as_deref(),
                    &meta,
                    &matched_body_for_cover,
                )?)
            } else {
                None
            };

        // Render true developed thumbnails for the final matched winners so the HTML
        // report compares LRC exports against Rekesz's actual develop pipeline.
        {
            let mut report_refs: Vec<&mut PhotoMatchResult> =
                Vec::with_capacity(body_matches_vec.len() + usize::from(cover_match.is_some()));
            if let Some(cov) = cover_match.as_mut() {
                report_refs.push(cov);
            }
            for m in &mut body_matches_vec {
                report_refs.push(m);
            }
            matcher.render_developed_report_thumbs(&mut report_refs);
        }

        // Tally match confidence.
        let mut c_exact = 0usize;
        let mut c_high = 0usize;
        let mut c_med = 0usize;
        let mut c_low = 0usize;
        let mut c_unmatched = 0usize;
        for m in cover_match.iter().chain(body_matches_vec.iter()) {
            total_photos += 1;
            match m.confidence {
                MatchConfidence::Exact => {
                    c_exact += 1;
                    total_exact_high += 1;
                }
                MatchConfidence::High => {
                    c_high += 1;
                    total_exact_high += 1;
                }
                MatchConfidence::Medium => {
                    c_med += 1;
                    total_medium_low += 1;
                }
                MatchConfidence::Low => {
                    c_low += 1;
                    total_medium_low += 1;
                }
                MatchConfidence::Unmatched => {
                    c_unmatched += 1;
                    total_unmatched += 1;
                }
            }
        }
        println!(
            "  Matches    : exact={c_exact}, high={c_high}, medium={c_med}, low={c_low}, unmatched={c_unmatched}"
        );
        if let Some(ref cov) = cover_match {
            println!(
                "  Cover      : [{}] {:.3} -> {:?} ({})",
                cov.confidence.as_str(),
                cov.visual_score,
                cov.matched_rel_path,
                cov.reason
            );
        }
        for m in &body_matches_vec {
            if matches!(
                m.confidence,
                MatchConfidence::Medium | MatchConfidence::Low | MatchConfidence::Unmatched
            ) {
                println!(
                    "    [REVIEW] {} [{}] vis={:.3} (2nd={:.3}) -> {:?} ({})",
                    m.exposure_key,
                    m.confidence.as_str(),
                    m.visual_score,
                    m.runner_up_score,
                    m.matched_rel_path,
                    m.reason
                );
            }
        }

        // 4. Reconstruct & save draft story.
        let outcome = reconstruct_story(&reconstruct::ReconstructInput {
            settings,
            exposure_story: &story,
            cover_match: cover_match.as_ref(),
            photo_matches: &body_matches_map,
            story_source_dirs: &scope.story_source_dirs,
            routing_settings: &site_config.routing_settings,
            broker: &broker,
            cancelled: &cancelled,
            opts: &opts,
        })?;

        let report_path = write_html_report(
            &report_dir,
            &StoryReportInput {
                story: &story,
                scope: &scope,
                cover_match: cover_match.as_ref(),
                body_matches: &body_matches_vec,
                outcome: &outcome,
            },
        )?;

        println!(
            "  Draft      : id={:?} slug={:?} skipped_published={} blocks={} maps={}/{} videos={} ({:.2}s)",
            outcome.story.id,
            outcome.story.slug,
            outcome.skipped_published,
            outcome.story.blocks.len(),
            outcome.maps_cached,
            outcome.maps_total,
            outcome.videos_total,
            story_started.elapsed().as_secs_f32()
        );
        for w in outcome.warnings.iter().chain(outcome.map_warnings.iter()) {
            println!("    [warn] {w}");
        }
        println!("  Report     : file://{}", report_path.display());
    }

    println!("\n================================================================");
    println!(
        "SUMMARY ({} stories): total_photos={total_photos}, exact+high={total_exact_high}, medium+low={total_medium_low}, unmatched={total_unmatched}",
        target_urls.len()
    );

    Ok(())
}
