//! Portable Raw Bundle export (`story.md` + images + videos + route GeoJSON).
//!
//! Produces a human-readable, tool-independent folder archive of any story
//! alongside its developed JPEGs (or original source files) so stories remain
//! permanently inspectable outside Rekesz.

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

use crate::{
    catalog::{self, RecipeEntry},
    rendering::{
        RenderVariant,
        pipeline::{RenderInvocation, RenderPipeline},
    },
    scheduler::{ResourceKind, TaskPriority, TrackedTaskKind, TrackedTaskStatus},
};

use super::{
    MapMode, PhotoGroupLayout, RouteProfile, Story, StoryBlock, StoryMediaRef, VideoSource,
    generator::StoryBuildProgress,
    media::{copy_atomic, encode_jpeg_bytes, render_identity_for_recipe, write_atomic},
    resolve_safe_story_attachment, story_attachments_dir, validate_block_id,
    validate_story_relative_path,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawExportImageMode {
    DevelopedJpeg { quality: u8 },
    OriginalCopy,
}

impl Default for RawExportImageMode {
    fn default() -> Self {
        Self::DevelopedJpeg { quality: 92 }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RawExportReport {
    pub bundle_dir: PathBuf,
    pub images_exported: usize,
    pub videos_exported: usize,
    pub routes_exported: usize,
}

/// Exports one story into `<destination_dir>/<slug>/` containing `story.md`,
/// `images/`, `videos/`, and `routes/`.
pub fn export_story_raw_bundle(
    library_root: &Path,
    story: &Story,
    destination_dir: &Path,
    image_mode: RawExportImageMode,
    pipeline: &RenderPipeline,
    cancelled: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(&StoryBuildProgress),
) -> Result<RawExportReport> {
    story.validate()?;
    let _task_guard = pipeline.broker().track_task(
        TrackedTaskKind::StoryBuild,
        format!("Raw export: {}", story.title),
        TaskPriority::UserBatch,
        TrackedTaskStatus::Running,
        Some(Arc::clone(cancelled)),
    );

    let bundle_dir = destination_dir.join(&story.slug);
    let images_dir = bundle_dir.join("images");
    let videos_dir = bundle_dir.join("videos");
    let routes_dir = bundle_dir.join("routes");
    fs::create_dir_all(&bundle_dir)?;

    let asset_ids: Vec<i64> = story
        .referenced_asset_entries()
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    let (asset_paths, recipes) = {
        let Some(_disk) =
            pipeline
                .broker()
                .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
        else {
            bail!("raw export cancelled");
        };
        let paths = catalog::stories::resolve_asset_paths(library_root, &asset_ids)?;
        let recipes: HashMap<PathBuf, RecipeEntry> =
            catalog::load_recipes_for_asset_ids(library_root, &asset_ids).unwrap_or_default();
        (paths, recipes)
    };
    let attachments_dir = story_attachments_dir(library_root, &story.uuid)?;

    let mut report = RawExportReport {
        bundle_dir: bundle_dir.clone(),
        ..RawExportReport::default()
    };

    let mut exported_images: HashMap<StoryMediaRef, String> = HashMap::new();
    let mut reserved_image_names: HashSet<String> = HashSet::new();
    let total_photos = (usize::from(story.cover_asset_id.is_some()) + story.photo_count()).max(1);
    let mut completed = 0usize;

    let mut export_image_ref = |media_ref: &StoryMediaRef,
                                report: &mut RawExportReport,
                                exported_images: &mut HashMap<StoryMediaRef, String>|
     -> Result<String> {
        if let Some(existing) = exported_images.get(media_ref) {
            return Ok(existing.clone());
        }
        if cancelled.load(Ordering::Acquire) {
            bail!("raw export cancelled");
        }
        let source_path = match media_ref {
            StoryMediaRef::LibraryAsset { asset_id } => asset_paths
                .get(asset_id)
                .cloned()
                .with_context(|| format!("missing catalog path for asset_id {asset_id}"))?,
            StoryMediaRef::StoryFile { relative_path } => {
                resolve_safe_story_attachment(&attachments_dir, relative_path)?
            }
        };
        fs::create_dir_all(&images_dir)?;

        let stem = source_path
            .file_stem()
            .map(|s| sanitize_bundle_stem(&s.to_string_lossy()))
            .unwrap_or_else(|| "photo".to_owned());

        let filename = match image_mode {
            RawExportImageMode::DevelopedJpeg { quality } => {
                let name = unique_bundle_name(&stem, "jpg", &mut reserved_image_names);
                let recipe = recipes.get(&source_path).map(|entry| &entry.recipe);
                let identity = render_identity_for_recipe(recipe)?;
                let rendered = pipeline
                    .render_with_recipe(
                        RenderInvocation {
                            path: source_path.clone(),
                            variant: RenderVariant::Full,
                            render_identity: identity,
                            recipe,
                            priority: TaskPriority::UserBatch,
                            durable_cache_write: false,
                        },
                        cancelled,
                    )
                    .map_err(|e| anyhow::anyhow!("render failed: {e}"))?;
                let jpeg_bytes = {
                    let Some(_cpu) = pipeline.broker().acquire(
                        ResourceKind::Cpu,
                        TaskPriority::UserBatch,
                        cancelled,
                    ) else {
                        bail!("raw export cancelled");
                    };
                    encode_jpeg_bytes(&rendered.image, quality)?
                };
                let Some(_disk) = pipeline.broker().acquire(
                    ResourceKind::DiskIo,
                    TaskPriority::UserBatch,
                    cancelled,
                ) else {
                    bail!("raw export cancelled");
                };
                write_atomic(&images_dir.join(&name), &jpeg_bytes)?;
                name
            }
            RawExportImageMode::OriginalCopy => {
                let ext = source_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .filter(|e| {
                        !e.is_empty()
                            && e.len() <= 16
                            && e.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
                    .unwrap_or("jpg");
                let name = unique_bundle_name(&stem, ext, &mut reserved_image_names);
                let Some(_disk) = pipeline.broker().acquire(
                    ResourceKind::DiskIo,
                    TaskPriority::UserBatch,
                    cancelled,
                ) else {
                    bail!("raw export cancelled");
                };
                copy_atomic(&source_path, &images_dir.join(&name), cancelled)?;
                name
            }
        };

        let rel = format!("images/{filename}");
        exported_images.insert(media_ref.clone(), rel.clone());
        report.images_exported += 1;
        Ok(rel)
    };

    let mut md = String::with_capacity(4096);
    md.push_str("---\n");
    md.push_str(&format!("title: {}\n", yaml_quote(&story.title)));
    md.push_str(&format!("slug: {}\n", yaml_quote(&story.slug)));
    if !story.subtitle.is_empty() {
        md.push_str(&format!("subtitle: {}\n", yaml_quote(&story.subtitle)));
    }
    if let Some(date) = &story.published_at {
        md.push_str(&format!("published_at: {}\n", yaml_quote(date)));
    }
    if let Some(theme) = story.theme {
        md.push_str(&format!("theme: {}\n", theme.as_str()));
    }
    md.push_str(&format!("status: {}\n", story.status.as_str()));
    if let Some(loc) = &story.location_label {
        md.push_str(&format!("location: {}\n", yaml_quote(loc)));
    }
    if let Some(cover_id) = story.cover_asset_id {
        on_progress(&StoryBuildProgress {
            completed,
            total: total_photos,
            current_label: "Cover".to_owned(),
        });
        let cover_rel = export_image_ref(
            &StoryMediaRef::LibraryAsset { asset_id: cover_id },
            &mut report,
            &mut exported_images,
        )?;
        md.push_str(&format!("cover: {}\n", yaml_quote(&cover_rel)));
        completed += 1;
    }
    md.push_str("---\n\n");

    let mut reserved_video_names: HashSet<String> = HashSet::new();

    for block in &story.blocks {
        if cancelled.load(Ordering::Acquire) {
            bail!("raw export cancelled");
        }
        match block {
            StoryBlock::Heading { text, .. } => {
                let single_line = text.replace(['\r', '\n'], " ");
                md.push_str("## ");
                md.push_str(single_line.trim());
                md.push_str("\n\n");
            }
            StoryBlock::Text { markdown, .. } => {
                md.push_str(markdown.trim_end());
                md.push_str("\n\n");
            }
            StoryBlock::PhotoGroup { layout, items, .. } => {
                let layout_str = match layout {
                    PhotoGroupLayout::Justified => "justified",
                    PhotoGroupLayout::FullBleed => "full-bleed",
                    PhotoGroupLayout::InsetLeft => "inset-left",
                    PhotoGroupLayout::InsetCenter => "inset-center",
                    PhotoGroupLayout::InsetRight => "inset-right",
                };
                md.push_str(&format!(":::photos layout={layout_str}\n"));
                for item in items {
                    on_progress(&StoryBuildProgress {
                        completed,
                        total: total_photos,
                        current_label: "Photos".to_owned(),
                    });
                    let rel = export_image_ref(&item.media, &mut report, &mut exported_images)?;
                    md.push_str("- ");
                    md.push_str(&rel);
                    if item.full_row {
                        md.push_str(" [full-row]");
                    }
                    if let Some(cap) = &item.caption
                        && !cap.trim().is_empty()
                    {
                        md.push(' ');
                        md.push_str(&yaml_quote(cap));
                    }
                    if let Some(alt) = &item.alt
                        && !alt.trim().is_empty()
                    {
                        md.push_str(" alt=");
                        md.push_str(&yaml_quote(alt));
                    }
                    md.push('\n');
                    completed += 1;
                }
                md.push_str(":::\n\n");
            }
            StoryBlock::Map {
                id,
                title,
                mode,
                cached_route,
                ..
            } => {
                validate_block_id(id)?;
                md.push_str(":::map");
                if let Some(t) = title {
                    md.push_str(&format!(" title={}", yaml_quote(t)));
                }
                if let Some(route) = cached_route {
                    validate_story_relative_path(&route.geojson_relative_path)?;
                    if let Ok(src) = resolve_safe_story_attachment(
                        &attachments_dir,
                        &route.geojson_relative_path,
                    ) {
                        let Some(_disk) = pipeline.broker().acquire(
                            ResourceKind::DiskIo,
                            TaskPriority::UserBatch,
                            cancelled,
                        ) else {
                            bail!("raw export cancelled");
                        };
                        fs::create_dir_all(&routes_dir)?;
                        let dest_rel = format!("routes/{id}.geojson");
                        copy_atomic(&src, &bundle_dir.join(&dest_rel), cancelled)?;
                        report.routes_exported += 1;
                        md.push_str(&format!(" route={}", yaml_quote(&dest_rel)));
                    }
                }
                md.push('\n');
                match mode {
                    MapMode::RoadRoute { stops, profile } => {
                        let prof = match profile {
                            RouteProfile::Driving => "driving",
                            RouteProfile::Cycling => "cycling",
                            RouteProfile::Walking => "walking",
                        };
                        md.push_str(&format!("profile: {prof}\n"));
                        for stop in stops {
                            md.push_str(&format!("- {}\n", yaml_quote(&stop.label)));
                        }
                    }
                    MapMode::AreaPins {
                        center_lat,
                        center_lon,
                        zoom,
                        pins,
                    } => {
                        md.push_str(&format!(
                            "center: {center_lat:.5}, {center_lon:.5} (zoom {zoom:.1})\n"
                        ));
                        for pin in pins {
                            md.push_str(&format!("- {}\n", yaml_quote(&pin.label)));
                        }
                    }
                    MapMode::GpxTrack {
                        relative_path,
                        label,
                    } => {
                        validate_story_relative_path(relative_path)?;
                        if let Ok(src) =
                            resolve_safe_story_attachment(&attachments_dir, relative_path)
                        {
                            let Some(_disk) = pipeline.broker().acquire(
                                ResourceKind::DiskIo,
                                TaskPriority::UserBatch,
                                cancelled,
                            ) else {
                                bail!("raw export cancelled");
                            };
                            fs::create_dir_all(&routes_dir)?;
                            let dest_rel = format!("routes/{id}.gpx");
                            copy_atomic(&src, &bundle_dir.join(&dest_rel), cancelled)?;
                            report.routes_exported += 1;
                            md.push_str(&format!("gpx: {}\n", yaml_quote(&dest_rel)));
                        }
                        if let Some(l) = label {
                            md.push_str(&format!("label: {}\n", yaml_quote(l)));
                        }
                    }
                }
                md.push_str(":::\n\n");
            }
            StoryBlock::Video {
                source,
                poster,
                caption,
                ..
            } => {
                md.push_str(":::video\n");
                match source {
                    VideoSource::Local { media, .. } => {
                        let src = match media {
                            StoryMediaRef::LibraryAsset { asset_id } => asset_paths
                                .get(asset_id)
                                .cloned()
                                .with_context(|| format!("missing video asset_id {asset_id}"))?,
                            StoryMediaRef::StoryFile { relative_path } => {
                                resolve_safe_story_attachment(&attachments_dir, relative_path)?
                            }
                        };
                        let Some(_disk) = pipeline.broker().acquire(
                            ResourceKind::DiskIo,
                            TaskPriority::UserBatch,
                            cancelled,
                        ) else {
                            bail!("raw export cancelled");
                        };
                        fs::create_dir_all(&videos_dir)?;
                        let stem = src
                            .file_stem()
                            .map(|s| sanitize_bundle_stem(&s.to_string_lossy()))
                            .unwrap_or_else(|| "video".to_owned());
                        let ext = src
                            .extension()
                            .and_then(|e| e.to_str())
                            .filter(|e| {
                                !e.is_empty()
                                    && e.len() <= 16
                                    && e.bytes().all(|b| b.is_ascii_alphanumeric())
                            })
                            .unwrap_or("mp4");
                        let name = unique_bundle_name(&stem, ext, &mut reserved_video_names);
                        copy_atomic(&src, &videos_dir.join(&name), cancelled)?;
                        report.videos_exported += 1;
                        md.push_str(&format!(
                            "file: {}\n",
                            yaml_quote(&format!("videos/{name}"))
                        ));
                    }
                    VideoSource::External { url, .. } => {
                        md.push_str(&format!("url: {}\n", yaml_quote(url)));
                    }
                }
                if let Some(poster_ref) = poster {
                    let poster_rel =
                        export_image_ref(poster_ref, &mut report, &mut exported_images)?;
                    md.push_str(&format!("poster: {}\n", yaml_quote(&poster_rel)));
                }
                if let Some(cap) = caption
                    && !cap.trim().is_empty()
                {
                    md.push_str(&format!("caption: {}\n", yaml_quote(cap)));
                }
                md.push_str(":::\n\n");
            }
        }
    }

    write_atomic(&bundle_dir.join("story.md"), md.as_bytes())?;
    on_progress(&StoryBuildProgress {
        completed: total_photos,
        total: total_photos,
        current_label: "Done".to_owned(),
    });
    Ok(report)
}

fn yaml_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            '\u{0085}' => out.push_str("\\N"),
            '\u{2028}' => out.push_str("\\L"),
            '\u{2029}' => out.push_str("\\P"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn sanitize_bundle_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "media".to_owned()
    } else if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    ) {
        format!("file_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

fn unique_bundle_name(stem: &str, ext: &str, reserved: &mut HashSet<String>) -> String {
    let base = format!("{stem}.{ext}");
    if reserved.insert(base.to_ascii_lowercase()) {
        return base;
    }
    for n in 2..=100_000 {
        let candidate = format!("{stem}-{n}.{ext}");
        if reserved.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!("{stem}-{}.{ext}", &super::new_stable_id()[..8])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::{initialize_test_catalog, stories as cat_stories},
        scheduler::ResourceBroker,
        stories::{PhotoGroupItem, PhotoGroupLayout},
    };
    use test_r::test;

    #[test]
    fn raw_export_writes_markdown_and_developed_images() {
        let lib_dir = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let lib = lib_dir.path();
        initialize_test_catalog(lib).unwrap();

        let photo = lib.join("trip/hallstatt.jpg");
        fs::create_dir_all(photo.parent().unwrap()).unwrap();
        image::RgbImage::from_pixel(400, 300, image::Rgb([90, 120, 150]))
            .save(&photo)
            .unwrap();
        let id = cat_stories::ensure_asset_ids(lib, std::slice::from_ref(&photo)).unwrap()[&photo];

        let mut story = Story::new_draft("Alpok");
        story.cover_asset_id = Some(id);
        story.blocks = vec![
            StoryBlock::new_heading("1. nap"),
            StoryBlock::new_text("Szép reggel volt."),
            StoryBlock::new_photo_group(
                PhotoGroupLayout::Justified,
                vec![PhotoGroupItem {
                    media: StoryMediaRef::LibraryAsset { asset_id: id },
                    full_row: true,
                    caption: Some("Hallstatt".to_owned()),
                    alt: None,
                }],
            ),
        ];

        let pipeline = RenderPipeline::with_broker(
            cache_dir.path().to_path_buf(),
            ResourceBroker::new(2, 1, 2),
            4,
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let report = export_story_raw_bundle(
            lib,
            &story,
            dest_dir.path(),
            RawExportImageMode::DevelopedJpeg { quality: 90 },
            &pipeline,
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(report.images_exported, 1);
        let md = fs::read_to_string(report.bundle_dir.join("story.md")).unwrap();
        assert!(md.contains("title: \"Alpok\""));
        assert!(md.contains("## 1. nap"));
        assert!(md.contains(":::photos layout=justified"));
        assert!(md.contains("images/hallstatt.jpg [full-row] \"Hallstatt\""));
        assert!(report.bundle_dir.join("images/hallstatt.jpg").is_file());
    }
}
