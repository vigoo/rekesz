//! Multi-stage metadata + visual perceptual photo matcher.
//!
//! Never trusts filename or timestamp alone: every match is visually verified
//! against the Rekesz-rendered (with develop recipe) thumbnail using
//! luminance, edge-gradient, and chrominance zero-mean normalized
//! cross-correlation (ZNCC), with crop-tolerant fallback and full-album visual
//! search for EXIF-stripped photos.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use anyhow::{Result, bail};
use chrono::NaiveDateTime;
use image::{DynamicImage, GenericImageView, codecs::jpeg::JpegEncoder, imageops::FilterType};
use rayon::prelude::*;

use rekesz::{
    catalog::{Crop, DevelopRecipe, RENDERER_MODEL_VERSION},
    rendering::{
        RenderIdentity, RenderVariant,
        pipeline::{RenderInvocation, RenderPipeline},
    },
    scheduler::{
        ResourceKind, TaskPriority, TrackedTaskKind, TrackedTaskStatus, shared_compute_pool,
    },
    stories::media::render_identity_for_recipe,
};

use super::{
    catalog_index::{
        CatalogAsset, CatalogFileExif, CatalogIndex, ScopedCandidates, read_catalog_file_exif,
    },
    exposure::{ExposureClient, ExposureImageMeta, ExposurePhoto, write_atomic},
};

const MATCH_THUMB_CACHE_VERSION: &str = "v2";

const SIG_SIZE: u32 = 32;
const THUMB_RENDER_WIDTH: u32 = 384;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MatchConfidence {
    Exact,
    High,
    Medium,
    Low,
    Unmatched,
}

impl MatchConfidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Unmatched => "unmatched",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PhotoMatchResult {
    pub exposure_key: String,
    pub exposure_thumb_path: Option<PathBuf>,
    pub matched_asset_id: Option<i64>,
    pub matched_rel_path: Option<PathBuf>,
    pub matched_thumb_path: Option<PathBuf>,
    pub matched_thumb_developed: bool,
    pub visual_score: f32,
    pub runner_up_score: f32,
    pub runner_up_rel_path: Option<PathBuf>,
    pub confidence: MatchConfidence,
    pub reason: String,
}

/// Compact visual fingerprint computed from a 256px thumbnail.
#[derive(Clone, Debug)]
pub struct VisualSignature {
    pub width: u32,
    pub height: u32,
    pub y_norm: Vec<f32>,
    pub grad_norm: Vec<f32>,
    pub cb_norm: Vec<f32>,
    pub cr_norm: Vec<f32>,
    pub has_chroma: bool,
}

impl VisualSignature {
    pub fn aspect_ratio(&self) -> f32 {
        if self.width == 0 || self.height == 0 {
            1.5
        } else {
            self.width as f32 / self.height as f32
        }
    }

    pub fn from_image(img: &DynamicImage) -> Self {
        let (width, height) = img.dimensions();
        let small = img
            .resize_exact(SIG_SIZE, SIG_SIZE, FilterType::Triangle)
            .to_rgb8();
        let n = (SIG_SIZE * SIG_SIZE) as usize;
        let mut y = Vec::with_capacity(n);
        let mut cb = Vec::with_capacity(n);
        let mut cr = Vec::with_capacity(n);

        for px in small.pixels() {
            let r = f32::from(px[0]);
            let g = f32::from(px[1]);
            let b = f32::from(px[2]);
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            y.push(luma);
            cb.push(-0.168736 * r - 0.331264 * g + 0.5 * b);
            cr.push(0.5 * r - 0.418688 * g - 0.081312 * b);
        }

        let grad = compute_gradient_grid(&y, SIG_SIZE as usize, SIG_SIZE as usize);
        let chroma_var = variance(&cb) + variance(&cr);
        let has_chroma = chroma_var > 25.0;

        Self {
            width,
            height,
            y_norm: normalize_zero_mean_unit(&y),
            grad_norm: normalize_zero_mean_unit(&grad),
            cb_norm: normalize_zero_mean_unit(&cb),
            cr_norm: normalize_zero_mean_unit(&cr),
            has_chroma,
        }
    }

    pub fn similarity(&self, other: &Self) -> f32 {
        let y_sim = dot(&self.y_norm, &other.y_norm);
        let g_sim = dot(&self.grad_norm, &other.grad_norm);
        let raw = if self.has_chroma && other.has_chroma {
            let cb_sim = dot(&self.cb_norm, &other.cb_norm);
            let cr_sim = dot(&self.cr_norm, &other.cr_norm);
            0.55 * y_sim + 0.27 * g_sim + 0.09 * cb_sim + 0.09 * cr_sim
        } else if self.has_chroma != other.has_chroma {
            // One is B&W, the other is strongly colored: slight penalty on top of luma+grad
            (0.65 * y_sim + 0.35 * g_sim) - 0.08
        } else {
            0.65 * y_sim + 0.35 * g_sim
        };
        raw.clamp(-1.0, 1.0)
    }
}

/// Computes crop-tolerant visual similarity when aspect ratios differ (e.g. cropped cover).
fn crop_tolerant_similarity(exp_img: &DynamicImage, cat_img: &DynamicImage) -> f32 {
    let (ew, eh) = exp_img.dimensions();
    let (cw, ch) = cat_img.dimensions();
    if ew == 0 || eh == 0 || cw == 0 || ch == 0 {
        return -1.0;
    }
    let exp_ar = ew as f32 / eh as f32;
    let cat_ar = cw as f32 / ch as f32;
    let exp_sig = VisualSignature::from_image(exp_img);
    let mut best = exp_sig.similarity(&VisualSignature::from_image(cat_img));

    if (cat_ar / exp_ar - 1.0).abs() <= 0.05 {
        return best;
    }

    let (bw, bh) = cat_img.dimensions();
    if bw < 16 || bh < 16 {
        return best;
    }
    let big_ar = bw as f32 / bh as f32;
    if big_ar > exp_ar {
        let crop_w = ((bh as f32 * exp_ar).round() as u32).clamp(16, bw);
        let slack = bw.saturating_sub(crop_w);
        for frac in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            let x = ((slack as f32) * frac).round() as u32;
            let sub = cat_img.crop_imm(x, 0, crop_w, bh);
            let s = exp_sig.similarity(&VisualSignature::from_image(&sub));
            if s > best {
                best = s;
            }
        }
    } else {
        let crop_h = ((bw as f32 / exp_ar).round() as u32).clamp(16, bh);
        let slack = bh.saturating_sub(crop_h);
        for frac in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            let y = ((slack as f32) * frac).round() as u32;
            let sub = cat_img.crop_imm(0, y, bw, crop_h);
            let s = exp_sig.similarity(&VisualSignature::from_image(&sub));
            if s > best {
                best = s;
            }
        }
    }

    best
}

pub struct StoryMatcher<'a> {
    catalog: &'a CatalogIndex,
    scope: &'a ScopedCandidates,
    scoped_set: HashSet<usize>,
    pipeline: &'a RenderPipeline,
    client: &'a ExposureClient,
    cancelled: &'a Arc<AtomicBool>,
    /// Lazily populated header-only EXIF for scoped catalog files.
    candidate_exif: HashMap<usize, CatalogFileExif>,
    full_exif_scanned: bool,
    /// Cached rendered 256px catalog thumbnails & visual signatures (lazy per asset index).
    rendered_sigs: HashMap<usize, VisualSignature>,
    rendered_thumbs: HashMap<usize, PathBuf>,
    recipe_scope_indexed: bool,
    full_scope_indexed: bool,
    matched_thumb_dir: PathBuf,
}

