//! Lightroom Classic vs Rekesz Develop parity benchmark harness.
//!
//! Strictly read-only on the photo library and Lightroom catalog:
//! - `select`: scans a `.lrcat` (`mode=ro&immutable=1`) and picks a diverse
//!   coverage set of RAW and non-RAW edited photos, emitting `manifest.json`
//!   and an LRC Library Filter list into `--out`.
//! - `compare`: renders the manifest photos headlessly through Rekesz's real
//!   `RenderPipeline` (writing all temporary outputs/caches inside `--workdir`),
//!   compares against LRC-exported sRGB references in `<workdir>/lrc-refs/`,
//!   and emits `scorecard.json` + an interactive `report.html`.

#[path = "develop_parity/metrics.rs"]
mod metrics;
#[path = "develop_parity/report.rs"]
mod report;
#[path = "develop_parity/select.rs"]
mod select;

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use image::imageops::FilterType;
use rekesz::{
    catalog::{DevelopRecipe, RENDERER_MODEL_VERSION},
    rendering::{
        RenderIdentity, RenderMode, RenderVariant,
        pipeline::{RenderInvocation, RenderPipeline},
    },
    scheduler::TaskPriority,
};
use serde::{Deserialize, Serialize};

use metrics::ImageMetrics;

#[derive(Parser)]
#[command(name = "develop-parity")]
#[command(about = "Select and compare Lightroom Classic vs Rekesz develop renders")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scan a Lightroom catalog read-only and pick a diverse parity benchmark set.
    Select {
        /// Photo library root (read-only).
        #[arg(long)]
        root: PathBuf,
        /// Path to Lightroom Classic `.lrcat` file (opened immutable read-only).
        #[arg(long)]
        catalog: PathBuf,
        /// Output working directory outside the photo library (e.g. `E:\rekesz\lrc-parity`).
        #[arg(long)]
        out: PathBuf,
        /// Target number of photos to select.
        #[arg(long, default_value_t = 48)]
        target_count: usize,
    },
    /// Render manifest photos with Rekesz and compare against LRC exports in `<workdir>/lrc-refs`.
    Compare {
        /// Working directory created by `select` containing `manifest.json` and `lrc-refs/`.
        #[arg(long)]
        workdir: PathBuf,
        /// Optional filter: only compare items matching any of these ids, filenames, or tags.
        #[arg(long)]
        only: Vec<String>,
        /// Optional previous `scorecard.json` to print deltas against.
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// Worker concurrency for `RenderPipeline`.
        #[arg(long, default_value_t = 4)]
        parallelism: usize,
        /// RAW decode concurrency for `RenderPipeline`.
        #[arg(long, default_value_t = 2)]
        raw_parallelism: usize,
        /// Re-read normalized DevelopRecipes from the Lightroom catalog (read-only)
        /// for the existing manifest photos, keeping their IDs and order unchanged.
        #[arg(long, default_value_t = false)]
        refresh_recipes: bool,
    },
    /// Dump the raw read-only Lightroom Lua develop settings text for selected manifest IDs.
    Dump {
        /// Working directory containing `manifest.json`.
        #[arg(long)]
        workdir: PathBuf,
        /// Manifest IDs or filename substrings to dump.
        #[arg(long)]
        only: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParityManifest {
    pub library_root: PathBuf,
    pub lightroom_catalog: PathBuf,
    pub items: Vec<ManifestItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestItem {
    pub id: String,
    pub relative_path: PathBuf,
    pub source_path: PathBuf,
    pub file_name: String,
    pub stem: String,
    pub extension: String,
    pub stem_occurrences_in_catalog: usize,
    pub file_name_occurrences_in_catalog: usize,
    pub is_raw: bool,
    pub process_version: String,
    pub camera_profile: Option<String>,
    pub look_name: Option<String>,
    pub buckets: Vec<String>,
    pub active_tags: Vec<String>,
    pub recipe: DevelopRecipe,
    pub unsupported_properties: Vec<String>,
    pub fidelity_warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AggregateMetrics {
    pub count: usize,
    pub delta_e_mean: f64,
    pub delta_e_median: f64,
    pub delta_e_p95: f64,
    pub delta_l_mean: f64,
    pub delta_chroma_mean: f64,
    pub edge_correlation: f64,
    pub ssim: f64,
    pub fine_detail_ratio: f64,
    pub mid_contrast_ratio: f64,
    pub coarse_contrast_ratio: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ItemComparison {
    pub id: String,
    pub relative_path: String,
    pub file_name: String,
    pub is_raw: bool,
    pub process_version: String,
    pub camera_profile: Option<String>,
    pub look_name: Option<String>,
    pub buckets: Vec<String>,
    pub active_tags: Vec<String>,
    pub unsupported_properties: Vec<String>,
    pub fidelity_warnings: Vec<String>,
    pub recipe: DevelopRecipe,
    pub lrc_rel_path: String,
    #[serde(default)]
    pub before_rel_path: Option<String>,
    pub rekesz_rel_path: String,
    pub diff_rel_path: String,
    pub render_ms: u64,
    pub metrics: ImageMetrics,
    #[serde(default)]
    pub before_metrics: Option<ImageMetrics>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scorecard {
    pub renderer_model: u32,
    pub manifest_count: usize,
    pub compared_count: usize,
    pub missing_refs: Vec<String>,
    pub aggregate: AggregateMetrics,
    #[serde(default)]
    pub baseline_aggregate: Option<AggregateMetrics>,
    pub by_tag: BTreeMap<String, AggregateMetrics>,
    #[serde(default)]
    pub baseline_by_tag: BTreeMap<String, AggregateMetrics>,
    pub items: Vec<ItemComparison>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Select {
            root,
            catalog,
            out,
            target_count,
        } => select::run_select(&root, &catalog, &out, target_count),
        Command::Compare {
            workdir,
            only,
            baseline,
            parallelism,
            raw_parallelism,
            refresh_recipes,
        } => run_compare(
            &workdir,
            &only,
            baseline.as_deref(),
            parallelism.max(1),
            raw_parallelism.max(1),
            refresh_recipes,
        ),
        Command::Dump { workdir, only } => run_dump(&workdir, &only),
    }
}

fn run_dump(workdir: &Path, only: &[String]) -> Result<()> {
    let manifest_path = workdir.join("manifest.json");
    let manifest: ParityManifest = serde_json::from_str(&fs::read_to_string(&manifest_path)?)?;
    let mut escaped = String::new();
    for ch in manifest.lightroom_catalog.to_string_lossy().chars() {
        match ch {
            '%' => escaped.push_str("%25"),
            '?' => escaped.push_str("%3F"),
            '#' => escaped.push_str("%23"),
            other => escaped.push(other),
        }
    }
    let uri = format!("file:{escaped}?mode=ro&immutable=1");
    let conn = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    let mut stmt = conn.prepare(
        "SELECT rf.absolutePath, f.pathFromRoot, file.baseName, file.extension, ds.text \
         FROM Adobe_images image \
         JOIN AgLibraryFile file ON file.id_local = image.rootFile \
         JOIN AgLibraryFolder f ON f.id_local = file.folder \
         JOIN AgLibraryRootFolder rf ON rf.id_local = f.rootFolder \
         JOIN Adobe_imageDevelopSettings ds ON ds.image = image.id_local \
         WHERE file.baseName = ?1 AND lower(file.extension) = lower(?2)",
    )?;
    for item in &manifest.items {
        if !matches_only_filter(item, only) {
            continue;
        }
        let rel_norm = item
            .relative_path
            .to_string_lossy()
            .replace('\\', "/")
            .to_lowercase();
        let mut rows = stmt.query([&item.stem, &item.extension])?;
        while let Some(row) = rows.next()? {
            let folder: String = row.get(1)?;
            let base: String = row.get(2)?;
            let ext: String = row.get(3)?;
            let text: Option<String> = row.get(4)?;
            let cand = format!("{folder}{base}.{ext}")
                .replace('\\', "/")
                .to_lowercase();
            if cand.ends_with(&rel_norm) || rel_norm.ends_with(&cand) {
                println!("=== {} ({}) ===", item.id, item.relative_path.display());
                if let Some(t) = text {
                    println!("{t}");
                }
                if item.is_raw
                    && let Ok(source) = rawler::rawsource::RawSource::new(&item.source_path)
                    && let Ok(decoder) = rawler::global_loader().get_decoder(&source)
                    && let Ok(raw) = decoder.raw_image(
                        &source,
                        &rawler::decoders::RawDecodeParams::default(),
                        false,
                    )
                {
                    let meta = decoder
                        .raw_metadata(&source, &rawler::decoders::RawDecodeParams::default());
                    println!(
                        "--- RECIPE: {:?}\n--- RAW META: {:?}\n--- RAW DEBUG: model={:?} clean={:?} cpp={} bps={} black={:?} white={:?} as_shot_wb={:?} neutral_wb={:?} matrices={:?}",
                        item.recipe,
                        meta.as_ref().map(|m| &m.exif),
                        raw.model,
                        raw.clean_model,
                        raw.cpp,
                        raw.bps,
                        raw.blacklevel.levels,
                        raw.whitelevel.0,
                        raw.wb_coeffs,
                        raw.neutralwb(),
                        raw.color_matrix
                    );
                    if raw.cpp == 1
                        && let rawler::RawImageData::Integer(ref data) = raw.data
                    {
                        let w = raw.width;
                        let h = raw.height;
                        if data.len() >= w.saturating_mul(h) {
                            for (ry, rx) in [(0usize, 0usize), (0, 1), (1, 0), (1, 1)] {
                                let mut sample = Vec::new();
                                let mut y = ry;
                                while y < h {
                                    let row = y * w;
                                    let mut x = rx;
                                    while x < w {
                                        sample.push(data[row + x]);
                                        x += 16;
                                    }
                                    y += 16;
                                }
                                if sample.is_empty() {
                                    continue;
                                }
                                sample.sort_unstable();
                                let n = sample.len();
                                println!(
                                    "--- BAYER ({ry},{rx}): p50={} p90={} p95={} p99={} max={}",
                                    sample[n * 50 / 100],
                                    sample[n * 90 / 100],
                                    sample[n * 95 / 100],
                                    sample[n * 99 / 100],
                                    sample[n - 1],
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn run_compare(
    workdir: &Path,
    only: &[String],
    baseline_path: Option<&Path>,
    parallelism: usize,
    raw_parallelism: usize,
    refresh_recipes: bool,
) -> Result<()> {
    let manifest_path = workdir.join("manifest.json");
    let manifest_raw = fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let mut manifest: ParityManifest = serde_json::from_str(&manifest_raw)
        .with_context(|| format!("failed to parse {}", manifest_path.display()))?;

    if refresh_recipes {
        eprintln!(
            "Refreshing recipes read-only from {}",
            manifest.lightroom_catalog.display()
        );
        let inspected = rekesz::catalog::inspect_lightroom_recipes(
            &manifest.library_root,
            &manifest.lightroom_catalog,
            0,
        )?;
        let by_rel: HashMap<PathBuf, rekesz::catalog::LightroomInspectedEntry> = inspected
            .entries
            .into_iter()
            .map(|e| (e.relative_path.clone(), e))
            .collect();
        let mut updated = 0_usize;
        for item in &mut manifest.items {
            if let Some(fresh) = by_rel.get(&item.relative_path)
                && fresh.recipe != item.recipe
            {
                item.recipe = fresh.recipe.clone();
                item.active_tags = select::active_tags(fresh);
                item.unsupported_properties = fresh.unsupported_properties.clone();
                item.fidelity_warnings = fresh.fidelity_warnings.clone();
                updated += 1;
            }
        }
        if updated > 0 {
            let refreshed_json = serde_json::to_string_pretty(&manifest)?;
            fs::write(&manifest_path, format!("{refreshed_json}\n"))?;
        }
        eprintln!("Refreshed {updated} manifest recipes.");
    }

    let refs_dir = workdir.join("lrc-refs");
    if !refs_dir.is_dir() {
        bail!(
            "missing LRC reference directory {}; export references there first",
            refs_dir.display()
        );
    }

    let renders_dir = workdir.join("rekesz-renders");
    let before_dir = workdir.join("rekesz-before");
    let lrc_pngs_dir = workdir.join("lrc-pngs");
    let diffs_dir = workdir.join("diffs");
    let cache_dir = workdir.join("cache");
    fs::create_dir_all(&renders_dir)?;
    fs::create_dir_all(&lrc_pngs_dir)?;
    fs::create_dir_all(&diffs_dir)?;
    fs::create_dir_all(&cache_dir)?;

    let baseline = match baseline_path {
        Some(path) => {
            let text = fs::read_to_string(path)
                .with_context(|| format!("failed to read baseline {}", path.display()))?;
            Some(serde_json::from_str::<Scorecard>(&text)?)
        }
        None => {
            let auto_baseline = workdir.join("scorecard-baseline.json");
            if auto_baseline.is_file() {
                fs::read_to_string(&auto_baseline)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Scorecard>(&t).ok())
            } else {
                None
            }
        }
    };
    let before_metrics_by_id: HashMap<String, ImageMetrics> = baseline
        .as_ref()
        .map(|b| {
            b.items
                .iter()
                .map(|it| (it.id.clone(), it.metrics.clone()))
                .collect()
        })
        .unwrap_or_default();

    let ref_index = index_reference_images(&refs_dir)?;
    let pipeline =
        RenderPipeline::with_source_cache_capacity(cache_dir, parallelism, raw_parallelism, 4);
    let cancelled = Arc::new(AtomicBool::new(false));

    let mut compared = Vec::<ItemComparison>::new();
    let mut missing_refs = Vec::<String>::new();

    for item in &manifest.items {
        if !matches_only_filter(item, only) {
            continue;
        }
        let Some(lrc_ref_path) = resolve_lrc_ref(&ref_index, item) else {
            missing_refs.push(format!("{} ({})", item.id, item.file_name));
            continue;
        };

        let started = Instant::now();
        let lrc_img = image::open(&lrc_ref_path)
            .with_context(|| format!("failed to decode LRC ref {}", lrc_ref_path.display()))?
            .to_rgb8();
        let (ref_w, ref_h) = lrc_img.dimensions();

        let digest = item.recipe.digest()?;
        let identity = RenderIdentity {
            mode: RenderMode::Developed,
            recipe_digest: digest,
            renderer_model: RENDERER_MODEL_VERSION,
        };
        let rendered = pipeline
            .render_with_recipe(
                RenderInvocation {
                    path: item.source_path.clone(),
                    variant: RenderVariant::Full,
                    render_identity: identity,
                    recipe: Some(&item.recipe),
                    priority: TaskPriority::Interactive,
                    durable_cache_write: false,
                },
                &cancelled,
            )
            .map_err(|error| {
                anyhow::anyhow!(
                    "failed to render {} ({}): {error}",
                    item.id,
                    item.source_path.display()
                )
            })?;

        let rek_full_w = rendered.image.width();
        let rek_full_h = rendered.image.height();
        let rekesz_resized = if rek_full_w == ref_w && rek_full_h == ref_h {
            rendered.image.to_rgb8()
        } else {
            rendered
                .image
                .resize_exact(ref_w, ref_h, FilterType::Lanczos3)
                .to_rgb8()
        };

        let (item_metrics, heatmap) =
            metrics::evaluate_pair(&lrc_img, &rekesz_resized, [rek_full_w, rek_full_h]);
        let render_ms = started.elapsed().as_millis() as u64;

        let rekesz_png_name = format!("{}.png", item.id);
        let diff_png_name = format!("{}_diff.png", item.id);
        rekesz_resized
            .save(renders_dir.join(&rekesz_png_name))
            .with_context(|| format!("failed to save {rekesz_png_name}"))?;
        heatmap
            .save(diffs_dir.join(&diff_png_name))
            .with_context(|| format!("failed to save {diff_png_name}"))?;

        let lrc_ext = lrc_ref_path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let lrc_rel_path = if matches!(lrc_ext.as_str(), "tif" | "tiff") {
            // Browsers cannot render TIFF in <img> tags; mirror a lossless PNG for report.html.
            let lrc_png_name = format!("{}.png", item.id);
            lrc_img
                .save(lrc_pngs_dir.join(&lrc_png_name))
                .with_context(|| format!("failed to save {lrc_png_name}"))?;
            format!("lrc-pngs/{lrc_png_name}")
        } else {
            let lrc_file_name = lrc_ref_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&item.file_name);
            format!("lrc-refs/{lrc_file_name}")
        };

        eprintln!(
            "[{:>2}] {:<26} {:<3}  dE={:5.2} (p95 {:5.2})  dL={:+5.2}  edge={:.4}  F/M/C={:.2}/{:.2}/{:.2}  ({}ms)",
            compared.len() + 1,
            item.file_name,
            if item.is_raw { "RAW" } else { "STD" },
            item_metrics.delta_e_mean,
            item_metrics.delta_e_p95,
            item_metrics.delta_l_mean,
            item_metrics.edge_correlation,
            item_metrics.fine_detail_ratio,
            item_metrics.mid_contrast_ratio,
            item_metrics.coarse_contrast_ratio,
            render_ms,
        );

        let before_rel_path = before_dir
            .join(&rekesz_png_name)
            .is_file()
            .then(|| format!("rekesz-before/{rekesz_png_name}"));
        let before_metrics = before_metrics_by_id.get(&item.id).cloned();

        compared.push(ItemComparison {
            id: item.id.clone(),
            relative_path: item.relative_path.display().to_string(),
            file_name: item.file_name.clone(),
            is_raw: item.is_raw,
            process_version: item.process_version.clone(),
            camera_profile: item.camera_profile.clone(),
            look_name: item.look_name.clone(),
            buckets: item.buckets.clone(),
            active_tags: item.active_tags.clone(),
            unsupported_properties: item.unsupported_properties.clone(),
            fidelity_warnings: item.fidelity_warnings.clone(),
            recipe: item.recipe.clone(),
            lrc_rel_path,
            before_rel_path,
            rekesz_rel_path: format!("rekesz-renders/{rekesz_png_name}"),
            diff_rel_path: format!("diffs/{diff_png_name}"),
            render_ms,
            metrics: item_metrics,
            before_metrics,
        });
    }

    if compared.is_empty() {
        bail!(
            "no LRC reference images matched in {} ({} missing); export references from Lightroom Classic first",
            refs_dir.display(),
            missing_refs.len()
        );
    }

    let aggregate = aggregate_items(&compared);
    let mut tag_groups = BTreeMap::<String, Vec<&ItemComparison>>::new();
    for item in &compared {
        for tag in &item.active_tags {
            tag_groups.entry(tag.clone()).or_default().push(item);
        }
    }
    let by_tag: BTreeMap<String, AggregateMetrics> = tag_groups
        .into_iter()
        .map(|(tag, group)| (tag, aggregate_refs(&group)))
        .collect();

    let scorecard = Scorecard {
        renderer_model: RENDERER_MODEL_VERSION,
        manifest_count: manifest.items.len(),
        compared_count: compared.len(),
        missing_refs,
        aggregate,
        baseline_aggregate: baseline.as_ref().map(|b| b.aggregate.clone()),
        by_tag,
        baseline_by_tag: baseline
            .as_ref()
            .map(|b| b.by_tag.clone())
            .unwrap_or_default(),
        items: compared,
    };

    let scorecard_path = workdir.join("scorecard.json");
    let json = serde_json::to_string_pretty(&scorecard)?;
    fs::write(&scorecard_path, format!("{json}\n"))
        .with_context(|| format!("failed to write {}", scorecard_path.display()))?;
    report::write_html_report(workdir, &scorecard)?;

    print_scorecard_summary(&scorecard, baseline.as_ref(), workdir);
    Ok(())
}

fn index_reference_images(dir: &Path) -> Result<HashMap<String, PathBuf>> {
    let mut index = HashMap::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !matches!(
            ext.as_str(),
            "png" | "tif" | "tiff" | "jpg" | "jpeg" | "webp"
        ) {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            index.insert(stem.to_ascii_lowercase(), path.clone());
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            index.insert(name.to_ascii_lowercase(), path);
        }
    }
    Ok(index)
}

fn resolve_lrc_ref(index: &HashMap<String, PathBuf>, item: &ManifestItem) -> Option<PathBuf> {
    index
        .get(&item.id.to_ascii_lowercase())
        .or_else(|| index.get(&item.stem.to_ascii_lowercase()))
        .or_else(|| index.get(&item.file_name.to_ascii_lowercase()))
        .cloned()
}

fn matches_only_filter(item: &ManifestItem, only: &[String]) -> bool {
    if only.is_empty() {
        return true;
    }
    only.iter().any(|needle| {
        let n = needle.to_ascii_lowercase();
        item.id.to_ascii_lowercase().contains(&n)
            || item.file_name.to_ascii_lowercase().contains(&n)
            || item
                .active_tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case(needle))
            || item.buckets.iter().any(|b| b.eq_ignore_ascii_case(needle))
    })
}

fn aggregate_items(items: &[ItemComparison]) -> AggregateMetrics {
    let refs: Vec<&ItemComparison> = items.iter().collect();
    aggregate_refs(&refs)
}

fn aggregate_refs(items: &[&ItemComparison]) -> AggregateMetrics {
    let n = items.len().max(1) as f64;
    let avg = |f: fn(&ImageMetrics) -> f64| items.iter().map(|i| f(&i.metrics)).sum::<f64>() / n;
    AggregateMetrics {
        count: items.len(),
        delta_e_mean: avg(|m| m.delta_e_mean),
        delta_e_median: avg(|m| m.delta_e_median),
        delta_e_p95: avg(|m| m.delta_e_p95),
        delta_l_mean: avg(|m| m.delta_l_mean),
        delta_chroma_mean: avg(|m| m.delta_chroma_mean),
        edge_correlation: avg(|m| m.edge_correlation),
        ssim: avg(|m| m.ssim),
        fine_detail_ratio: avg(|m| m.fine_detail_ratio),
        mid_contrast_ratio: avg(|m| m.mid_contrast_ratio),
        coarse_contrast_ratio: avg(|m| m.coarse_contrast_ratio),
    }
}

fn print_scorecard_summary(scorecard: &Scorecard, baseline: Option<&Scorecard>, workdir: &Path) {
    let a = &scorecard.aggregate;
    println!(
        "\n=== Develop Parity Summary ({} / {} photos) ===",
        scorecard.compared_count, scorecard.manifest_count
    );
    if let Some(prev) = baseline {
        let pa = &prev.aggregate;
        println!(
            "Overall:  dE2000 mean={:.2} ({:+.2})  med={:.2} ({:+.2})  p95={:.2} ({:+.2})  edge={:.4} ({:+.4})  F/M/C={:.2}/{:.2}/{:.2}",
            a.delta_e_mean,
            a.delta_e_mean - pa.delta_e_mean,
            a.delta_e_median,
            a.delta_e_median - pa.delta_e_median,
            a.delta_e_p95,
            a.delta_e_p95 - pa.delta_e_p95,
            a.edge_correlation,
            a.edge_correlation - pa.edge_correlation,
            a.fine_detail_ratio,
            a.mid_contrast_ratio,
            a.coarse_contrast_ratio,
        );
    } else {
        println!(
            "Overall:  dE2000 mean={:.2}  med={:.2}  p95={:.2}  dL={:+.2}  edge={:.4}  F/M/C={:.2}/{:.2}/{:.2}",
            a.delta_e_mean,
            a.delta_e_median,
            a.delta_e_p95,
            a.delta_l_mean,
            a.edge_correlation,
            a.fine_detail_ratio,
            a.mid_contrast_ratio,
            a.coarse_contrast_ratio,
        );
    }

    println!("\nPer-tag averages (sorted by dE p95 desc):");
    let mut tags: Vec<(&String, &AggregateMetrics)> = scorecard.by_tag.iter().collect();
    tags.sort_by(|a, b| b.1.delta_e_p95.total_cmp(&a.1.delta_e_p95));
    for (tag, s) in tags {
        let delta_str = baseline
            .and_then(|b| b.by_tag.get(tag))
            .map(|p| format!(" ({:+.2})", s.delta_e_mean - p.delta_e_mean))
            .unwrap_or_default();
        println!(
            "  {tag:<18} n={:<2}  dE={:5.2}{:<8}  p95={:5.2}  dL={:+5.2}  edge={:.4}  F/M/C={:.2}/{:.2}/{:.2}",
            s.count,
            s.delta_e_mean,
            delta_str,
            s.delta_e_p95,
            s.delta_l_mean,
            s.edge_correlation,
            s.fine_detail_ratio,
            s.mid_contrast_ratio,
            s.coarse_contrast_ratio,
        );
    }
    if !scorecard.missing_refs.is_empty() {
        println!("\nMissing LRC refs ({}):", scorecard.missing_refs.len());
        for m in scorecard.missing_refs.iter().take(10) {
            println!("  - {m}");
        }
        if scorecard.missing_refs.len() > 10 {
            println!("  ... and {} more", scorecard.missing_refs.len() - 10);
        }
    }
    println!("\nWrote:");
    println!("  scorecard: {}", workdir.join("scorecard.json").display());
    println!("  report:    {}", workdir.join("report.html").display());
}