impl<'a> StoryMatcher<'a> {
    pub fn new(
        catalog: &'a CatalogIndex,
        scope: &'a ScopedCandidates,
        pipeline: &'a RenderPipeline,
        client: &'a ExposureClient,
        cancelled: &'a Arc<AtomicBool>,
    ) -> Result<Self> {
        let matched_thumb_dir = client.cache_dir().join("matched_thumbs");
        fs::create_dir_all(&matched_thumb_dir)?;
        let scoped_set: HashSet<usize> = scope.candidate_indices.iter().copied().collect();
        Ok(Self {
            catalog,
            scope,
            scoped_set,
            pipeline,
            client,
            cancelled,
            candidate_exif: HashMap::new(),
            full_exif_scanned: false,
            rendered_sigs: HashMap::new(),
            rendered_thumbs: HashMap::new(),
            recipe_scope_indexed: false,
            full_scope_indexed: false,
            matched_thumb_dir,
        })
    }

    /// Matches a single body photo from Exposure to its original catalog asset.
    pub fn match_body_photo(
        &mut self,
        photo: &ExposurePhoto,
        header_meta: &ExposureImageMeta,
        already_used_assets: &HashSet<i64>,
    ) -> Result<PhotoMatchResult> {
        if self.cancelled.load(Ordering::Acquire) {
            bail!("photo matching cancelled");
        }
        let (exp_thumb_path, exp_img) = self
            .client
            .fetch_thumbnail_256(&photo.photo_key, &photo.asset_url)?;
        let exp_sig = VisualSignature::from_image(&exp_img);
        let effective_meta = merge_meta(header_meta, photo);

        let used_shots = self.build_used_shot_set(already_used_assets);

        // Stage 1 (ultra-fast): exact preserved XMP filename / stem inside scoped pool.
        let filename_candidates = self.narrow_candidates_by_filename(&effective_meta);
        for &idx in &filename_candidates {
            self.ensure_exif_for_asset(idx);
        }
        let mut scored = self.score_candidate_subset(
            &filename_candidates,
            &exp_img,
            &exp_sig,
            &effective_meta,
            already_used_assets,
            &used_shots,
        );
        self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);

        let catalog = self.catalog;
        let is_confirmed = |list: &[ScoredCandidate]| {
            let Some(top) = list.first() else {
                return false;
            };
            if top.notes.contains(&"duplicate-penalty") {
                return false;
            }
            let has_time =
                top.notes.contains(&"exif-time-exact") || top.notes.contains(&"exif-time-tz");
            let has_name = top.notes.contains(&"xmp-filename") || top.notes.contains(&"xmp-stem");
            let has_strong = has_name || has_time;
            let best_asset = &catalog.assets[top.asset_idx];
            let distinct_runner_up = list.iter().skip(1).find(|c| {
                // Only ignore an already-used burst sibling when the unused winner scores at least
                // as well visually; if an already-used photo scores *higher*, keep it as runner-up
                // so a re-upload or missing burst frame doesn't produce a fake positive margin.
                if c.notes.contains(&"duplicate-penalty") && c.visual_score <= top.visual_score {
                    return false;
                }
                let a = &catalog.assets[c.asset_idx];
                !(a.dir_rel == best_asset.dir_rel && a.stem_lower == best_asset.stem_lower)
            });
            let clear_margin =
                distinct_runner_up.is_some_and(|r| (top.visual_score - r.visual_score) >= 0.06);
            (top.visual_score >= 0.88 && (has_strong || clear_margin))
                || (top.visual_score >= 0.80 && has_strong)
                || (top.visual_score >= 0.65 && has_name && has_time)
        };

        // Stage 2: lazy EXIF scan of scoped album -> narrow by DateTimeOriginal or EXIF settings.
        if !is_confirmed(&scored) {
            self.ensure_full_scope_exif();
            if self.cancelled.load(Ordering::Acquire) {
                bail!("photo matching cancelled");
            }
            let exif_candidates = self.narrow_candidates_by_exif(&effective_meta);
            if !exif_candidates.is_empty() {
                let mut combined = filename_candidates;
                for idx in exif_candidates {
                    if !combined.contains(&idx) {
                        combined.push(idx);
                    }
                }
                let stage2 = self.score_candidate_subset(
                    &combined,
                    &exp_img,
                    &exp_sig,
                    &effective_meta,
                    already_used_assets,
                    &used_shots,
                );
                scored = merge_scored_candidates(scored, stage2, self.catalog);
                self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);
            }
        }

        // Stage 3a: recipe-first visual scan (Lightroom-edited photos in scoped album first!).
        let mut used_full_visual_scan = false;
        if !is_confirmed(&scored) {
            self.ensure_recipe_scope_signatures();
            if self.cancelled.load(Ordering::Acquire) {
                bail!("photo matching cancelled");
            }
            if self
                .scope
                .candidate_indices
                .iter()
                .all(|&idx| self.catalog.assets[idx].has_recipe)
            {
                used_full_visual_scan = true;
            }
            let stage3a = self.score_indexed_visual(
                &exp_img,
                &exp_sig,
                &effective_meta,
                already_used_assets,
                &used_shots,
                false,
            );
            scored = merge_scored_candidates(scored, stage3a, self.catalog);
            self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);
        }

        // Stage 3b: full-album visual scan (remaining un-edited files in scoped album).
        if !is_confirmed(&scored) {
            self.ensure_full_scope_signatures();
            if self.cancelled.load(Ordering::Acquire) {
                bail!("photo matching cancelled");
            }
            used_full_visual_scan = true;
            let stage3b = self.score_indexed_visual(
                &exp_img,
                &exp_sig,
                &effective_meta,
                already_used_assets,
                &used_shots,
                false,
            );
            scored = merge_scored_candidates(scored, stage3b, self.catalog);
            self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);
        }

        if self.cancelled.load(Ordering::Acquire) {
            bail!("photo matching cancelled");
        }

        Ok(self.finalize_match(
            photo.photo_key.clone(),
            Some(exp_thumb_path),
            scored,
            used_full_visual_scan,
        ))
    }

    /// Matches the story's cover photo (checking already-matched body photos first,
    /// then filename/EXIF + full visual search with crop tolerance).
    pub fn match_cover_photo(
        &mut self,
        cache_key: &str,
        cover_url: &str,
        cover_file_name: Option<&str>,
        header_meta: &ExposureImageMeta,
        matched_body_assets: &[(Option<String>, usize)],
    ) -> Result<PhotoMatchResult> {
        if self.cancelled.load(Ordering::Acquire) {
            bail!("cover photo matching cancelled");
        }
        let (exp_thumb_path, exp_img) = self.client.fetch_thumbnail_256(cache_key, cover_url)?;
        let exp_sig = VisualSignature::from_image(&exp_img);
        let empty_used = HashSet::new();
        let empty_shots = HashSet::new();

        // 1. Check filename candidates + matched body photos first (very often cover is in story!).
        let mut priority_indices: Vec<usize> = Vec::new();
        let mut seen = HashSet::new();
        for idx in self.narrow_candidates_by_filename(header_meta) {
            if seen.insert(idx) {
                priority_indices.push(idx);
            }
        }
        if let Some(cfn) = cover_file_name {
            for (upload_fn, idx) in matched_body_assets {
                if upload_fn.as_deref() == Some(cfn) && seen.insert(*idx) {
                    priority_indices.push(*idx);
                }
            }
        }
        for (_, idx) in matched_body_assets {
            if seen.insert(*idx) {
                priority_indices.push(*idx);
            }
        }
        for &idx in &priority_indices {
            self.ensure_exif_for_asset(idx);
        }

        let mut scored = self.score_candidate_subset(
            &priority_indices,
            &exp_img,
            &exp_sig,
            header_meta,
            &empty_used,
            &empty_shots,
        );
        self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);

        let catalog = self.catalog;
        let cover_confirmed = |list: &[ScoredCandidate]| {
            let Some(top) = list.first() else {
                return false;
            };
            let has_strong = top.notes.contains(&"xmp-filename")
                || top.notes.contains(&"xmp-stem")
                || top.notes.contains(&"exif-time-exact")
                || top.notes.contains(&"exif-time-tz");
            let best_asset = &catalog.assets[top.asset_idx];
            let distinct_runner_up = list.iter().skip(1).find(|c| {
                let a = &catalog.assets[c.asset_idx];
                !(a.dir_rel == best_asset.dir_rel && a.stem_lower == best_asset.stem_lower)
            });
            let clear_margin =
                distinct_runner_up.is_some_and(|r| (top.visual_score - r.visual_score) >= 0.06);
            top.visual_score >= 0.85 && (has_strong || clear_margin)
        };

        let mut confirmed = cover_confirmed(&scored);
        if !confirmed {
            self.ensure_full_scope_exif();
            if self.cancelled.load(Ordering::Acquire) {
                bail!("cover photo matching cancelled");
            }
            let exif_cands = self.narrow_candidates_by_exif(header_meta);
            if !exif_cands.is_empty() {
                for idx in exif_cands {
                    if seen.insert(idx) {
                        priority_indices.push(idx);
                    }
                }
                let stage2 = self.score_candidate_subset(
                    &priority_indices,
                    &exp_img,
                    &exp_sig,
                    header_meta,
                    &empty_used,
                    &empty_shots,
                );
                scored = merge_scored_candidates(scored, stage2, self.catalog);
                self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);
                confirmed = cover_confirmed(&scored);
            }
        }
        let mut used_full_visual_scan = false;
        if !confirmed {
            self.ensure_recipe_scope_signatures();
            if self.cancelled.load(Ordering::Acquire) {
                bail!("cover photo matching cancelled");
            }
            if self
                .scope
                .candidate_indices
                .iter()
                .all(|&idx| self.catalog.assets[idx].has_recipe)
            {
                used_full_visual_scan = true;
            }
            let stage3a = self.score_indexed_visual(
                &exp_img,
                &exp_sig,
                header_meta,
                &empty_used,
                &empty_shots,
                true,
            );
            scored = merge_scored_candidates(scored, stage3a, self.catalog);
            self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);
            if !cover_confirmed(&scored) {
                self.ensure_full_scope_signatures();
                if self.cancelled.load(Ordering::Acquire) {
                    bail!("cover photo matching cancelled");
                }
                used_full_visual_scan = true;
                let stage3b = self.score_indexed_visual(
                    &exp_img,
                    &exp_sig,
                    header_meta,
                    &empty_used,
                    &empty_shots,
                    true,
                );
                scored = merge_scored_candidates(scored, stage3b, self.catalog);
                self.refine_strong_meta_with_full_develop(&mut scored, &exp_img, &exp_sig);
            }
        }

        if self.cancelled.load(Ordering::Acquire) {
            bail!("cover photo matching cancelled");
        }

        Ok(self.finalize_match(
            cache_key.to_owned(),
            Some(exp_thumb_path),
            scored,
            used_full_visual_scan,
        ))
    }

    fn build_used_shot_set(
        &self,
        already_used_assets: &HashSet<i64>,
    ) -> HashSet<(PathBuf, String)> {
        let mut shots = HashSet::with_capacity(already_used_assets.len());
        for &asset_id in already_used_assets {
            if let Ok(idx) = self
                .catalog
                .assets
                .binary_search_by_key(&asset_id, |a| a.id)
            {
                let a = &self.catalog.assets[idx];
                shots.insert((a.dir_rel.clone(), a.stem_lower.clone()));
            }
        }
        shots
    }

    fn matched_thumb_path_for(&self, asset: &CatalogAsset) -> PathBuf {
        let recipe_tag = self
            .catalog
            .recipes
            .get(&asset.abs_path)
            .map(|r| hex::encode(&r.digest[..6]))
            .unwrap_or_else(|| "none".to_owned());
        let file_tag = fs::metadata(&asset.abs_path)
            .map(|m| {
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                format!("{}_{}", m.len(), mtime)
            })
            .unwrap_or_else(|_| "0_0".to_owned());
        self.matched_thumb_dir.join(format!(
            "{}_{}_{}_{}.jpg",
            asset.id, MATCH_THUMB_CACHE_VERSION, recipe_tag, file_tag
        ))
    }

    fn developed_thumb_path_for(&self, asset: &CatalogAsset) -> PathBuf {
        let recipe_tag = self
            .catalog
            .recipes
            .get(&asset.abs_path)
            .map(|r| hex::encode(&r.digest[..6]))
            .unwrap_or_else(|| "none".to_owned());
        let file_tag = fs::metadata(&asset.abs_path)
            .map(|m| {
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                format!("{}_{}", m.len(), mtime)
            })
            .unwrap_or_else(|_| "0_0".to_owned());
        self.matched_thumb_dir.join(format!(
            "{}_dev_m{}_{}_{}.jpg",
            asset.id, RENDERER_MODEL_VERSION, recipe_tag, file_tag
        ))
    }

    /// Ensures every matched winner that has a develop recipe gets a real full-develop
    /// thumbnail for the HTML report (also warming Rekesz's persistent thumbnail cache).
    pub fn render_developed_report_thumbs(&self, matches: &mut [&mut PhotoMatchResult]) {
        let mut unique_indices: Vec<usize> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        for m in matches.iter() {
            if let Some(asset_id) = m.matched_asset_id
                && seen.insert(asset_id)
                && let Ok(idx) = self
                    .catalog
                    .assets
                    .binary_search_by_key(&asset_id, |a| a.id)
                && self
                    .catalog
                    .recipes
                    .contains_key(&self.catalog.assets[idx].abs_path)
            {
                unique_indices.push(idx);
            }
        }
        if unique_indices.is_empty() {
            return;
        }

        let targets: Vec<(usize, PathBuf)> = unique_indices
            .into_iter()
            .map(|idx| {
                (
                    idx,
                    self.developed_thumb_path_for(&self.catalog.assets[idx]),
                )
            })
            .collect();
        let uncached_count = targets.iter().filter(|(_, p)| !p.is_file()).count();
        if uncached_count > 0 {
            println!(
                "  [report] rendering {uncached_count} developed thumbnails for HTML comparison..."
            );
        }

        let broker = self.pipeline.broker();
        let _task = broker.track_task(
            TrackedTaskKind::StoryBuild,
            format!("Render {} developed report thumbnails", targets.len()),
            TaskPriority::UserBatch,
            TrackedTaskStatus::Running,
            Some(Arc::clone(self.cancelled)),
        );
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 6)
            .min(targets.len());
        let next_pos = AtomicUsize::new(0);
        let catalog = self.catalog;
        let pipeline = self.pipeline;
        let cancelled = self.cancelled;

        let batches: Vec<Vec<(i64, PathBuf)>> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let next_pos = &next_pos;
                let targets = &targets;
                handles.push(scope.spawn(move || {
                    let mut out = Vec::new();
                    while !cancelled.load(Ordering::Acquire) {
                        let pos = next_pos.fetch_add(1, Ordering::Relaxed);
                        let Some(&(asset_idx, ref dev_path)) = targets.get(pos) else {
                            break;
                        };
                        let asset = &catalog.assets[asset_idx];
                        if dev_path.is_file() {
                            out.push((asset.id, dev_path.clone()));
                            continue;
                        }
                        let Some(recipe_entry) = catalog.recipes.get(&asset.abs_path) else {
                            continue;
                        };
                        let Ok(dev_identity) =
                            render_identity_for_recipe(Some(&recipe_entry.recipe))
                        else {
                            continue;
                        };
                        let Ok(rendered) = pipeline.render_with_recipe(
                            RenderInvocation {
                                path: asset.abs_path.clone(),
                                variant: RenderVariant::Thumbnail {
                                    width: THUMB_RENDER_WIDTH,
                                },
                                render_identity: dev_identity,
                                recipe: Some(&recipe_entry.recipe),
                                priority: TaskPriority::UserBatch,
                                durable_cache_write: true,
                            },
                            cancelled,
                        ) else {
                            continue;
                        };
                        if save_thumb_atomic(dev_path, &rendered.image).is_ok() {
                            out.push((asset.id, dev_path.clone()));
                        }
                    }
                    out
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });

        let mut by_id: HashMap<i64, PathBuf> = HashMap::new();
        for batch in batches {
            for (aid, path) in batch {
                by_id.insert(aid, path);
            }
        }
        for m in matches.iter_mut() {
            if let Some(aid) = m.matched_asset_id
                && let Some(dev_path) = by_id.get(&aid)
            {
                m.matched_thumb_path = Some(dev_path.clone());
                m.matched_thumb_developed = true;
            }
        }
    }

    fn ensure_exif_for_asset(&mut self, asset_idx: usize) {
        if !self.candidate_exif.contains_key(&asset_idx) {
            let exif = read_catalog_file_exif(&self.catalog.assets[asset_idx].abs_path);
            self.candidate_exif.insert(asset_idx, exif);
        }
    }

    fn ensure_full_scope_exif(&mut self) {
        if self.full_exif_scanned {
            return;
        }
        let missing: Vec<usize> = self
            .scope
            .candidate_indices
            .iter()
            .copied()
            .filter(|idx| !self.candidate_exif.contains_key(idx))
            .collect();
        if !missing.is_empty() {
            println!(
                "  [exif] scanning headers for {} scoped catalog files...",
                missing.len()
            );
            let broker = self.pipeline.broker();
            let _task = broker.track_task(
                TrackedTaskKind::StoryBuild,
                format!("Scan EXIF headers ({} files)", missing.len()),
                TaskPriority::UserBatch,
                TrackedTaskStatus::Running,
                Some(Arc::clone(self.cancelled)),
            );
            let workers = 4usize.min(missing.len()).max(1);
            let next_pos = AtomicUsize::new(0);
            let catalog = self.catalog;
            let cancelled = self.cancelled;
            let batches: Vec<Vec<(usize, CatalogFileExif)>> = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for _ in 0..workers {
                    let next_pos = &next_pos;
                    let missing = &missing;
                    handles.push(scope.spawn(move || {
                        let mut out = Vec::new();
                        while !cancelled.load(Ordering::Acquire) {
                            let pos = next_pos.fetch_add(1, Ordering::Relaxed);
                            let Some(&idx) = missing.get(pos) else {
                                break;
                            };
                            let Some(_disk_permit) = broker.acquire(
                                ResourceKind::DiskIo,
                                TaskPriority::UserBatch,
                                cancelled,
                            ) else {
                                break;
                            };
                            let exif = read_catalog_file_exif(&catalog.assets[idx].abs_path);
                            out.push((idx, exif));
                        }
                        out
                    }));
                }
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for batch in batches {
                for (idx, exif) in batch {
                    self.candidate_exif.insert(idx, exif);
                }
            }
        }
        if !self.cancelled.load(Ordering::Acquire) {
            self.full_exif_scanned = true;
        }
    }

    fn narrow_candidates_by_filename(&self, meta: &ExposureImageMeta) -> Vec<usize> {
        let mut set: HashSet<usize> = HashSet::new();
        if let Some(preserved) = &meta.preserved_file_name {
            let lower = preserved.to_lowercase();
            let stem = Path::new(&lower)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if let Some(list) = self.catalog.by_filename.get(&lower) {
                for &idx in list {
                    if self.scoped_set.contains(&idx) {
                        set.insert(idx);
                    }
                }
            }
            if !stem.is_empty()
                && let Some(list) = self.catalog.by_stem.get(stem)
            {
                for &idx in list {
                    if self.scoped_set.contains(&idx) {
                        set.insert(idx);
                    }
                }
            }
        }
        let mut out: Vec<usize> = set.into_iter().collect();
        out.sort_unstable();
        out
    }

    fn narrow_candidates_by_exif(&self, meta: &ExposureImageMeta) -> Vec<usize> {
        let mut set: HashSet<usize> = HashSet::new();
        // Exact DateTimeOriginal match (±3 seconds, or timezone-shifted exact HH:MM:SS modulo 30m within ±14h).
        if let Some(exp_dt) = meta.parsed_datetime() {
            for &idx in &self.scope.candidate_indices {
                if let Some(cat_dt) = self
                    .candidate_exif
                    .get(&idx)
                    .and_then(|e| e.capture_datetime)
                    && datetime_matches_exact_or_tz_shifted(exp_dt, cat_dt)
                {
                    set.insert(idx);
                }
            }
        }

        // EXIF exposure tuple match ONLY when timestamp found no candidates.
        if set.is_empty()
            && meta.focal_length_mm.is_some()
            && meta.exposure_seconds.is_some()
            && meta.iso.is_some()
        {
            for &idx in &self.scope.candidate_indices {
                if let Some(cat_exif) = self.candidate_exif.get(&idx)
                    && exif_exposure_tuple_matches(meta, cat_exif)
                {
                    set.insert(idx);
                }
            }
        }

        let mut out: Vec<usize> = set.into_iter().collect();
        out.sort_unstable();
        out
    }

    fn ensure_signature_for_asset(&mut self, asset_idx: usize) -> Option<DynamicImage> {
        let asset = &self.catalog.assets[asset_idx];
        let thumb_path = self.matched_thumb_path_for(asset);
        if thumb_path.is_file() {
            if let Ok(img) = image::open(&thumb_path) {
                let sig = VisualSignature::from_image(&img);
                self.rendered_sigs.insert(asset_idx, sig);
                self.rendered_thumbs.insert(asset_idx, thumb_path);
                return Some(img);
            }
            let _ = fs::remove_file(&thumb_path);
        }

        let recipe = self.catalog.recipes.get(&asset.abs_path).map(|r| &r.recipe);
        let img =
            render_fast_match_thumbnail(self.pipeline, &asset.abs_path, recipe, self.cancelled)?;
        let sig = VisualSignature::from_image(&img);
        self.rendered_sigs.insert(asset_idx, sig);

        let _ = save_thumb_atomic(&thumb_path, &img);
        self.rendered_thumbs.insert(asset_idx, thumb_path);
        Some(img)
    }

    /// Re-renders up to the top 3 strong-metadata (or RAW-sibling) recipe candidates
    /// with full develop (straighten/perspective/tone) when the fast thumbnail scored < 0.86.
    fn refine_strong_meta_with_full_develop(
        &mut self,
        scored: &mut [ScoredCandidate],
        exp_img: &DynamicImage,
        exp_sig: &VisualSignature,
    ) {
        let mut refined_any = false;
        let mut refined_count = 0usize;
        for cand in scored.iter_mut().take(4) {
            if refined_count >= 3 || self.cancelled.load(Ordering::Acquire) {
                break;
            }
            if cand.visual_score >= 0.86 || cand.notes.contains(&"full-develop") {
                continue;
            }
            let strong_meta = cand.notes.contains(&"xmp-filename")
                || cand.notes.contains(&"xmp-stem")
                || cand.notes.contains(&"exif-time-exact")
                || cand.notes.contains(&"exif-time-tz");
            if !strong_meta {
                continue;
            }
            let asset = &self.catalog.assets[cand.asset_idx];
            let Some(recipe_entry) = self.catalog.recipes.get(&asset.abs_path) else {
                continue;
            };
            let Ok(dev_identity) = render_identity_for_recipe(Some(&recipe_entry.recipe)) else {
                continue;
            };
            let Ok(rendered) = self.pipeline.render_with_recipe(
                RenderInvocation {
                    path: asset.abs_path.clone(),
                    variant: RenderVariant::Thumbnail {
                        width: THUMB_RENDER_WIDTH,
                    },
                    render_identity: dev_identity,
                    recipe: Some(&recipe_entry.recipe),
                    priority: TaskPriority::UserBatch,
                    durable_cache_write: true,
                },
                self.cancelled,
            ) else {
                continue;
            };
            refined_count += 1;
            let dev_img = rendered.image.clone();
            let dev_sig = VisualSignature::from_image(&dev_img);
            let mut dev_score = exp_sig.similarity(&dev_sig);
            if dev_score < 0.86 {
                let crop_sim = crop_tolerant_similarity(exp_img, &dev_img);
                if crop_sim > dev_score {
                    dev_score = crop_sim;
                }
            }
            if dev_score > cand.visual_score {
                cand.visual_score = dev_score;
                cand.combined_score = cand.visual_score + cand.metadata_bonus;
                cand.notes.push("full-develop");
                let thumb_path = self.matched_thumb_path_for(asset);
                let _ = save_thumb_atomic(&thumb_path, &dev_img);
                self.rendered_sigs.insert(cand.asset_idx, dev_sig);
                self.rendered_thumbs.insert(cand.asset_idx, thumb_path);
                refined_any = true;
            }
        }
        if refined_any {
            sort_scored_candidates(scored, self.catalog);
        }
    }

    fn ensure_recipe_scope_signatures(&mut self) {
        if self.recipe_scope_indexed || self.full_scope_indexed {
            return;
        }
        let missing: Vec<usize> = self
            .scope
            .candidate_indices
            .iter()
            .copied()
            .filter(|&idx| {
                self.catalog.assets[idx].has_recipe && !self.rendered_sigs.contains_key(&idx)
            })
            .collect();
        self.index_thumbnail_batch(&missing, "recipe-edited");
        if !self.cancelled.load(Ordering::Acquire) {
            self.recipe_scope_indexed = true;
        }
    }

    fn ensure_full_scope_signatures(&mut self) {
        if self.full_scope_indexed {
            return;
        }
        let missing: Vec<usize> = self
            .scope
            .candidate_indices
            .iter()
            .copied()
            .filter(|idx| !self.rendered_sigs.contains_key(idx))
            .collect();
        self.index_thumbnail_batch(&missing, "full-album");
        if !self.cancelled.load(Ordering::Acquire) {
            self.recipe_scope_indexed = true;
            self.full_scope_indexed = true;
        }
    }

    fn index_thumbnail_batch(&mut self, missing: &[usize], label: &str) {
        if missing.is_empty() {
            return;
        }
        println!(
            "  [visual] indexing {} uncached {label} thumbnails across scoped album...",
            missing.len()
        );
        let broker = self.pipeline.broker();
        let _task = broker.track_task(
            TrackedTaskKind::StoryBuild,
            format!("Index {} {label} match thumbnails", missing.len()),
            TaskPriority::UserBatch,
            TrackedTaskStatus::Running,
            Some(Arc::clone(self.cancelled)),
        );
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8)
            .min(missing.len());
        let next_pos = AtomicUsize::new(0);
        let catalog = self.catalog;
        let pipeline = self.pipeline;
        let cancelled = self.cancelled;
        let thumb_paths: Vec<PathBuf> = missing
            .iter()
            .map(|&idx| self.matched_thumb_path_for(&catalog.assets[idx]))
            .collect();

        let batches: Vec<Vec<(usize, VisualSignature, PathBuf)>> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let next_pos = &next_pos;
                let thumb_paths = &thumb_paths;
                handles.push(scope.spawn(move || {
                    let mut out = Vec::new();
                    while !cancelled.load(Ordering::Acquire) {
                        let pos = next_pos.fetch_add(1, Ordering::Relaxed);
                        let Some(&asset_idx) = missing.get(pos) else {
                            break;
                        };
                        let asset = &catalog.assets[asset_idx];
                        let thumb_path = &thumb_paths[pos];
                        let cached_img = if thumb_path.is_file() {
                            let Some(_disk) = broker.acquire(
                                ResourceKind::DiskIo,
                                TaskPriority::UserBatch,
                                cancelled,
                            ) else {
                                break;
                            };
                            match image::open(thumb_path) {
                                Ok(img) => Some(img),
                                Err(_) => {
                                    let _ = fs::remove_file(thumb_path);
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        let img_opt = cached_img.or_else(|| {
                            if cancelled.load(Ordering::Acquire) {
                                return None;
                            }
                            let recipe = catalog.recipes.get(&asset.abs_path).map(|r| &r.recipe);
                            render_fast_match_thumbnail(
                                pipeline,
                                &asset.abs_path,
                                recipe,
                                cancelled,
                            )
                            .inspect(|img| {
                                if let Some(_disk) = broker.acquire(
                                    ResourceKind::DiskIo,
                                    TaskPriority::UserBatch,
                                    cancelled,
                                ) {
                                    let _ = save_thumb_atomic(thumb_path, img);
                                }
                            })
                        });
                        if let Some(img) = img_opt {
                            let sig = VisualSignature::from_image(&img);
                            out.push((asset_idx, sig, thumb_path.clone()));
                        }
                    }
                    out
                }));
            }
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });

        for batch in batches {
            for (idx, sig, thumb_path) in batch {
                self.rendered_sigs.insert(idx, sig);
                self.rendered_thumbs.insert(idx, thumb_path);
            }
        }
    }

    fn score_candidate_subset(
        &mut self,
        indices: &[usize],
        exp_img: &DynamicImage,
        exp_sig: &VisualSignature,
        meta: &ExposureImageMeta,
        already_used: &HashSet<i64>,
        used_shots: &HashSet<(PathBuf, String)>,
    ) -> Vec<ScoredCandidate> {
        let mut results = Vec::with_capacity(indices.len());
        for &idx in indices {
            if self.cancelled.load(Ordering::Acquire) {
                break;
            }
            let cat_img = if self.rendered_sigs.contains_key(&idx) {
                None
            } else {
                self.ensure_signature_for_asset(idx)
            };
            let Some(cat_sig) = self.rendered_sigs.get(&idx) else {
                continue;
            };
            let mut visual = exp_sig.similarity(cat_sig);
            let mut extra_note = None;
            let ar_ratio = aspect_ratio_agreement(exp_sig.aspect_ratio(), cat_sig.aspect_ratio());
            if ar_ratio < 0.90 && visual < 0.85 {
                let img_opt = cat_img.or_else(|| {
                    self.rendered_thumbs
                        .get(&idx)
                        .and_then(|p| image::open(p).ok())
                });
                if let Some(ci) = img_opt {
                    let crop_sim = crop_tolerant_similarity(exp_img, &ci);
                    if crop_sim > visual {
                        visual = crop_sim;
                        extra_note = Some("crop-matched");
                    }
                }
            }
            let (meta_bonus, mut meta_notes) =
                self.metadata_bonus_for_candidate(idx, meta, ar_ratio, already_used, used_shots);
            if let Some(n) = extra_note {
                meta_notes.push(n);
            }
            results.push(ScoredCandidate {
                asset_idx: idx,
                visual_score: visual,
                metadata_bonus: meta_bonus,
                combined_score: visual + meta_bonus,
                notes: meta_notes,
            });
        }
        sort_scored_candidates(&mut results, self.catalog);
        results
    }

    fn score_indexed_visual(
        &self,
        exp_img: &DynamicImage,
        exp_sig: &VisualSignature,
        meta: &ExposureImageMeta,
        already_used: &HashSet<i64>,
        used_shots: &HashSet<(PathBuf, String)>,
        is_cover: bool,
    ) -> Vec<ScoredCandidate> {
        // Pure CPU dot-product scoring across all cached signatures in parallel.
        let mut results: Vec<ScoredCandidate> = shared_compute_pool().install(|| {
            self.scope
                .candidate_indices
                .par_iter()
                .filter_map(|&idx| {
                    let cat_sig = self.rendered_sigs.get(&idx)?;
                    let visual = exp_sig.similarity(cat_sig);
                    let ar_ratio =
                        aspect_ratio_agreement(exp_sig.aspect_ratio(), cat_sig.aspect_ratio());
                    let (meta_bonus, notes) = self.metadata_bonus_for_candidate(
                        idx,
                        meta,
                        ar_ratio,
                        already_used,
                        used_shots,
                    );
                    Some(ScoredCandidate {
                        asset_idx: idx,
                        visual_score: visual,
                        metadata_bonus: meta_bonus,
                        combined_score: visual + meta_bonus,
                        notes,
                    })
                })
                .collect()
        });
        sort_scored_candidates(&mut results, self.catalog);

        // Refine top candidates with crop-tolerant similarity if best score isn't already high.
        let refine_limit = if is_cover { 24 } else { 12 };
        if results.first().is_some_and(|r| r.visual_score < 0.85) {
            for cand in results.iter_mut().take(refine_limit) {
                if self.cancelled.load(Ordering::Acquire) {
                    break;
                }
                if let Some(thumb_path) = self.rendered_thumbs.get(&cand.asset_idx)
                    && let Ok(ci) = image::open(thumb_path)
                {
                    let crop_sim = crop_tolerant_similarity(exp_img, &ci);
                    if crop_sim > cand.visual_score {
                        cand.visual_score = crop_sim;
                        cand.combined_score = cand.visual_score + cand.metadata_bonus;
                        cand.notes.push("crop-matched");
                    }
                }
            }
            sort_scored_candidates(&mut results, self.catalog);
        }
        results
    }

    fn metadata_bonus_for_candidate(
        &self,
        idx: usize,
        meta: &ExposureImageMeta,
        ar_ratio: f32,
        already_used: &HashSet<i64>,
        used_shots: &HashSet<(PathBuf, String)>,
    ) -> (f32, Vec<&'static str>) {
        let asset = &self.catalog.assets[idx];
        let cat_exif = self.candidate_exif.get(&idx);
        let mut bonus = 0.0f32;
        let mut notes = Vec::new();

        if let Some(preserved) = &meta.preserved_file_name {
            let lower = preserved.to_lowercase();
            let stem = Path::new(&lower)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if asset.file_name_lower == lower {
                bonus += 0.12;
                notes.push("xmp-filename");
            } else if !stem.is_empty() && asset.stem_lower == stem {
                bonus += 0.08;
                notes.push("xmp-stem");
            }
        }

        if let (Some(exp_dt), Some(cat_dt)) = (
            meta.parsed_datetime(),
            cat_exif.and_then(|e| e.capture_datetime),
        ) {
            let secs = (exp_dt - cat_dt).num_seconds().abs();
            if secs <= 2 {
                bonus += 0.10;
                notes.push("exif-time-exact");
            } else if datetime_matches_exact_or_tz_shifted(exp_dt, cat_dt) {
                bonus += 0.07;
                notes.push("exif-time-tz");
            }
        }

        if let Some(ce) = cat_exif
            && exif_exposure_tuple_matches(meta, ce)
        {
            bonus += 0.04;
            notes.push("exif-settings");
        }

        if ar_ratio >= 0.96 {
            bonus += 0.02;
        } else if ar_ratio < 0.75 {
            bonus -= 0.04;
        }

        if asset.has_recipe {
            bonus += 0.015;
            notes.push("has-recipe");
        }
        if asset.is_raw {
            bonus += 0.01;
            notes.push("raw");
        }

        // Strongly discourage accidentally reusing an already-matched body photo OR its RAW+JPG sibling.
        if already_used.contains(&asset.id)
            || used_shots.contains(&(asset.dir_rel.clone(), asset.stem_lower.clone()))
        {
            bonus -= 0.18;
            notes.push("duplicate-penalty");
        }

        (bonus, notes)
    }

    fn finalize_match(
        &self,
        exposure_key: String,
        exposure_thumb_path: Option<PathBuf>,
        scored: Vec<ScoredCandidate>,
        used_full_visual_scan: bool,
    ) -> PhotoMatchResult {
        let Some(best) = scored.first() else {
            return PhotoMatchResult {
                exposure_key,
                exposure_thumb_path,
                matched_asset_id: None,
                matched_rel_path: None,
                matched_thumb_path: None,
                matched_thumb_developed: false,
                visual_score: 0.0,
                runner_up_score: 0.0,
                runner_up_rel_path: None,
                confidence: MatchConfidence::Unmatched,
                reason: "no candidate assets in scoped album".to_owned(),
            };
        };

        let best_asset = &self.catalog.assets[best.asset_idx];
        let is_duplicate = best.notes.contains(&"duplicate-penalty");
        // Runner-up excludes RAW+JPG sibling of the exact same shot AND already-used
        // burst frames (when the unused winner visually equals or beats them) so burst #1
        // doesn't poison burst #2's margin while an already-used photo that visually beats
        // `best` still keeps a negative margin to prevent false matches on re-uploads.
        let runner_up = scored.iter().skip(1).find(|c| {
            if !is_duplicate
                && c.notes.contains(&"duplicate-penalty")
                && c.visual_score <= best.visual_score
            {
                return false;
            }
            let a = &self.catalog.assets[c.asset_idx];
            !(a.dir_rel == best_asset.dir_rel && a.stem_lower == best_asset.stem_lower)
        });
        let runner_up_score = runner_up.map_or(0.0, |r| r.visual_score);
        let runner_up_rel_path =
            runner_up.map(|r| self.catalog.assets[r.asset_idx].rel_path.clone());
        let margin_known = runner_up.is_some();
        let margin = if margin_known {
            best.visual_score - runner_up_score
        } else {
            0.0
        };

        let has_name = best.notes.contains(&"xmp-filename") || best.notes.contains(&"xmp-stem");
        let has_time =
            best.notes.contains(&"exif-time-exact") || best.notes.contains(&"exif-time-tz");
        let has_strong_meta = has_name || has_time;
        let has_exif_settings = best.notes.contains(&"exif-settings");

        let confidence = if is_duplicate && best.visual_score < 0.92 {
            MatchConfidence::Unmatched
        } else if best.visual_score >= 0.90 && ((margin_known && margin >= 0.06) || has_strong_meta)
        {
            MatchConfidence::Exact
        } else if (best.visual_score >= 0.80
            && ((margin_known && margin >= 0.05) || has_strong_meta))
            || (best.visual_score >= 0.65
                && has_name
                && has_time
                && (!margin_known || margin >= 0.08))
            || (best.visual_score >= 0.90 && !margin_known && used_full_visual_scan)
        {
            MatchConfidence::High
        } else if (best.visual_score >= 0.78 && margin_known && margin >= 0.04)
            || (best.visual_score >= 0.70 && margin_known && margin >= 0.10)
            || (best.visual_score >= 0.72 && has_exif_settings && margin_known && margin >= 0.05)
            || (best.visual_score >= 0.65 && has_strong_meta)
            || (best.visual_score >= 0.80 && !margin_known && used_full_visual_scan)
        {
            MatchConfidence::Medium
        } else if (best.visual_score >= 0.55 && has_strong_meta)
            || (best.visual_score >= 0.85 && margin_known)
            || (best.visual_score >= 0.66 && margin_known && margin >= 0.08)
        {
            MatchConfidence::Low
        } else {
            MatchConfidence::Unmatched
        };

        let mut reason = if best.notes.is_empty() {
            "visual-only".to_owned()
        } else {
            best.notes.join("+")
        };
        if used_full_visual_scan {
            reason.push_str(" [full-album-visual]");
        }

        if confidence == MatchConfidence::Unmatched {
            return PhotoMatchResult {
                exposure_key,
                exposure_thumb_path,
                matched_asset_id: None,
                matched_rel_path: None,
                matched_thumb_path: None,
                matched_thumb_developed: false,
                visual_score: best.visual_score,
                runner_up_score,
                runner_up_rel_path: Some(best_asset.rel_path.clone()),
                confidence,
                reason: format!(
                    "best visual {:.3} below threshold ({reason})",
                    best.visual_score
                ),
            };
        }

        let developed_now = !best_asset.has_recipe || best.notes.contains(&"full-develop");
        PhotoMatchResult {
            exposure_key,
            exposure_thumb_path,
            matched_asset_id: Some(best_asset.id),
            matched_rel_path: Some(best_asset.rel_path.clone()),
            matched_thumb_path: self.rendered_thumbs.get(&best.asset_idx).cloned(),
            matched_thumb_developed: developed_now,
            visual_score: best.visual_score,
            runner_up_score,
            runner_up_rel_path,
            confidence,
            reason,
        }
    }
}

#[derive(Clone, Debug)]
struct ScoredCandidate {
    asset_idx: usize,
    visual_score: f32,
    metadata_bonus: f32,
    combined_score: f32,
    notes: Vec<&'static str>,
}

fn sort_scored_candidates(list: &mut [ScoredCandidate], catalog: &CatalogIndex) {
    list.sort_by(|a, b| {
        b.combined_score
            .partial_cmp(&a.combined_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.visual_score
                    .partial_cmp(&a.visual_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                catalog.assets[b.asset_idx]
                    .is_raw
                    .cmp(&catalog.assets[a.asset_idx].is_raw)
            })
            .then_with(|| {
                catalog.assets[a.asset_idx]
                    .id
                    .cmp(&catalog.assets[b.asset_idx].id)
            })
    });
}

fn merge_meta(header: &ExposureImageMeta, photo: &ExposurePhoto) -> ExposureImageMeta {
    let mut m = header.clone();
    if let Some(pe) = &photo.page_exif {
        m.camera_model = m.camera_model.or_else(|| pe.camera_model.clone());
        m.lens_model = m.lens_model.or_else(|| pe.lens_model.clone());
        m.focal_length_mm = m.focal_length_mm.or(pe.focal_length_mm);
        m.aperture = m.aperture.or(pe.aperture);
        m.exposure_seconds = m.exposure_seconds.or(pe.exposure_seconds);
        m.iso = m.iso.or(pe.iso);
    }
    m
}

fn merge_scored_candidates(
    prev: Vec<ScoredCandidate>,
    next: Vec<ScoredCandidate>,
    catalog: &CatalogIndex,
) -> Vec<ScoredCandidate> {
    let mut best_by_idx: HashMap<usize, ScoredCandidate> =
        HashMap::with_capacity(prev.len() + next.len());
    for cand in prev.into_iter().chain(next) {
        best_by_idx
            .entry(cand.asset_idx)
            .and_modify(|existing| {
                if cand.combined_score > existing.combined_score
                    || (cand.combined_score == existing.combined_score
                        && cand.visual_score > existing.visual_score)
                {
                    *existing = cand.clone();
                }
            })
            .or_insert(cand);
    }
    let mut merged: Vec<ScoredCandidate> = best_by_idx.into_values().collect();
    sort_scored_candidates(&mut merged, catalog);
    merged
}

fn save_thumb_atomic(path: &Path, img: &DynamicImage) -> Result<()> {
    let rgb = img.to_rgb8();
    let mut buf = Vec::with_capacity(16 * 1024);
    {
        let mut writer = BufWriter::new(&mut buf);
        let mut enc = JpegEncoder::new_with_quality(&mut writer, 85);
        enc.encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )?;
        std::io::Write::flush(&mut writer)?;
    }
    write_atomic(path, &buf)
}

fn datetime_matches_exact_or_tz_shifted(a: NaiveDateTime, b: NaiveDateTime) -> bool {
    let diff = (a - b).num_seconds().abs();
    if diff <= 3 {
        return true;
    }
    // Check whole-hour (or 30-min) timezone offset shifts within ±14 hours (+ 2s jitter).
    if diff <= 14 * 3600 + 2 {
        let rem = diff % 1800;
        if rem <= 2 || (1800 - rem) <= 2 {
            return true;
        }
    }
    false
}

fn exif_exposure_tuple_matches(exp: &ExposureImageMeta, cat: &CatalogFileExif) -> bool {
    let (Some(ef), Some(cf)) = (exp.focal_length_mm, cat.focal_length_mm) else {
        return false;
    };
    if !ef.is_finite() || !cf.is_finite() || (ef - cf).abs() > 0.25 {
        return false;
    }
    let mut agreeing = 1usize;
    if let (Some(ei), Some(ci)) = (exp.iso, cat.iso) {
        if ei != ci {
            return false;
        }
        agreeing += 1;
    }
    if let (Some(ee), Some(ce)) = (exp.exposure_seconds, cat.exposure_seconds) {
        if !ee.is_finite() || !ce.is_finite() || ee <= 0.0 || ce <= 0.0 {
            return false;
        }
        let ratio = (ee / ce.max(1e-9)).max(ce / ee.max(1e-9));
        if ratio > 1.08 {
            return false;
        }
        agreeing += 1;
    }
    if let (Some(ea), Some(ca)) = (exp.aperture, cat.aperture) {
        if !ea.is_finite() || !ca.is_finite() || (ea - ca).abs() > 0.15 {
            return false;
        }
        agreeing += 1;
    }
    agreeing >= 2
}

fn aspect_ratio_agreement(a: f32, b: f32) -> f32 {
    if a <= 0.0 || b <= 0.0 {
        return 1.0;
    }
    (a / b).min(b / a)
}

fn compute_gradient_grid(y: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut g = vec![0.0f32; w * h];
    for row in 1..h - 1 {
        for col in 1..w - 1 {
            let idx = row * w + col;
            let gx = y[idx + 1] - y[idx - 1];
            let gy = y[idx + w] - y[idx - w];
            g[idx] = (gx * gx + gy * gy).sqrt();
        }
    }
    g
}

fn variance(vals: &[f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    let mean = vals.iter().sum::<f32>() / vals.len() as f32;
    vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / vals.len() as f32
}

fn normalize_zero_mean_unit(vals: &[f32]) -> Vec<f32> {
    if vals.is_empty() {
        return Vec::new();
    }
    let mean = vals.iter().sum::<f32>() / vals.len() as f32;
    let mut centered: Vec<f32> = vals.iter().map(|v| v - mean).collect();
    let norm = centered.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 1e-6 {
        for v in &mut centered {
            *v /= norm;
        }
    }
    centered
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// Renders a fast match-quality thumbnail (~10-40ms instead of multi-second full-res develop):
/// 1. If the developed thumbnail is ALREADY in Rekesz's `render-v2` disk cache, reads it directly.
/// 2. Otherwise decodes via the fast undeveloped thumbnail path (`scaled_jpeg` + `raw_downsample_limit`)
///    and applies lightweight geometric crop + monochrome conversion directly at thumbnail scale.
fn render_fast_match_thumbnail(
    pipeline: &RenderPipeline,
    abs_path: &Path,
    recipe: Option<&DevelopRecipe>,
    cancelled: &Arc<AtomicBool>,
) -> Option<DynamicImage> {
    let variant = RenderVariant::Thumbnail {
        width: THUMB_RENDER_WIDTH,
    };

    // Fast path: if Rekesz already has the developed thumbnail cached on disk, reuse it!
    if let Some(dev_recipe) = recipe
        && let Ok(dev_identity) = render_identity_for_recipe(Some(dev_recipe))
        && pipeline.has_disk_cache(abs_path, variant, dev_identity)
        && let Ok(rendered) = pipeline.render_with_recipe(
            RenderInvocation {
                path: abs_path.to_path_buf(),
                variant,
                render_identity: dev_identity,
                recipe: Some(dev_recipe),
                priority: TaskPriority::UserBatch,
                durable_cache_write: false,
            },
            cancelled,
        )
    {
        return Some(rendered.image.clone());
    }

    // Fast undeveloped decode (scaled JPEG DCT / downsampled RAW), then apply crop & B&W at thumbnail scale.
    let rendered = pipeline
        .render_with_recipe(
            RenderInvocation {
                path: abs_path.to_path_buf(),
                variant,
                render_identity: RenderIdentity::default(),
                recipe: None,
                priority: TaskPriority::UserBatch,
                durable_cache_write: false,
            },
            cancelled,
        )
        .ok()?;
    let orient = rendered.metadata.orientation_applied;
    let mut img = rendered.image.clone();

    if let Some(r) = recipe {
        if let Some(crop) = r.crop {
            img = apply_display_crop_at_thumbnail_scale(&img, crop, orient);
        }
        if r.monochrome.is_some() {
            img = DynamicImage::ImageLuma8(img.to_luma8());
        }
    }

    Some(img)
}

/// Applies Lightroom/Rekesz pre-EXIF-orientation `Crop` (including orientation
/// mapping and `angle_degrees`) onto an already-oriented display thumbnail,
/// mirroring `src/rendering/develop/operations/crop.rs`.
fn apply_display_crop_at_thumbnail_scale(
    img: &DynamicImage,
    crop: Crop,
    orientation_applied: Option<u8>,
) -> DynamicImage {
    let (disp_w, disp_h) = img.dimensions();
    if disp_w <= 4 || disp_h <= 4 || !crop.angle_degrees.is_finite() {
        return img.clone();
    }
    let orient = orientation_applied.unwrap_or(1);
    let transposed = matches!(orient, 5..=8);
    let (stored_w, stored_h) = if transposed {
        (disp_h as f32, disp_w as f32)
    } else {
        (disp_w as f32, disp_h as f32)
    };
    let left = crop.left.clamp(0.0, 1.0);
    let top = crop.top.clamp(0.0, 1.0);
    let right = crop.right.clamp(0.0, 1.0);
    let bottom = crop.bottom.clamp(0.0, 1.0);
    if right <= left || bottom <= top {
        return img.clone();
    }
    let cx_s = 0.5 * (left + right) * stored_w;
    let cy_s = 0.5 * (top + bottom) * stored_h;
    let dx_s = (right - left) * stored_w;
    let dy_s = (bottom - top) * stored_h;
    let (sin, cos) = crop.angle_degrees.to_radians().sin_cos();
    let w_s = dx_s * cos + dy_s * sin;
    let h_s = -dx_s * sin + dy_s * cos;
    if !(w_s > 1.0 && h_s > 1.0) {
        return img.clone();
    }
    let (cx, cy) = match orient {
        2 => (stored_w - cx_s, cy_s),
        3 => (stored_w - cx_s, stored_h - cy_s),
        4 => (cx_s, stored_h - cy_s),
        5 => (cy_s, cx_s),
        6 => (stored_h - cy_s, cx_s),
        7 => (stored_h - cy_s, stored_w - cx_s),
        8 => (cy_s, stored_w - cx_s),
        _ => (cx_s, cy_s),
    };
    let (out_w, out_h) = if transposed { (h_s, w_s) } else { (w_s, h_s) };
    if crop.angle_degrees.abs() <= 0.5 {
        let x0 = ((cx - out_w * 0.5).round().max(0.0) as u32).min(disp_w - 1);
        let y0 = ((cy - out_h * 0.5).round().max(0.0) as u32).min(disp_h - 1);
        let cw = (out_w.round().max(1.0) as u32).min(disp_w - x0);
        let ch = (out_h.round().max(1.0) as u32).min(disp_h - y0);
        return img.crop_imm(x0, y0, cw, ch);
    }

    // Rotated bilinear crop sampling matching `src/rendering/develop/operations/crop.rs`.
    let dst_w = (out_w.round().max(1.0) as u32).min(disp_w.max(disp_h));
    let dst_h = (out_h.round().max(1.0) as u32).min(disp_w.max(disp_h));
    let flipped = matches!(orient, 2 | 4 | 5 | 7);
    let (axis_u, axis_v) = if flipped {
        ((cos, -sin), (sin, cos))
    } else {
        ((cos, sin), (-sin, cos))
    };
    let src_rgb = img.to_rgb8();
    let max_x = (disp_w - 1) as f32;
    let max_y = (disp_h - 1) as f32;
    let half_w = dst_w as f32 * 0.5;
    let half_h = dst_h as f32 * 0.5;
    let mut out = image::RgbImage::new(dst_w, dst_h);
    for dy in 0..dst_h {
        let v = dy as f32 + 0.5 - half_h;
        for dx in 0..dst_w {
            let u = dx as f32 + 0.5 - half_w;
            let sx = (cx + u * axis_u.0 + v * axis_v.0 - 0.5).clamp(0.0, max_x);
            let sy = (cy + u * axis_u.1 + v * axis_v.1 - 0.5).clamp(0.0, max_y);
            let x0 = sx.floor() as u32;
            let y0 = sy.floor() as u32;
            let x1 = (x0 + 1).min(disp_w - 1);
            let y1 = (y0 + 1).min(disp_h - 1);
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;
            let p00 = src_rgb.get_pixel(x0, y0).0;
            let p10 = src_rgb.get_pixel(x1, y0).0;
            let p01 = src_rgb.get_pixel(x0, y1).0;
            let p11 = src_rgb.get_pixel(x1, y1).0;
            let mut px = [0u8; 3];
            for c in 0..3 {
                let top = f32::from(p00[c]) * (1.0 - fx) + f32::from(p10[c]) * fx;
                let bot = f32::from(p01[c]) * (1.0 - fx) + f32::from(p11[c]) * fx;
                px[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(dx, dy, image::Rgb(px));
        }
    }
    DynamicImage::ImageRgb8(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};
    use test_r::test;

    #[test]
    fn zncc_is_invariant_to_linear_brightness_and_contrast_shifts() {
        let img_a = DynamicImage::ImageRgb8(ImageBuffer::from_fn(64, 48, |x, y| {
            Rgb([(x * 3) as u8, (y * 4) as u8, ((x + y) * 2) as u8])
        }));
        let img_b = DynamicImage::ImageRgb8(ImageBuffer::from_fn(64, 48, |x, y| {
            let r = ((x * 3) as f32 * 0.75 + 25.0).clamp(0.0, 255.0) as u8;
            let g = ((y * 4) as f32 * 0.75 + 20.0).clamp(0.0, 255.0) as u8;
            let b = (((x + y) * 2) as f32 * 0.75 + 30.0).clamp(0.0, 255.0) as u8;
            Rgb([r, g, b])
        }));
        let sig_a = VisualSignature::from_image(&img_a);
        let sig_b = VisualSignature::from_image(&img_b);
        assert!(
            sig_a.similarity(&sig_b) > 0.99,
            "expected near-1.0 ZNCC, got {}",
            sig_a.similarity(&sig_b)
        );
    }

    #[test]
    fn timezone_shifted_datetime_matches() {
        let a = NaiveDateTime::parse_from_str("2025-08-16 16:58:05", "%Y-%m-%d %H:%M:%S").unwrap();
        let b = NaiveDateTime::parse_from_str("2025-08-16 20:58:05", "%Y-%m-%d %H:%M:%S").unwrap();
        let c = NaiveDateTime::parse_from_str("2025-08-16 16:59:10", "%Y-%m-%d %H:%M:%S").unwrap();
        assert!(datetime_matches_exact_or_tz_shifted(a, b));
        assert!(!datetime_matches_exact_or_tz_shifted(a, c));
    }

    #[test]
    fn crop_tolerant_similarity_handles_skinny_thumbnails_and_oriented_crop() {
        let wide = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(64, 8, Rgb([120, 120, 120])));
        let normal = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(64, 48, Rgb([120, 120, 120])));
        let sim = crop_tolerant_similarity(&normal, &wide);
        assert!(sim.is_finite());

        // Orientation 6 portrait (display 48x64, stored 64x48): cropping left half in stored
        // coordinates (left=0, right=0.5, top=0, bottom=1) corresponds to the TOP half in display!
        let disp = DynamicImage::ImageRgb8(ImageBuffer::from_fn(48, 64, |_x, y| {
            if y < 32 {
                Rgb([240, 240, 240])
            } else {
                Rgb([20, 20, 20])
            }
        }));
        let crop = Crop {
            left: 0.0,
            top: 0.0,
            right: 0.5,
            bottom: 1.0,
            angle_degrees: 0.0,
            constrain_aspect: false,
        };
        let cropped = apply_display_crop_at_thumbnail_scale(&disp, crop, Some(6));
        assert_eq!(cropped.dimensions(), (48, 32));
        assert!(cropped.to_rgb8().get_pixel(24, 16)[0] > 200);
    }
}
