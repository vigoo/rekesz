//! Static site generator and shared HTML renderer for Rekesz Photo Stories.
//!
//! Produces a self-contained static directory (`index.html`, `map/index.html`,
//! `feed.xml`, `search-index.json`, `assets/*`, and `<slug>/index.html` +
//! responsive media + route GeoJSON). The exact same HTML renderer is shared by
//! the live preview server so editing previews match published output 1:1.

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
use serde::Serialize;

use crate::{
    catalog::{self, RecipeEntry},
    rendering::pipeline::RenderPipeline,
    scheduler::{ResourceKind, TaskPriority, TrackedTaskKind, TrackedTaskStatus},
};

use super::{
    ExternalVideoProvider, MapMode, PhotoGroupLayout, SiteConfig, Story, StoryBlock, StoryMediaRef,
    StoryStatus, StorySummary, StoryTheme, VideoSource,
    assets::{LIGHTBOX_JS, STORY_CLIENT_JS, STORY_CSS},
    layout::{JustifiedOptions, LayoutPhotoInput, partition_photo_group},
    markdown::{escape_html, escape_xml, is_safe_href, render_markdown_to_html},
    media::{
        BuildManifest, BuiltPhotoMedia, BuiltVideoMedia, copy_atomic, prepare_story_photo,
        prepare_story_video, prune_stale_subdir, write_atomic,
    },
    resolve_safe_story_attachment,
    routing::{
        build_route_geojson, extract_map_preview_geometry, load_route_points_from_geojson,
        render_story_map_snapshot_jpeg_bytes,
    },
    story_attachments_dir, validate_block_id, validate_slug, validate_story_relative_path,
};

/// Rendering target: multi-story static site, standalone single-story HTML
/// page, or in-process localhost live preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RenderTarget {
    Static,
    /// Self-contained single story (`index.html`, `assets/`, `media/`, `routes/`).
    Standalone,
    Preview {
        /// Prefix such as `/<session-token>` served by the localhost preview server.
        base_prefix: String,
        /// Monotonic snapshot revision rendered into `data-preview-rev` for SSE catch-up.
        rev: u64,
    },
}

/// Resolved media URLs & geometry for one photo inside a story render.
#[derive(Clone, Debug)]
pub struct ResolvedPhoto {
    pub width: u32,
    pub height: u32,
    pub fallback_src: String,
    pub jpeg_srcset: String,
    pub avif_srcset: Option<String>,
    pub lightbox_href: String,
}

/// Resolved media URLs for one local video inside a story render.
#[derive(Clone, Debug)]
pub struct ResolvedVideo {
    pub src: String,
    pub mime_type: String,
    pub poster_src: Option<String>,
    pub aspect_ratio: Option<f32>,
}

/// Resolved map snapshot and GeoJSON route URLs for one map block.
#[derive(Clone, Debug)]
pub struct ResolvedMap {
    pub snapshot_src: Option<String>,
    pub route_geojson_url: Option<String>,
}

/// All media URLs needed to render one story page.
#[derive(Clone, Debug, Default)]
pub struct ResolvedStoryMedia {
    pub cover: Option<ResolvedPhoto>,
    pub photos: HashMap<StoryMediaRef, ResolvedPhoto>,
    pub videos: HashMap<String, ResolvedVideo>,
    pub maps: HashMap<String, ResolvedMap>,
    /// Cover thumbnail URLs keyed by related story slug.
    pub related_covers: HashMap<String, String>,
}

/// Progress snapshot reported during [`build_static_site`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoryBuildProgress {
    pub completed: usize,
    pub total: usize,
    pub current_label: String,
}

/// Summary returned when [`build_static_site`] finishes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SiteBuildReport {
    pub stories_built: usize,
    pub photos_rendered: usize,
    pub photos_cached: usize,
    pub videos_processed: usize,
    pub videos_cached: usize,
    pub stale_files_pruned: usize,
    pub output_dir: PathBuf,
}

/// Renders one story page to complete HTML5.
pub fn render_story_html(
    site: &SiteConfig,
    story: &Story,
    related_stories: &[StorySummary],
    media: &ResolvedStoryMedia,
    target: &RenderTarget,
) -> String {
    let theme = story.effective_theme(site);
    let assets_prefix = match target {
        RenderTarget::Static => "../assets".to_owned(),
        RenderTarget::Standalone => "assets".to_owned(),
        RenderTarget::Preview { base_prefix, .. } => format!("{base_prefix}/assets"),
    };
    let home_href: Option<String> = match target {
        RenderTarget::Static => Some("../index.html".to_owned()),
        RenderTarget::Standalone => None,
        RenderTarget::Preview { base_prefix, .. } => Some(format!("{base_prefix}/index.html")),
    };
    let preview_attrs = match target {
        RenderTarget::Static | RenderTarget::Standalone => String::new(),
        RenderTarget::Preview { base_prefix, rev } => format!(
            " data-preview-mode=\"1\" data-preview-base=\"{}\" data-preview-rev=\"{rev}\"",
            escape_html(base_prefix)
        ),
    };

    let mut out = String::with_capacity(16_384);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\" data-theme=\"");
    out.push_str(theme.as_str());
    out.push_str("\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    out.push_str("<title>");
    out.push_str(&escape_html(&story.title));
    if !site.title.is_empty() {
        out.push_str(" — ");
        out.push_str(&escape_html(&site.title));
    }
    out.push_str("</title>\n");
    out.push_str("<link rel=\"stylesheet\" href=\"");
    out.push_str(&escape_html(&assets_prefix));
    out.push_str("/style.css\">\n");
    out.push_str("<script src=\"");
    out.push_str(&escape_html(&assets_prefix));
    out.push_str("/lightbox.js\" defer></script>\n");
    out.push_str("<script src=\"");
    out.push_str(&escape_html(&assets_prefix));
    out.push_str("/story-client.js\" defer></script>\n</head>\n<body");
    out.push_str(&preview_attrs);
    out.push_str(">\n");

    // ─── Cover Hero ──────────────────────────────────────────────────────────
    let base_scrim = if story.cover_scrim.is_finite() {
        story.cover_scrim.clamp(0.0, 1.0)
    } else {
        0.35
    };
    let effective_scrim = if theme == StoryTheme::Light {
        base_scrim.max(0.32)
    } else {
        base_scrim
    };
    out.push_str(&format!(
        "<header class=\"story-hero\" style=\"--cover-scrim: {:.2}\">\n",
        effective_scrim
    ));
    if let Some(cover) = &media.cover {
        if let Some(avif_srcset) = &cover.avif_srcset {
            out.push_str("<picture><source type=\"image/avif\" srcset=\"");
            out.push_str(&escape_html(avif_srcset));
            out.push_str("\" sizes=\"100vw\">");
        }
        out.push_str("<img class=\"story-hero-bg\" src=\"");
        out.push_str(&escape_html(&cover.fallback_src));
        if !cover.jpeg_srcset.is_empty() {
            out.push_str("\" srcset=\"");
            out.push_str(&escape_html(&cover.jpeg_srcset));
            out.push_str("\" sizes=\"100vw");
        }
        out.push_str("\" alt=\"");
        out.push_str(&escape_html(&story.title));
        out.push_str("\">");
        if cover.avif_srcset.is_some() {
            out.push_str("</picture>");
        }
        out.push('\n');
    }
    out.push_str("<div class=\"story-hero-scrim\"></div>\n");
    if let Some(href) = &home_href {
        out.push_str("<nav class=\"story-hero-nav\"><a href=\"");
        out.push_str(&escape_html(href));
        out.push_str("\">&larr; ");
        out.push_str(&escape_html(&site.title));
        out.push_str("</a></nav>\n");
    }
    out.push_str("<div class=\"story-hero-content\">\n<h1>");
    out.push_str(&escape_html(&story.title));
    out.push_str("</h1>\n");
    if !story.subtitle.trim().is_empty() {
        out.push_str("<p class=\"story-subtitle\">");
        out.push_str(&escape_html(&story.subtitle));
        out.push_str("</p>\n");
    }
    out.push_str("</div>\n");

    let mut byline_parts = Vec::new();
    if !site.author.trim().is_empty() {
        byline_parts.push(format!("By {}", escape_html(&site.author)));
    }
    if let Some(date) = &story.published_at {
        byline_parts.push(escape_html(date));
    }
    if !byline_parts.is_empty() {
        out.push_str("<div class=\"story-hero-byline\">");
        out.push_str(&byline_parts.join(" &middot; "));
        out.push_str("</div>\n");
    }
    out.push_str("</header>\n\n<main class=\"story-main\">\n");

    let is_preview = matches!(target, RenderTarget::Preview { .. });

    // ─── Story Body Blocks ───────────────────────────────────────────────────
    for block in &story.blocks {
        match block {
            StoryBlock::Heading { id, text } => {
                out.push_str("<section class=\"story-block story-heading\" data-block-id=\"");
                out.push_str(&escape_html(id));
                out.push_str("\"><h2>");
                out.push_str(&escape_html(text));
                out.push_str("</h2></section>\n");
            }
            StoryBlock::Text { id, markdown } => {
                out.push_str("<section class=\"story-block story-prose\" data-block-id=\"");
                out.push_str(&escape_html(id));
                out.push_str("\">\n");
                out.push_str(&render_markdown_to_html(markdown));
                out.push_str("</section>\n");
            }
            StoryBlock::PhotoGroup { id, layout, items } => {
                render_photo_group_html(id, *layout, items, media, is_preview, &mut out);
            }
            StoryBlock::Map {
                id,
                title,
                mode,
                cached_route,
                ..
            } => {
                render_map_block_html(
                    id,
                    title.as_deref(),
                    mode,
                    cached_route.as_ref(),
                    media,
                    is_preview,
                    &mut out,
                );
            }
            StoryBlock::Video {
                id,
                source,
                aspect_ratio,
                caption,
                ..
            } => {
                render_video_block_html(
                    id,
                    source,
                    *aspect_ratio,
                    caption.as_deref(),
                    media,
                    is_preview,
                    &mut out,
                );
            }
        }
    }

    out.push_str("</main>\n");

    // ─── Footer & Related Stories ────────────────────────────────────────────
    out.push_str("<footer class=\"story-footer\">\n");
    if let Some(loc) = &story.location_label
        && !loc.trim().is_empty()
    {
        out.push_str("<div>");
        out.push_str(&escape_html(loc));
        out.push_str("</div>\n");
    }
    if !site.author.trim().is_empty() {
        out.push_str("<div>&copy; ");
        out.push_str(&escape_html(&site.author));
        out.push_str("</div>\n");
    }
    out.push_str("</footer>\n");

    let others: Vec<&StorySummary> = related_stories
        .iter()
        .filter(|s| s.slug != story.slug)
        .take(6)
        .collect();
    if !others.is_empty() && matches!(target, RenderTarget::Static) {
        out.push_str("<section class=\"related-band\"><div class=\"related-inner\"><h3>More Stories</h3><div class=\"related-grid\">\n");
        for other in others {
            out.push_str("<a class=\"related-card\" href=\"../");
            out.push_str(&escape_html(&other.slug));
            out.push_str("/index.html\">");
            if let Some(cover_url) = media.related_covers.get(&other.slug) {
                out.push_str("<img draggable=\"false\" src=\"");
                out.push_str(&escape_html(cover_url));
                out.push_str("\" alt=\"");
                out.push_str(&escape_html(&other.title));
                out.push_str("\" loading=\"lazy\">");
            }
            out.push_str("<h4>");
            out.push_str(&escape_html(&other.title));
            out.push_str("</h4>");
            if !other.subtitle.is_empty() {
                out.push_str("<p>");
                out.push_str(&escape_html(&other.subtitle));
                out.push_str("</p>");
            }
            out.push_str("</a>\n");
        }
        out.push_str("</div></div></section>\n");
    }

    out.push_str("</body>\n</html>\n");
    out
}

fn render_photo_group_html(
    block_id: &str,
    layout: PhotoGroupLayout,
    items: &[super::PhotoGroupItem],
    media: &ResolvedStoryMedia,
    is_preview: bool,
    out: &mut String,
) {
    let layout_class = match layout {
        PhotoGroupLayout::Justified => "photo-group",
        PhotoGroupLayout::FullBleed => "photo-group photo-group--full-bleed",
        PhotoGroupLayout::InsetLeft => "photo-group photo-group--inset-left",
        PhotoGroupLayout::InsetCenter => "photo-group photo-group--inset-center",
        PhotoGroupLayout::InsetRight => "photo-group photo-group--inset-right",
    };
    out.push_str("<section class=\"story-block ");
    out.push_str(layout_class);
    out.push_str("\" data-block-id=\"");
    out.push_str(&escape_html(block_id));
    out.push_str("\">\n");

    // Only partition items whose media resolved so unresolved entries never create empty rows.
    let layout_inputs: Vec<LayoutPhotoInput> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let resolved = media.photos.get(&item.media)?;
            let force_full = item.full_row || layout != PhotoGroupLayout::Justified;
            Some(LayoutPhotoInput {
                index,
                width: resolved.width,
                height: resolved.height,
                full_row: force_full,
            })
        })
        .collect();

    let sizes_attr = match layout {
        PhotoGroupLayout::FullBleed => "100vw",
        PhotoGroupLayout::InsetLeft
        | PhotoGroupLayout::InsetCenter
        | PhotoGroupLayout::InsetRight => "(max-width: 640px) 100vw, 720px",
        PhotoGroupLayout::Justified => "(max-width: 640px) 100vw, (min-width: 2000px) 1680px, 84vw",
    };

    let rows = partition_photo_group(&layout_inputs, &JustifiedOptions::default());
    for row in rows {
        out.push_str(if row.is_full_row {
            "<div class=\"photo-row photo-row--full\">\n"
        } else {
            "<div class=\"photo-row\">\n"
        });
        for row_item in row.items {
            let item = &items[row_item.index];
            let Some(resolved) = media.photos.get(&item.media) else {
                continue;
            };
            if is_preview {
                out.push_str(&format!(
                    "<figure class=\"photo-tile\" style=\"--ar: {:.5}\" draggable=\"true\" data-block-id=\"{}\" data-item-index=\"{}\">",
                    row_item.aspect_ratio,
                    escape_html(block_id),
                    row_item.index,
                ));
                out.push_str("<div class=\"preview-photo-bar\">");
                if row_item.index > 0 {
                    out.push_str(&format!(
                        "<button data-preview-action=\"move_photo\" data-block-id=\"{}\" data-from-index=\"{}\" data-to-index=\"{}\" title=\"Move earlier\">&lsaquo;</button>",
                        escape_html(block_id),
                        row_item.index,
                        row_item.index - 1,
                    ));
                }
                if row_item.index + 1 < items.len() {
                    out.push_str(&format!(
                        "<button data-preview-action=\"move_photo\" data-block-id=\"{}\" data-from-index=\"{}\" data-to-index=\"{}\" title=\"Move later\">&rsaquo;</button>",
                        escape_html(block_id),
                        row_item.index,
                        row_item.index + 1,
                    ));
                }
                out.push_str(&format!(
                    "<button data-preview-action=\"toggle_full_row\" data-block-id=\"{}\" data-item-index=\"{}\">{}</button>",
                    escape_html(block_id),
                    row_item.index,
                    if item.full_row { "Auto row" } else { "Full row" }
                ));
                out.push_str(&format!(
                    "<button data-preview-action=\"remove_photo\" data-block-id=\"{}\" data-item-index=\"{}\">&times;</button>",
                    escape_html(block_id),
                    row_item.index,
                ));
                out.push_str("</div>");
            } else {
                out.push_str(&format!(
                    "<figure class=\"photo-tile\" style=\"--ar: {:.5}\">",
                    row_item.aspect_ratio
                ));
            }
            out.push_str("<a data-lightbox=\"story\" draggable=\"false\" href=\"");
            out.push_str(&escape_html(&resolved.lightbox_href));
            out.push_str("\" data-caption=\"");
            out.push_str(&escape_html(item.caption.as_deref().unwrap_or("")));
            out.push_str("\" data-alt=\"");
            out.push_str(&escape_html(item.alt.as_deref().unwrap_or("")));
            out.push_str("\">");

            if let Some(avif_srcset) = &resolved.avif_srcset {
                out.push_str("<picture><source type=\"image/avif\" srcset=\"");
                out.push_str(&escape_html(avif_srcset));
                out.push_str("\" sizes=\"");
                out.push_str(sizes_attr);
                out.push_str("\">");
            }
            out.push_str("<img draggable=\"false\" src=\"");
            out.push_str(&escape_html(&resolved.fallback_src));
            if !resolved.jpeg_srcset.is_empty() {
                out.push_str("\" srcset=\"");
                out.push_str(&escape_html(&resolved.jpeg_srcset));
                out.push_str("\" sizes=\"");
                out.push_str(sizes_attr);
            }
            out.push_str(&format!(
                "\" width=\"{}\" height=\"{}\" alt=\"{}\" loading=\"lazy\" decoding=\"async\">",
                resolved.width,
                resolved.height,
                escape_html(item.alt.as_deref().unwrap_or(""))
            ));
            if resolved.avif_srcset.is_some() {
                out.push_str("</picture>");
            }
            out.push_str("</a></figure>\n");
        }
        out.push_str("</div>\n");
    }

    out.push_str("</section>\n");
}

fn render_map_block_html(
    block_id: &str,
    title: Option<&str>,
    mode: &MapMode,
    cached_route: Option<&super::CachedRoute>,
    media: &ResolvedStoryMedia,
    is_preview: bool,
    out: &mut String,
) {
    let resolved = media.maps.get(block_id);
    out.push_str("<section class=\"story-block map-block\" data-block-id=\"");
    out.push_str(&escape_html(block_id));
    out.push_str("\">\n<div class=\"map-frame\">\n");
    if let Some(snapshot) = resolved.and_then(|m| m.snapshot_src.as_deref()) {
        out.push_str("<img class=\"map-snapshot\" src=\"");
        out.push_str(&escape_html(snapshot));
        out.push_str("\" alt=\"");
        out.push_str(&escape_html(title.unwrap_or("Route map")));
        out.push_str("\" loading=\"lazy\">\n");
    } else {
        let itinerary = match mode {
            MapMode::RoadRoute { stops, .. } => stops
                .iter()
                .map(|s| s.label.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" \u{2192} "),
            MapMode::AreaPins { pins, .. } => pins
                .iter()
                .map(|s| s.label.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" \u{00b7} "),
            MapMode::GpxTrack { label, .. } => label.clone().unwrap_or_default(),
        };
        out.push_str("<div class=\"map-empty-placeholder\">");
        out.push_str("<div class=\"map-empty-title\">");
        out.push_str(&escape_html(if !itinerary.is_empty() {
            &itinerary
        } else {
            title.unwrap_or("Route Map")
        }));
        out.push_str("</div>");
        if is_preview {
            out.push_str("<div class=\"map-empty-hint\">Click Compute Route or Seed GPS in Story Studio to render the map</div>");
        }
        out.push_str("</div>\n");
    }
    if let Some(route_url) = resolved.and_then(|m| m.route_geojson_url.as_deref()) {
        out.push_str("<button class=\"map-explore-btn\" type=\"button\" data-route-url=\"");
        out.push_str(&escape_html(route_url));
        out.push_str("\">Explore interactive map</button>\n");
    }
    out.push_str("</div>\n");

    let summary_left = match mode {
        MapMode::RoadRoute { stops, .. } => {
            let names: Vec<&str> = stops
                .iter()
                .map(|s| s.label.trim())
                .filter(|s| !s.is_empty())
                .collect();
            names.join(" \u{2192} ")
        }
        MapMode::AreaPins { pins, .. } => {
            if let Some(t) = title {
                t.to_owned()
            } else {
                let names: Vec<&str> = pins
                    .iter()
                    .map(|s| s.label.trim())
                    .filter(|s| !s.is_empty())
                    .collect();
                names.join(" \u{00b7} ")
            }
        }
        MapMode::GpxTrack { label, .. } => label
            .clone()
            .or_else(|| title.map(str::to_owned))
            .unwrap_or_else(|| "GPS Track".to_owned()),
    };

    let summary_right = cached_route
        .filter(|r| !matches!(mode, MapMode::AreaPins { .. }) && r.distance_meters > 0.0)
        .map(|r| {
            let km = r.distance_meters / 1000.0;
            if r.duration_seconds > 60.0 {
                let mins = (r.duration_seconds / 60.0).round() as u64;
                let hrs = mins / 60;
                let rem = mins % 60;
                if hrs > 0 {
                    format!("{km:.0} km \u{00b7} {hrs}h {rem:02}m")
                } else {
                    format!("{km:.0} km \u{00b7} {rem}m")
                }
            } else {
                format!("{km:.0} km")
            }
        });

    if !summary_left.is_empty() || summary_right.is_some() {
        out.push_str("<div class=\"map-meta\"><span>");
        out.push_str(&escape_html(&summary_left));
        out.push_str("</span>");
        if let Some(right) = summary_right {
            out.push_str("<span>");
            out.push_str(&escape_html(&right));
            out.push_str("</span>");
        }
        out.push_str("</div>\n");
    }
    out.push_str("</section>\n");
}

fn render_video_block_html(
    block_id: &str,
    source: &VideoSource,
    aspect_ratio: Option<f32>,
    caption: Option<&str>,
    media: &ResolvedStoryMedia,
    is_preview: bool,
    out: &mut String,
) {
    if let VideoSource::External { video_id, .. } = source
        && video_id.trim().is_empty()
    {
        if is_preview {
            out.push_str("<section class=\"story-block video-block\" data-block-id=\"");
            out.push_str(&escape_html(block_id));
            out.push_str("\">\n<div class=\"map-frame\"><div class=\"map-empty-placeholder\"><div class=\"map-empty-title\">Video Block</div><div class=\"map-empty-hint\">Attach a local video or paste a YouTube/Vimeo URL in Story Studio</div></div></div>\n</section>\n");
        }
        return;
    }
    let resolved = media.videos.get(block_id);
    let raw_ar = aspect_ratio
        .or_else(|| resolved.and_then(|v| v.aspect_ratio))
        .unwrap_or(16.0 / 9.0);
    let effective_ar = if raw_ar.is_finite() {
        raw_ar.clamp(0.1, 10.0)
    } else {
        16.0 / 9.0
    };
    let vertical_class = if effective_ar < 0.9 {
        "video-block video-block--vertical"
    } else {
        "video-block"
    };
    out.push_str("<section class=\"story-block ");
    out.push_str(vertical_class);
    out.push_str("\" data-block-id=\"");
    out.push_str(&escape_html(block_id));
    out.push_str("\">\n<div class=\"video-frame\">\n");

    match source {
        VideoSource::Local { .. } => {
            if let Some(vid) = resolved {
                out.push_str("<video controls playsinline preload=\"metadata\"");
                if let Some(poster) = &vid.poster_src {
                    out.push_str(" poster=\"");
                    out.push_str(&escape_html(poster));
                    out.push('"');
                }
                out.push_str("><source src=\"");
                out.push_str(&escape_html(&vid.src));
                out.push_str("\" type=\"");
                out.push_str(&escape_html(&vid.mime_type));
                out.push_str("\"></video>\n");
            }
        }
        VideoSource::External {
            provider, video_id, ..
        } => {
            let embed_src = match provider {
                ExternalVideoProvider::YouTube => {
                    format!("https://www.youtube-nocookie.com/embed/{video_id}?autoplay=1")
                }
                ExternalVideoProvider::Vimeo => {
                    format!("https://player.vimeo.com/video/{video_id}?autoplay=1")
                }
            };
            let ar_css = format!("{:.4}", effective_ar);
            out.push_str("<button class=\"video-facade\" type=\"button\" data-embed-src=\"");
            out.push_str(&escape_html(&embed_src));
            out.push_str("\" data-aspect-ratio=\"");
            out.push_str(&ar_css);
            out.push_str("\" style=\"--video-ar: ");
            out.push_str(&ar_css);
            out.push_str("\">");
            if let Some(poster) = resolved.and_then(|v| v.poster_src.as_deref()) {
                out.push_str("<img draggable=\"false\" src=\"");
                out.push_str(&escape_html(poster));
                out.push_str("\" alt=\"Video preview\" loading=\"lazy\">");
            }
            out.push_str("<span class=\"video-play-pill\">&#9654; Play video</span></button>\n");
        }
    }

    out.push_str("</div>\n");
    if let Some(cap) = caption
        && !cap.trim().is_empty()
    {
        out.push_str("<div class=\"video-caption\">");
        out.push_str(&escape_html(cap));
        out.push_str("</div>\n");
    }
    out.push_str("</section>\n");
}

/// Renders the multi-story blog home page (`index.html`).
pub fn render_index_html(
    site: &SiteConfig,
    stories: &[StorySummary],
    cover_urls: &HashMap<String, String>,
    headings_by_slug: &HashMap<String, Vec<String>>,
    has_map: bool,
) -> String {
    let mut out = String::with_capacity(8192);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\" data-theme=\"");
    out.push_str(site.default_theme.as_str());
    out.push_str("\">\n<head>\n");
    out.push_str("<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    out.push_str("<title>");
    out.push_str(&escape_html(&site.title));
    out.push_str("</title>\n<link rel=\"stylesheet\" href=\"assets/style.css\">\n");
    out.push_str("<link rel=\"alternate\" type=\"application/atom+xml\" title=\"");
    out.push_str(&escape_html(&site.title));
    out.push_str("\" href=\"feed.xml\">\n</head>\n<body class=\"index-page\">\n");

    out.push_str("<div class=\"site-topbar\"><div class=\"site-topbar-nav\">");
    if has_map {
        out.push_str("<a class=\"site-pill\" href=\"map/index.html\">Map</a>");
    }
    out.push_str("<a class=\"site-pill\" href=\"feed.xml\">RSS</a>");
    out.push_str(
        "<input id=\"story-search\" class=\"site-search\" type=\"search\" placeholder=\"Filter stories...\" aria-label=\"Filter stories\">",
    );
    out.push_str("</div><div class=\"site-topbar-nav\">");
    for link in &site.social_links {
        if !is_safe_href(&link.url) {
            continue;
        }
        out.push_str("<a class=\"site-pill\" href=\"");
        out.push_str(&escape_html(&link.url));
        out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer\">");
        out.push_str(&escape_html(&link.label));
        out.push_str("</a>");
    }
    out.push_str("</div></div>\n");

    out.push_str("<header class=\"site-header\"><h1>");
    out.push_str(&escape_html(&site.title));
    out.push_str("</h1></header>\n<main class=\"story-cards\">\n");

    for story in stories {
        let extra_headings = headings_by_slug
            .get(&story.slug)
            .map(|h| h.join(" "))
            .unwrap_or_default();
        let search_blob = format!(
            "{} {} {} {} {} {}",
            story.title,
            story.subtitle,
            story.location_label.as_deref().unwrap_or(""),
            story.published_at.as_deref().unwrap_or(""),
            story.slug,
            extra_headings,
        );
        out.push_str("<a class=\"story-card\" href=\"");
        out.push_str(&escape_html(&story.slug));
        out.push_str("/index.html\" data-slug=\"");
        out.push_str(&escape_html(&story.slug));
        out.push_str("\" data-search=\"");
        out.push_str(&escape_html(&search_blob));
        out.push_str("\">\n");
        if let Some(cover) = cover_urls.get(&story.slug) {
            out.push_str("<img draggable=\"false\" src=\"");
            out.push_str(&escape_html(cover));
            out.push_str("\" alt=\"");
            out.push_str(&escape_html(&story.title));
            out.push_str("\" loading=\"lazy\">\n");
        }
        out.push_str(
            "<div class=\"story-card-scrim\"></div>\n<div class=\"story-card-meta\">\n<h2>",
        );
        out.push_str(&escape_html(&story.title));
        out.push_str("</h2>\n");
        if !story.subtitle.trim().is_empty() {
            out.push_str("<p class=\"subtitle\">");
            out.push_str(&escape_html(&story.subtitle));
            out.push_str("</p>\n");
        }
        if let Some(date) = &story.published_at {
            out.push_str("<div class=\"date\">");
            out.push_str(&escape_html(date));
            out.push_str("</div>\n");
        }
        out.push_str("</div>\n</a>\n");
    }

    out.push_str("</main>\n<footer class=\"story-footer\">");
    if !site.author.trim().is_empty() {
        out.push_str("&copy; ");
        out.push_str(&escape_html(&site.author));
    }
    out.push_str(
        "</footer>\n<script src=\"assets/story-client.js\" defer></script>\n</body>\n</html>\n",
    );
    out
}

/// Renders an Atom feed (`feed.xml`) for published stories.
pub fn render_feed_xml(site: &SiteConfig, stories: &[StorySummary]) -> String {
    let base = site.base_url.trim_end_matches('/');
    let mut out = String::with_capacity(4096);
    out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    out.push_str("<feed xmlns=\"http://www.w3.org/2005/Atom\">\n");
    out.push_str("  <title>");
    out.push_str(&escape_xml(&site.title));
    out.push_str("</title>\n");
    let feed_id = if base.is_empty() {
        "urn:rekesz:stories".to_owned()
    } else {
        format!("{base}/feed.xml")
    };
    out.push_str("  <id>");
    out.push_str(&escape_xml(&feed_id));
    out.push_str("</id>\n");
    if !base.is_empty() {
        out.push_str("  <link href=\"");
        out.push_str(&escape_xml(&format!("{base}/feed.xml")));
        out.push_str("\" rel=\"self\"/>\n");
        out.push_str("  <link href=\"");
        out.push_str(&escape_xml(&format!("{base}/")));
        out.push_str("\"/>\n");
    }
    if !site.author.trim().is_empty() {
        out.push_str("  <author><name>");
        out.push_str(&escape_xml(&site.author));
        out.push_str("</name></author>\n");
    }
    let updated = stories
        .iter()
        .filter_map(|s| parse_timestamp_utc(s.published_at.as_deref().unwrap_or(&s.updated_at)))
        .max()
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned());
    out.push_str("  <updated>");
    out.push_str(&escape_xml(&updated));
    out.push_str("</updated>\n");

    for story in stories {
        let entry_link = if base.is_empty() {
            format!("{}/index.html", story.slug)
        } else {
            format!("{base}/{}/", story.slug)
        };
        let entry_id = if base.is_empty() {
            format!("urn:rekesz:story:{}", story.uuid)
        } else {
            entry_link.clone()
        };
        let entry_updated =
            format_rfc3339_date(story.published_at.as_deref().unwrap_or(&story.updated_at));
        out.push_str("  <entry>\n    <title>");
        out.push_str(&escape_xml(&story.title));
        out.push_str("</title>\n    <id>");
        out.push_str(&escape_xml(&entry_id));
        out.push_str("</id>\n    <link href=\"");
        out.push_str(&escape_xml(&entry_link));
        out.push_str("\"/>\n    <updated>");
        out.push_str(&escape_xml(&entry_updated));
        out.push_str("</updated>\n");
        if !story.subtitle.trim().is_empty() {
            out.push_str("    <summary>");
            out.push_str(&escape_xml(&story.subtitle));
            out.push_str("</summary>\n");
        }
        out.push_str("  </entry>\n");
    }
    out.push_str("</feed>\n");
    out
}

fn is_valid_lat_lon(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
}

/// Derives representative geographic coordinates `(lat, lon)` for a story,
/// preferring explicit `location_lat`/`location_lon` and falling back to the
/// first geolocated `Map` block's cached bounds, resolved stops, or pins.
pub fn derive_story_coordinates(story: &Story) -> Option<(f64, f64)> {
    if let (Some(lat), Some(lon)) = (story.location_lat, story.location_lon)
        && is_valid_lat_lon(lat, lon)
    {
        return Some((lat, lon));
    }
    for block in &story.blocks {
        if let StoryBlock::Map {
            mode,
            cached_route,
            bounds,
            ..
        } = block
        {
            if let Some(b) = bounds
                && is_valid_lat_lon(b.min_lat, b.min_lon)
                && is_valid_lat_lon(b.max_lat, b.max_lon)
            {
                let lat = (b.min_lat + b.max_lat) * 0.5;
                let lon = (b.min_lon + b.max_lon) * 0.5;
                if is_valid_lat_lon(lat, lon) {
                    return Some((lat, lon));
                }
            }
            if let Some(cr) = cached_route
                && let Some(c) = centroid_of_stops(&cr.resolved_stops)
            {
                return Some(c);
            }
            match mode {
                MapMode::RoadRoute { stops, .. } => {
                    if let Some(c) = centroid_of_stops(stops) {
                        return Some(c);
                    }
                }
                MapMode::AreaPins {
                    center_lat,
                    center_lon,
                    pins,
                    ..
                } => {
                    if let Some(c) = centroid_of_stops(pins) {
                        return Some(c);
                    }
                    if is_valid_lat_lon(*center_lat, *center_lon) {
                        return Some((*center_lat, *center_lon));
                    }
                }
                MapMode::GpxTrack { .. } => {}
            }
        }
    }
    None
}

fn centroid_of_stops(stops: &[crate::stories::MapStop]) -> Option<(f64, f64)> {
    let mut sum_lat = 0.0;
    let mut sum_lon = 0.0;
    let mut count = 0usize;
    for s in stops {
        if let (Some(lat), Some(lon)) = (s.lat, s.lon)
            && is_valid_lat_lon(lat, lon)
        {
            sum_lat += lat;
            sum_lon += lon;
            count += 1;
        }
    }
    if count > 0 {
        let lat = sum_lat / count as f64;
        let lon = sum_lon / count as f64;
        is_valid_lat_lon(lat, lon).then_some((lat, lon))
    } else {
        None
    }
}

fn escape_inline_json(json: &str) -> String {
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

#[derive(Serialize)]
struct OverviewMapPin {
    slug: String,
    title: String,
    location: Option<String>,
    lat: f64,
    lon: f64,
    href: String,
}

/// Renders the blog-wide stories overview map (`map/index.html`) with an
/// interactive pan/zoom canvas plotting every geolocated story plus accessible
/// clickable cards as a no-JS fallback.
pub fn render_map_index_html(
    site: &SiteConfig,
    stories: &[StorySummary],
    cover_urls: &HashMap<String, String>,
) -> String {
    let pins: Vec<OverviewMapPin> = stories
        .iter()
        .filter_map(|s| {
            let (lat, lon) = (s.location_lat?, s.location_lon?);
            if !is_valid_lat_lon(lat, lon) {
                return None;
            }
            Some(OverviewMapPin {
                slug: s.slug.clone(),
                title: s.title.clone(),
                location: s
                    .location_label
                    .as_deref()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned),
                lat,
                lon,
                href: format!("../{}/index.html", s.slug),
            })
        })
        .collect();
    let pins_json =
        escape_inline_json(&serde_json::to_string(&pins).unwrap_or_else(|_| "[]".to_owned()));

    let mut out = String::with_capacity(6144);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\" data-theme=\"");
    out.push_str(site.default_theme.as_str());
    out.push_str("\">\n<head>\n");
    out.push_str("<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    out.push_str("<title>Stories Map — ");
    out.push_str(&escape_html(&site.title));
    out.push_str("</title>\n<link rel=\"stylesheet\" href=\"../assets/style.css\">\n</head>\n<body class=\"index-page\">\n");
    out.push_str("<div class=\"site-topbar\"><div class=\"site-topbar-nav\"><a class=\"site-pill\" href=\"../index.html\">&larr; All Stories</a><a class=\"site-pill\" href=\"../feed.xml\">RSS</a></div></div>\n");
    out.push_str("<header class=\"site-header\"><h1>Stories Map</h1></header>\n");

    if !pins.is_empty() {
        out.push_str("<section class=\"overview-map-wrap\">\n");
        out.push_str("<div class=\"overview-map-frame\">\n");
        out.push_str("<canvas id=\"stories-overview-map\" class=\"overview-map-canvas\" aria-label=\"Interactive map of published stories\"></canvas>\n");
        out.push_str(
            "<div id=\"stories-overview-tooltip\" class=\"overview-map-tooltip\" hidden></div>\n",
        );
        out.push_str("</div>\n");
        out.push_str("<div class=\"overview-map-hint\"><span>");
        let noun = if pins.len() == 1 { "story" } else { "stories" };
        out.push_str(&format!("{} mapped {noun}", pins.len()));
        out.push_str("</span><span>Scroll to zoom &middot; Drag to pan &middot; Click a pin to open story</span></div>\n");
        out.push_str("<script id=\"stories-map-data\" type=\"application/json\">");
        out.push_str(&pins_json);
        out.push_str("</script>\n</section>\n");
    }

    out.push_str("<main class=\"overview-story-list\">\n");
    for story in stories {
        if let (Some(lat), Some(lon)) = (story.location_lat, story.location_lon)
            && is_valid_lat_lon(lat, lon)
        {
            out.push_str("<a class=\"overview-story-item\" href=\"../");
            out.push_str(&escape_html(&story.slug));
            out.push_str("/index.html\">\n");
            if let Some(cover) = cover_urls.get(&story.slug) {
                out.push_str("<img src=\"../");
                out.push_str(&escape_html(cover));
                out.push_str("\" alt=\"");
                out.push_str(&escape_html(&story.title));
                out.push_str("\" loading=\"lazy\">\n");
            }
            out.push_str("<div class=\"overview-story-item-body\"><h2>");
            out.push_str(&escape_html(&story.title));
            out.push_str("</h2>\n");
            if !story.subtitle.trim().is_empty() {
                out.push_str("<p>");
                out.push_str(&escape_html(&story.subtitle));
                out.push_str("</p>\n");
            }
            out.push_str("<div class=\"overview-story-coords\">");
            if let Some(label) = story
                .location_label
                .as_deref()
                .map(str::trim)
                .filter(|l| !l.is_empty())
            {
                out.push_str(&escape_html(label));
                out.push_str(" &middot; ");
            }
            out.push_str(&format!("{lat:.3}, {lon:.3}"));
            out.push_str("</div></div></a>\n");
        }
    }
    out.push_str("</main>\n<footer class=\"story-footer\">");
    if !site.author.trim().is_empty() {
        out.push_str("&copy; ");
        out.push_str(&escape_html(&site.author));
    }
    out.push_str(
        "</footer>\n<script src=\"../assets/story-client.js\" defer></script>\n</body>\n</html>\n",
    );
    out
}

fn parse_timestamp_utc(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&chrono::Utc));
    }
    if let Ok(naive_dt) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S"))
    {
        return Some(naive_dt.and_utc());
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return date.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc());
    }
    None
}

fn format_rfc3339_date(raw: &str) -> String {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    }
    parse_timestamp_utc(raw)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
}

#[derive(Serialize)]
struct SearchIndexEntry {
    slug: String,
    title: String,
    subtitle: String,
    location: Option<String>,
    published_at: Option<String>,
    headings: Vec<String>,
}

fn built_photo_to_resolved(
    built: &BuiltPhotoMedia,
    path_prefix: &str,
    include_lightbox_in_srcset: bool,
) -> ResolvedPhoto {
    let mut jpeg_parts: Vec<String> = built
        .variants
        .iter()
        .map(|v| format!("{path_prefix}{} {}w", v.jpeg_rel_path, v.width))
        .collect();
    let max_variant_w = built.variants.iter().map(|v| v.width).max().unwrap_or(0);
    let lightbox_included = include_lightbox_in_srcset && built.lightbox_width > max_variant_w;
    if lightbox_included {
        jpeg_parts.push(format!(
            "{path_prefix}{} {}w",
            built.lightbox_jpeg_rel_path, built.lightbox_width
        ));
    }
    let max_jpeg_w = if lightbox_included {
        built.lightbox_width
    } else {
        max_variant_w
    };
    let jpeg_srcset = jpeg_parts.join(", ");
    let avif_parts: Vec<String> = built
        .variants
        .iter()
        .filter_map(|v| {
            v.avif_rel_path
                .as_ref()
                .map(|p| format!("{path_prefix}{p} {}w", v.width))
        })
        .collect();
    let max_avif_w = built
        .variants
        .iter()
        .filter(|v| v.avif_rel_path.is_some())
        .map(|v| v.width)
        .max()
        .unwrap_or(0);
    // Omit AVIF <source> when it would force browsers to pick a lower-resolution
    // image than the JPEG srcset (e.g. 1600w AVIF overriding a 2400w cover JPEG).
    let avif_srcset = if avif_parts.is_empty() || max_avif_w < max_jpeg_w {
        None
    } else {
        Some(avif_parts.join(", "))
    };
    let fallback = if lightbox_included {
        format!("{path_prefix}{}", built.lightbox_jpeg_rel_path)
    } else {
        built
            .variants
            .iter()
            .max_by_key(|v| v.width)
            .map(|v| format!("{path_prefix}{}", v.jpeg_rel_path))
            .unwrap_or_else(|| format!("{path_prefix}{}", built.lightbox_jpeg_rel_path))
    };
    ResolvedPhoto {
        width: built.width,
        height: built.height,
        fallback_src: fallback,
        jpeg_srcset,
        avif_srcset,
        lightbox_href: format!("{path_prefix}{}", built.lightbox_jpeg_rel_path),
    }
}

struct StoryMediaBuildEnv<'a> {
    library_root: &'a Path,
    site: &'a SiteConfig,
    recipes: &'a HashMap<PathBuf, RecipeEntry>,
    asset_paths: &'a HashMap<i64, PathBuf>,
    pipeline: &'a RenderPipeline,
    cancelled: &'a Arc<AtomicBool>,
    task_guard: &'a crate::scheduler::TaskGuard,
    map_cache_db: &'a Path,
}

struct StoryMediaBuildAcc<'a> {
    manifest: &'a mut BuildManifest,
    report: &'a mut SiteBuildReport,
    active_photo_keys: &'a mut HashSet<String>,
    active_video_keys: &'a mut HashSet<String>,
    completed_units: usize,
    total_units: usize,
}

fn story_work_units(story: &Story) -> usize {
    let map_count = story
        .blocks
        .iter()
        .filter(|b| matches!(b, StoryBlock::Map { .. }))
        .count();
    let video_count = story
        .blocks
        .iter()
        .filter(|b| matches!(b, StoryBlock::Video { .. }))
        .count();
    usize::from(story.cover_asset_id.is_some()) + story.photo_count() + map_count + video_count
}

fn load_story_assets_and_recipes(
    library_root: &Path,
    asset_ids: &[i64],
    pipeline: &RenderPipeline,
    cancelled: &Arc<AtomicBool>,
) -> Result<(HashMap<PathBuf, RecipeEntry>, HashMap<i64, PathBuf>)> {
    let Some(_disk) =
        pipeline
            .broker()
            .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
    else {
        bail!("story build cancelled");
    };
    let recipes = catalog::load_recipes_for_asset_ids(library_root, asset_ids).unwrap_or_default();
    let asset_paths = catalog::stories::resolve_asset_paths(library_root, asset_ids)?;
    Ok((recipes, asset_paths))
}

fn build_one_story_media(
    env: &StoryMediaBuildEnv<'_>,
    story: &Story,
    story_dir: &Path,
    label_prefix: Option<&str>,
    acc: &mut StoryMediaBuildAcc<'_>,
    on_progress: &mut impl FnMut(&StoryBuildProgress),
) -> Result<(ResolvedStoryMedia, Vec<String>, Option<String>)> {
    if env.cancelled.load(Ordering::Acquire) {
        bail!("story build cancelled");
    }
    fs::create_dir_all(story_dir)?;
    let attachments_dir = story_attachments_dir(env.library_root, &story.uuid)?;

    let mut keep_media_rel: HashSet<String> = HashSet::new();
    let mut keep_routes_rel: HashSet<String> = HashSet::new();
    let mut resolved = ResolvedStoryMedia::default();
    let mut cover_fallback: Option<String> = None;

    let mut report_progress = |completed: usize, total: usize, label: &str| {
        env.task_guard
            .set_label(format!("{label} ({completed}/{total})"));
        on_progress(&StoryBuildProgress {
            completed,
            total,
            current_label: label.to_owned(),
        });
    };

    let build_photo_ref = |media_ref: &StoryMediaRef,
                           acc: &mut StoryMediaBuildAcc<'_>,
                           keep_media_rel: &mut HashSet<String>|
     -> Result<BuiltPhotoMedia> {
        let source_path = resolve_media_ref_path(media_ref, env.asset_paths, &attachments_dir)?;
        let recipe = env.recipes.get(&source_path).map(|entry| &entry.recipe);
        let (mkey, built, hit) = prepare_story_photo(
            &story.slug,
            story_dir,
            &source_path,
            recipe,
            &env.site.image_settings,
            env.pipeline,
            acc.manifest,
            env.cancelled,
        )?;
        acc.active_photo_keys.insert(mkey);
        if hit {
            acc.report.photos_cached += 1;
        } else {
            acc.report.photos_rendered += 1;
        }
        keep_media_rel.insert(built.lightbox_jpeg_rel_path.clone());
        for v in &built.variants {
            keep_media_rel.insert(v.jpeg_rel_path.clone());
            if let Some(avif) = &v.avif_rel_path {
                keep_media_rel.insert(avif.clone());
            }
        }
        Ok(built)
    };

    if let Some(cover_id) = story.cover_asset_id {
        let cover_ref = StoryMediaRef::LibraryAsset { asset_id: cover_id };
        let label = match label_prefix {
            Some(prefix) => format!("{prefix}: cover"),
            None => format!(
                "Exporting cover: {}",
                media_ref_display_name(&cover_ref, env.asset_paths)
            ),
        };
        report_progress(acc.completed_units, acc.total_units, &label);
        let built = build_photo_ref(&cover_ref, acc, &mut keep_media_rel)?;
        let cover_resolved = built_photo_to_resolved(&built, "", true);
        cover_fallback = Some(cover_resolved.fallback_src.clone());
        resolved.cover = Some(cover_resolved);
        acc.completed_units += 1;
        report_progress(acc.completed_units, acc.total_units, &label);
    }

    // Pre-scan which media refs appear in full-bleed (100vw) blocks so static
    // export includes their 2400w lightbox JPEG in `srcset` (just like covers).
    let full_bleed_media: HashSet<StoryMediaRef> = story
        .blocks
        .iter()
        .filter_map(|b| match b {
            StoryBlock::PhotoGroup {
                layout: PhotoGroupLayout::FullBleed,
                items,
                ..
            } => Some(items.iter().map(|it| it.media.clone())),
            _ => None,
        })
        .flatten()
        .collect();

    let mut headings = Vec::new();
    for block in &story.blocks {
        if env.cancelled.load(Ordering::Acquire) {
            bail!("story build cancelled");
        }
        match block {
            StoryBlock::Heading { text, .. } => headings.push(text.clone()),
            StoryBlock::Text { .. } => {}
            StoryBlock::PhotoGroup { items, .. } => {
                for item in items {
                    if resolved.photos.contains_key(&item.media) {
                        acc.completed_units += 1;
                        continue;
                    }
                    let photo_name = media_ref_display_name(&item.media, env.asset_paths);
                    let label = match label_prefix {
                        Some(prefix) => format!("{prefix}: {photo_name}"),
                        None => format!("Exporting photo: {photo_name}"),
                    };
                    report_progress(acc.completed_units, acc.total_units, &label);
                    let built = build_photo_ref(&item.media, acc, &mut keep_media_rel)?;
                    let include_lightbox = full_bleed_media.contains(&item.media);
                    resolved.photos.insert(
                        item.media.clone(),
                        built_photo_to_resolved(&built, "", include_lightbox),
                    );
                    acc.completed_units += 1;
                    report_progress(acc.completed_units, acc.total_units, &label);
                }
            }
            StoryBlock::Map {
                id,
                mode,
                cached_route,
                ..
            } => {
                validate_block_id(id)?;
                let label = match label_prefix {
                    Some(prefix) => format!("{prefix}: route map"),
                    None => "Rendering route map".to_owned(),
                };
                report_progress(acc.completed_units, acc.total_units, &label);
                let resolved_map = resolve_map_block_for_static_export(
                    id,
                    mode,
                    cached_route.as_ref(),
                    story.effective_theme(env.site),
                    &attachments_dir,
                    story_dir,
                    env.map_cache_db,
                    env.pipeline,
                    env.cancelled,
                    &mut keep_media_rel,
                    &mut keep_routes_rel,
                )?;
                resolved.maps.insert(id.clone(), resolved_map);
                acc.completed_units += 1;
                report_progress(acc.completed_units, acc.total_units, &label);
            }
            StoryBlock::Video {
                id, source, poster, ..
            } => {
                validate_block_id(id)?;
                let label = match label_prefix {
                    Some(prefix) => format!("{prefix}: video"),
                    None => "Exporting video".to_owned(),
                };
                report_progress(acc.completed_units, acc.total_units, &label);
                let custom_poster = if let Some(poster_ref) = poster {
                    let built = build_photo_ref(poster_ref, acc, &mut keep_media_rel)?;
                    Some(built_photo_to_resolved(&built, "", false).fallback_src)
                } else {
                    None
                };
                match source {
                    VideoSource::Local {
                        media: media_ref,
                        transcode_for_web,
                    } => {
                        let source_path =
                            resolve_media_ref_path(media_ref, env.asset_paths, &attachments_dir)?;
                        let (vkey, built_vid, hit): (String, BuiltVideoMedia, bool) =
                            prepare_story_video(
                                &story.slug,
                                story_dir,
                                &source_path,
                                *transcode_for_web,
                                env.pipeline,
                                acc.manifest,
                                env.cancelled,
                            )?;
                        acc.active_video_keys.insert(vkey);
                        if hit {
                            acc.report.videos_cached += 1;
                        } else {
                            acc.report.videos_processed += 1;
                        }
                        keep_media_rel.insert(built_vid.video_rel_path.clone());
                        if let Some(p) = &built_vid.poster_rel_path {
                            keep_media_rel.insert(p.clone());
                        }
                        resolved.videos.insert(
                            id.clone(),
                            ResolvedVideo {
                                src: built_vid.video_rel_path,
                                mime_type: built_vid.mime_type,
                                poster_src: custom_poster.or(built_vid.poster_rel_path),
                                aspect_ratio: built_vid.aspect_ratio,
                            },
                        );
                    }
                    VideoSource::External { .. } => {
                        if let Some(poster_src) = custom_poster {
                            resolved.videos.insert(
                                id.clone(),
                                ResolvedVideo {
                                    src: String::new(),
                                    mime_type: String::new(),
                                    poster_src: Some(poster_src),
                                    aspect_ratio: None,
                                },
                            );
                        }
                    }
                }
                acc.completed_units += 1;
                report_progress(acc.completed_units, acc.total_units, &label);
            }
        }
    }

    acc.report.stale_files_pruned += prune_stale_subdir(story_dir, "media", &keep_media_rel)?;
    acc.report.stale_files_pruned += prune_stale_subdir(story_dir, "routes", &keep_routes_rel)?;
    Ok((resolved, headings, cover_fallback))
}

/// Builds the complete local static site for the provided stories (or all
/// published stories if `include_drafts == false`).
#[allow(clippy::too_many_arguments)]
pub fn build_static_site(
    library_root: &Path,
    output_dir: &Path,
    site: &SiteConfig,
    stories: &[Story],
    include_drafts: bool,
    pipeline: &RenderPipeline,
    cancelled: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(&StoryBuildProgress),
) -> Result<SiteBuildReport> {
    site.validate()?;
    let task_guard = pipeline.broker().track_task(
        TrackedTaskKind::StoryBuild,
        format!("Building static site ({})", output_dir.display()),
        TaskPriority::UserBatch,
        TrackedTaskStatus::Running,
        Some(Arc::clone(cancelled)),
    );

    let selected: Vec<&Story> = stories
        .iter()
        .filter(|s| include_drafts || s.status == StoryStatus::Published)
        .collect();

    let mut seen_slugs: HashSet<&str> = HashSet::with_capacity(selected.len());
    for story in &selected {
        story.validate()?;
        if !seen_slugs.insert(story.slug.as_str()) {
            bail!("duplicate story slug {:?} in site build", story.slug);
        }
    }

    fs::create_dir_all(output_dir)?;
    let assets_dir = output_dir.join("assets");
    fs::create_dir_all(&assets_dir)?;
    write_atomic(&assets_dir.join("style.css"), STORY_CSS.as_bytes())?;
    write_atomic(&assets_dir.join("lightbox.js"), LIGHTBOX_JS.as_bytes())?;
    write_atomic(
        &assets_dir.join("story-client.js"),
        STORY_CLIENT_JS.as_bytes(),
    )?;

    // Collect all referenced catalog asset IDs across selected stories.
    let mut all_asset_ids: Vec<i64> = Vec::new();
    for story in &selected {
        for (asset_id, _, _) in story.referenced_asset_entries() {
            all_asset_ids.push(asset_id);
        }
    }
    let (recipes, asset_paths) =
        load_story_assets_and_recipes(library_root, &all_asset_ids, pipeline, cancelled)?;

    let map_cache_tempdir = tempfile::Builder::new()
        .prefix("rekesz-story-map-")
        .tempdir()
        .context("creating temporary map tile cache dir")?;
    let map_cache_db = map_cache_tempdir.path().join("tiles.sqlite3");

    let mut manifest = BuildManifest::load(output_dir);
    let mut report = SiteBuildReport {
        output_dir: output_dir.to_path_buf(),
        ..SiteBuildReport::default()
    };

    let summaries: Vec<StorySummary> = selected
        .iter()
        .map(|s| {
            let derived = derive_story_coordinates(s);
            StorySummary {
                id: s.id.unwrap_or(0),
                uuid: s.uuid.clone(),
                slug: s.slug.clone(),
                title: s.title.clone(),
                subtitle: s.subtitle.clone(),
                location_label: s.location_label.clone(),
                location_lat: derived.map(|(lat, _)| lat),
                location_lon: derived.map(|(_, lon)| lon),
                published_at: s.published_at.clone(),
                status: s.status,
                theme: s.theme,
                cover_asset_id: s.cover_asset_id,
                photo_count: s.photo_count(),
                updated_at: s.updated_at.clone(),
            }
        })
        .collect();

    let total_units: usize = selected
        .iter()
        .map(|s| story_work_units(s))
        .sum::<usize>()
        .max(1);

    let mut index_cover_urls: HashMap<String, String> = HashMap::new();
    let mut resolved_per_story: Vec<(usize, ResolvedStoryMedia)> =
        Vec::with_capacity(selected.len());
    let mut search_entries: Vec<SearchIndexEntry> = Vec::with_capacity(selected.len());
    let mut active_photo_keys: HashSet<String> = HashSet::new();
    let mut active_video_keys: HashSet<String> = HashSet::new();

    let env = StoryMediaBuildEnv {
        library_root,
        site,
        recipes: &recipes,
        asset_paths: &asset_paths,
        pipeline,
        cancelled,
        task_guard: &task_guard,
        map_cache_db: &map_cache_db,
    };

    // Pass 1: Build media & routes for every story; always persist partial manifest on error/cancel.
    let pass1_result: Result<()> = {
        let mut acc = StoryMediaBuildAcc {
            manifest: &mut manifest,
            report: &mut report,
            active_photo_keys: &mut active_photo_keys,
            active_video_keys: &mut active_video_keys,
            completed_units: 0,
            total_units,
        };
        (|| {
            for (idx, story) in selected.iter().enumerate() {
                if cancelled.load(Ordering::Acquire) {
                    bail!("story build cancelled");
                }
                let story_dir = output_dir.join(&story.slug);
                acc.manifest.built_slugs.insert(story.slug.clone());
                let (resolved, headings, cover_fallback) = build_one_story_media(
                    &env,
                    story,
                    &story_dir,
                    Some(&story.title),
                    &mut acc,
                    &mut on_progress,
                )?;
                if let Some(fallback_src) = cover_fallback {
                    index_cover_urls
                        .insert(story.slug.clone(), format!("{}/{fallback_src}", story.slug));
                }
                resolved_per_story.push((idx, resolved));
                search_entries.push(SearchIndexEntry {
                    slug: story.slug.clone(),
                    title: story.title.clone(),
                    subtitle: story.subtitle.clone(),
                    location: story.location_label.clone(),
                    published_at: story.published_at.clone(),
                    headings,
                });
            }
            Ok(())
        })()
    };
    if let Err(err) = pass1_result {
        let _ = manifest.save(output_dir);
        return Err(err);
    }

    // Pass 2: Render story HTML pages with cross-story related cover URLs populated.
    let related_covers_from_story_dir: HashMap<String, String> = index_cover_urls
        .iter()
        .map(|(slug, rel)| (slug.clone(), format!("../{rel}")))
        .collect();
    for (idx, mut resolved) in resolved_per_story {
        if cancelled.load(Ordering::Acquire) {
            let _ = manifest.save(output_dir);
            bail!("story build cancelled");
        }
        let story = selected[idx];
        resolved.related_covers = related_covers_from_story_dir.clone();
        let html = render_story_html(site, story, &summaries, &resolved, &RenderTarget::Static);
        let Some(_disk) =
            pipeline
                .broker()
                .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
        else {
            let _ = manifest.save(output_dir);
            bail!("story build cancelled");
        };
        write_atomic(
            &output_dir.join(&story.slug).join("index.html"),
            html.as_bytes(),
        )?;
        report.stories_built += 1;
    }

    // Remove output directories for previously built stories that were deleted or unpublished.
    let current_slugs: std::collections::BTreeSet<String> =
        selected.iter().map(|s| s.slug.clone()).collect();
    for old_slug in manifest.built_slugs.difference(&current_slugs) {
        if cancelled.load(Ordering::Acquire) {
            let _ = manifest.save(output_dir);
            bail!("story build cancelled");
        }
        if validate_slug(old_slug).is_ok() {
            let old_dir = output_dir.join(old_slug);
            if old_dir.is_dir() {
                let Some(_disk) = pipeline.broker().acquire(
                    ResourceKind::DiskIo,
                    TaskPriority::UserBatch,
                    cancelled,
                ) else {
                    let _ = manifest.save(output_dir);
                    bail!("story build cancelled");
                };
                fs::remove_dir_all(&old_dir)?;
                report.stale_files_pruned += 1;
            }
        }
    }
    manifest.built_slugs = current_slugs;
    manifest.photos.retain(|k, _| active_photo_keys.contains(k));
    manifest.videos.retain(|k, _| active_video_keys.contains(k));

    let headings_by_slug: HashMap<String, Vec<String>> = search_entries
        .iter()
        .map(|e| (e.slug.clone(), e.headings.clone()))
        .collect();
    let has_map = summaries
        .iter()
        .any(|s| s.location_lat.is_some() && s.location_lon.is_some());
    let index_html = render_index_html(
        site,
        &summaries,
        &index_cover_urls,
        &headings_by_slug,
        has_map,
    );
    write_atomic(&output_dir.join("index.html"), index_html.as_bytes())?;

    let map_index_path = output_dir.join("map/index.html");
    if has_map {
        let map_html = render_map_index_html(site, &summaries, &index_cover_urls);
        write_atomic(&map_index_path, map_html.as_bytes())?;
    } else if map_index_path.is_file() {
        fs::remove_file(&map_index_path)?;
        let _ = fs::remove_dir(output_dir.join("map"));
        report.stale_files_pruned += 1;
    }

    let feed_xml = render_feed_xml(site, &summaries);
    write_atomic(&output_dir.join("feed.xml"), feed_xml.as_bytes())?;

    let search_json = serde_json::to_vec_pretty(&search_entries)?;
    write_atomic(&output_dir.join("search-index.json"), &search_json)?;

    manifest.save(output_dir)?;

    on_progress(&StoryBuildProgress {
        completed: total_units,
        total: total_units,
        current_label: "Done".to_owned(),
    });
    Ok(report)
}

/// Exports a single story (Draft **or** Published) as a self-contained static
/// HTML page into `output_dir`:
///
/// - `<output_dir>/index.html`
/// - `<output_dir>/assets/{style.css, lightbox.js, story-client.js}`
/// - `<output_dir>/media/*` (responsive JPEG/AVIF + lightbox JPEG + map snapshots + videos)
/// - `<output_dir>/routes/*` (GeoJSON overlays)
///
/// Reuses a local incremental `BuildManifest` so re-exporting after small text
/// or layout edits skips already-encoded photos.
pub fn export_single_story_html(
    library_root: &Path,
    output_dir: &Path,
    site: &SiteConfig,
    story: &Story,
    pipeline: &RenderPipeline,
    cancelled: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(&StoryBuildProgress),
) -> Result<SiteBuildReport> {
    site.validate()?;
    story.validate()?;

    let task_guard = pipeline.broker().track_task(
        TrackedTaskKind::StoryBuild,
        format!("Exporting story HTML: {}", story.title),
        TaskPriority::UserBatch,
        TrackedTaskStatus::Running,
        Some(Arc::clone(cancelled)),
    );

    fs::create_dir_all(output_dir)?;
    let assets_dir = output_dir.join("assets");
    fs::create_dir_all(&assets_dir)?;
    write_atomic(&assets_dir.join("style.css"), STORY_CSS.as_bytes())?;
    write_atomic(&assets_dir.join("lightbox.js"), LIGHTBOX_JS.as_bytes())?;
    write_atomic(
        &assets_dir.join("story-client.js"),
        STORY_CLIENT_JS.as_bytes(),
    )?;

    let asset_ids: Vec<i64> = story
        .referenced_asset_entries()
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    let (recipes, asset_paths) =
        load_story_assets_and_recipes(library_root, &asset_ids, pipeline, cancelled)?;

    let map_cache_tempdir = tempfile::Builder::new()
        .prefix("rekesz-story-map-")
        .tempdir()
        .context("creating temporary map tile cache dir")?;
    let map_cache_db = map_cache_tempdir.path().join("tiles.sqlite3");

    let mut manifest = BuildManifest::load(output_dir);
    let mut report = SiteBuildReport {
        output_dir: output_dir.to_path_buf(),
        ..SiteBuildReport::default()
    };

    let total_units = story_work_units(story).max(1);
    let mut active_photo_keys: HashSet<String> = HashSet::new();
    let mut active_video_keys: HashSet<String> = HashSet::new();

    let env = StoryMediaBuildEnv {
        library_root,
        site,
        recipes: &recipes,
        asset_paths: &asset_paths,
        pipeline,
        cancelled,
        task_guard: &task_guard,
        map_cache_db: &map_cache_db,
    };

    let resolved = {
        let mut acc = StoryMediaBuildAcc {
            manifest: &mut manifest,
            report: &mut report,
            active_photo_keys: &mut active_photo_keys,
            active_video_keys: &mut active_video_keys,
            completed_units: 0,
            total_units,
        };
        match build_one_story_media(&env, story, output_dir, None, &mut acc, &mut on_progress) {
            Ok((resolved, _, _)) => resolved,
            Err(err) => {
                let _ = manifest.save(output_dir);
                return Err(err);
            }
        }
    };

    if cancelled.load(Ordering::Acquire) {
        let _ = manifest.save(output_dir);
        bail!("story export cancelled");
    }

    let html = render_story_html(site, story, &[], &resolved, &RenderTarget::Standalone);
    {
        let Some(_disk) =
            pipeline
                .broker()
                .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
        else {
            let _ = manifest.save(output_dir);
            bail!("story export cancelled");
        };
        write_atomic(&output_dir.join("index.html"), html.as_bytes())?;
    }
    report.stories_built = 1;

    manifest.photos.retain(|k, _| active_photo_keys.contains(k));
    manifest.videos.retain(|k, _| active_video_keys.contains(k));
    manifest.save(output_dir)?;

    on_progress(&StoryBuildProgress {
        completed: total_units,
        total: total_units,
        current_label: "Done".to_owned(),
    });
    Ok(report)
}

fn media_ref_display_name(
    media_ref: &StoryMediaRef,
    asset_paths: &HashMap<i64, PathBuf>,
) -> String {
    match media_ref {
        StoryMediaRef::LibraryAsset { asset_id } => asset_paths
            .get(asset_id)
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("photo #{asset_id}")),
        StoryMediaRef::StoryFile { relative_path } => Path::new(relative_path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| relative_path.clone()),
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_map_block_for_static_export(
    id: &str,
    mode: &MapMode,
    cached_route: Option<&super::CachedRoute>,
    story_theme: StoryTheme,
    attachments_dir: &Path,
    story_dir: &Path,
    map_cache_db: &Path,
    pipeline: &RenderPipeline,
    cancelled: &Arc<AtomicBool>,
    keep_media_rel: &mut HashSet<String>,
    keep_routes_rel: &mut HashSet<String>,
) -> Result<ResolvedMap> {
    let mut resolved_map = ResolvedMap {
        snapshot_src: None,
        route_geojson_url: None,
    };
    let mut cached_geojson_path = None;
    if let Some(route) = cached_route {
        validate_story_relative_path(&route.geojson_relative_path)?;
        if let Ok(src_geojson) =
            resolve_safe_story_attachment(attachments_dir, &route.geojson_relative_path)
        {
            let Some(_disk) =
                pipeline
                    .broker()
                    .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
            else {
                bail!("story build cancelled");
            };
            let dest_rel = format!("routes/{id}.geojson");
            copy_atomic(&src_geojson, &story_dir.join(&dest_rel), cancelled)?;
            keep_routes_rel.insert(dest_rel.clone());
            resolved_map.route_geojson_url = Some(dest_rel);
            cached_geojson_path = Some(src_geojson);
        }
        let cached_theme = route.snapshot_theme.unwrap_or(StoryTheme::Dark);
        let snap_rel = format!("maps/{id}.jpg");
        if cached_theme == story_theme
            && let Ok(snap_src) = resolve_safe_story_attachment(attachments_dir, &snap_rel)
        {
            let Some(_disk) =
                pipeline
                    .broker()
                    .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
            else {
                bail!("story build cancelled");
            };
            let dest_rel = format!("media/map-{id}.jpg");
            copy_atomic(&snap_src, &story_dir.join(&dest_rel), cancelled)?;
            keep_media_rel.insert(dest_rel.clone());
            resolved_map.snapshot_src = Some(dest_rel);
        }
    }

    // If no pre-computed snapshot exists on disk for the story's current theme,
    // render a crisp offline snapshot (reusing snapped GeoJSON coordinates if available)
    // so exported HTML always matches the story theme and never shows a blank frame.
    if resolved_map.snapshot_src.is_none() || resolved_map.route_geojson_url.is_none() {
        let (mut pts, mut stops) = extract_map_preview_geometry(mode, cached_route);
        if let Some(route) = cached_route
            && !route.resolved_stops.is_empty()
        {
            stops = route.resolved_stops.clone();
        }
        if let Some(geo_path) = cached_geojson_path.as_deref()
            && let Some(snapped_pts) = load_route_points_from_geojson(geo_path)
        {
            pts = snapped_pts;
        }
        if !pts.is_empty() || !stops.is_empty() {
            if resolved_map.route_geojson_url.is_none() {
                let geojson = build_route_geojson(&pts, &stops);
                let dest_rel = format!("routes/{id}.geojson");
                let Some(_disk) = pipeline.broker().acquire(
                    ResourceKind::DiskIo,
                    TaskPriority::UserBatch,
                    cancelled,
                ) else {
                    bail!("story build cancelled");
                };
                write_atomic(&story_dir.join(&dest_rel), geojson.as_bytes())?;
                keep_routes_rel.insert(dest_rel.clone());
                resolved_map.route_geojson_url = Some(dest_rel);
            }
            if resolved_map.snapshot_src.is_none() {
                match render_story_map_snapshot_jpeg_bytes(
                    &pts,
                    &stops,
                    map_cache_db,
                    64 * 1024 * 1024,
                    crate::map::MapTheme::from(story_theme),
                    None,
                    pipeline.broker(),
                    cancelled,
                ) {
                    Ok(jpeg) => {
                        let Some(_disk) = pipeline.broker().acquire(
                            ResourceKind::DiskIo,
                            TaskPriority::UserBatch,
                            cancelled,
                        ) else {
                            bail!("story build cancelled");
                        };
                        let dest_rel = format!("media/map-{id}.jpg");
                        write_atomic(&story_dir.join(&dest_rel), &jpeg)?;
                        keep_media_rel.insert(dest_rel.clone());
                        resolved_map.snapshot_src = Some(dest_rel);
                    }
                    Err(_) if cancelled.load(Ordering::Acquire) => {
                        bail!("story build cancelled");
                    }
                    Err(_) => {}
                }
            }
        }
    }
    Ok(resolved_map)
}

fn resolve_media_ref_path(
    media_ref: &StoryMediaRef,
    asset_paths: &HashMap<i64, PathBuf>,
    attachments_dir: &Path,
) -> Result<PathBuf> {
    match media_ref {
        StoryMediaRef::LibraryAsset { asset_id } => asset_paths
            .get(asset_id)
            .cloned()
            .with_context(|| format!("missing catalog path for asset_id {asset_id}")),
        StoryMediaRef::StoryFile { relative_path } => {
            resolve_safe_story_attachment(attachments_dir, relative_path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::{initialize_test_catalog, stories as cat_stories},
        scheduler::ResourceBroker,
        stories::{PhotoGroupItem, StoryImageFormat, StoryImageSettings, StoryTheme},
    };
    use test_r::test;

    fn write_test_jpeg(path: &Path, width: u32, height: u32, color: [u8; 3]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let img = image::RgbImage::from_pixel(width, height, image::Rgb(color));
        img.save(path).unwrap();
    }

    #[test]
    fn builds_static_site_with_dark_and_light_themes_full_row_and_incremental_cache() {
        let lib_dir = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let lib = lib_dir.path();
        initialize_test_catalog(lib).unwrap();

        let p1 = lib.join("alpok/p1.jpg");
        let p2 = lib.join("alpok/p2.jpg");
        let p3 = lib.join("alpok/p3.jpg");
        write_test_jpeg(&p1, 1200, 800, [40, 80, 120]);
        write_test_jpeg(&p2, 800, 1200, [120, 60, 40]);
        write_test_jpeg(&p3, 1200, 800, [60, 140, 90]);

        let ids =
            cat_stories::ensure_asset_ids(lib, &[p1.clone(), p2.clone(), p3.clone()]).unwrap();
        let (id1, id2, id3) = (ids[&p1], ids[&p2], ids[&p3]);

        let mut dark_story = Story::new_draft("Alpok");
        dark_story.subtitle = "2026 nyár".to_owned();
        dark_story.published_at = Some("2026-08-17".to_owned());
        dark_story.status = StoryStatus::Published;
        dark_story.theme = Some(StoryTheme::Dark);
        dark_story.location_label = Some("Hallstatt, Austria".to_owned());
        dark_story.location_lat = Some(47.56);
        dark_story.location_lon = Some(13.65);
        dark_story.cover_asset_id = Some(id1);
        dark_story.blocks = vec![
            StoryBlock::new_heading("1. nap — Hallstatt"),
            StoryBlock::new_text("Indulás [Wikipedia](https://en.wikipedia.org/wiki/Hallstatt)."),
            StoryBlock::new_photo_group(
                PhotoGroupLayout::Justified,
                vec![
                    PhotoGroupItem {
                        media: StoryMediaRef::LibraryAsset { asset_id: id1 },
                        full_row: false,
                        caption: Some("Első kép".to_owned()),
                        alt: None,
                    },
                    PhotoGroupItem {
                        media: StoryMediaRef::LibraryAsset { asset_id: id2 },
                        full_row: true,
                        caption: None,
                        alt: None,
                    },
                    PhotoGroupItem {
                        media: StoryMediaRef::LibraryAsset { asset_id: id3 },
                        full_row: false,
                        caption: None,
                        alt: None,
                    },
                ],
            ),
        ];

        let mut light_story = Story::new_draft("Bolgár túra");
        light_story.status = StoryStatus::Published;
        light_story.theme = Some(StoryTheme::Light);
        light_story.cover_asset_id = Some(id3);
        light_story.blocks = vec![StoryBlock::new_text("Világos téma teszt.")];

        let site = SiteConfig {
            title: "Daniel Vigovszky".to_owned(),
            author: "Daniel Vigovszky".to_owned(),
            base_url: "https://photos.example.com".to_owned(),
            default_theme: StoryTheme::Dark,
            output_dir: Some(out_dir.path().to_path_buf()),
            image_settings: StoryImageSettings {
                format: StoryImageFormat::Jpeg,
                responsive_widths: vec![600, 1200],
                lightbox_width: 1200,
                jpeg_quality: 85,
                avif_quality: 68,
            },
            ..SiteConfig::default()
        };

        let broker = ResourceBroker::new(2, 1, 2);
        let pipeline = RenderPipeline::with_broker(cache_dir.path().to_path_buf(), broker, 4);
        let cancel = Arc::new(AtomicBool::new(false));

        let report1 = build_static_site(
            lib,
            out_dir.path(),
            &site,
            &[dark_story.clone(), light_story.clone()],
            false,
            &pipeline,
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(report1.stories_built, 2);
        assert_eq!(report1.photos_rendered, 4);
        assert_eq!(report1.photos_cached, 1);

        let dark_html = fs::read_to_string(out_dir.path().join("alpok/index.html")).unwrap();
        assert!(dark_html.contains("data-theme=\"dark\""));
        assert!(dark_html.contains("photo-row--full"));
        assert!(dark_html.contains("1. nap — Hallstatt"));
        assert!(dark_html.contains("More Stories"));

        let light_html = fs::read_to_string(out_dir.path().join("bolgar-tura/index.html")).unwrap();
        assert!(light_html.contains("data-theme=\"light\""));

        let index_html = fs::read_to_string(out_dir.path().join("index.html")).unwrap();
        assert!(index_html.contains("alpok/index.html"));
        assert!(index_html.contains("bolgar-tura/index.html"));
        assert!(out_dir.path().join("map/index.html").is_file());
        assert!(out_dir.path().join("feed.xml").is_file());
        assert!(out_dir.path().join("search-index.json").is_file());

        // Plant a stale file in alpok/media and verify incremental rebuild caches all renders & prunes stale file.
        let stale = out_dir.path().join("alpok/media/stale-old.jpg");
        fs::write(&stale, b"old").unwrap();

        let report2 = build_static_site(
            lib,
            out_dir.path(),
            &site,
            &[dark_story.clone(), light_story.clone()],
            false,
            &pipeline,
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(report2.photos_rendered, 0);
        assert!(report2.photos_cached >= 4);
        assert_eq!(report2.stale_files_pruned, 1);
        assert!(!stale.exists());

        // Unpublishing dark_story removes alpok/ and map/index.html.
        let mut unpublished_dark = dark_story.clone();
        unpublished_dark.status = StoryStatus::Draft;
        let report3 = build_static_site(
            lib,
            out_dir.path(),
            &site,
            &[unpublished_dark, light_story.clone()],
            false,
            &pipeline,
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(report3.stories_built, 1);
        assert!(!out_dir.path().join("alpok").exists());
        assert!(!out_dir.path().join("map/index.html").exists());

        // Duplicate slugs are rejected up front.
        assert!(
            build_static_site(
                lib,
                out_dir.path(),
                &site,
                &[light_story.clone(), light_story],
                false,
                &pipeline,
                &cancel,
                |_| {},
            )
            .is_err()
        );

        // RFC-3339 negative UTC offset formats accurately (not 1970 epoch).
        assert_eq!(
            format_rfc3339_date("2026-08-17T10:30:00-05:00"),
            "2026-08-17T10:30:00-05:00"
        );
    }

    #[test]
    fn builds_blog_overview_map_from_route_fallback_search_index_and_atom_feed() {
        let lib_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();
        let lib = lib_dir.path();
        initialize_test_catalog(lib).unwrap();

        let p1 = lib.join("alps/01.jpg");
        write_test_jpeg(&p1, 400, 300, [40, 80, 140]);
        let id1 = cat_stories::ensure_asset_ids(lib, std::slice::from_ref(&p1)).unwrap()[&p1];

        // Story 1: explicit coordinates + hostile `</script>` title to verify inline JSON XSS escaping.
        let mut s1 = Story::new_draft("Alps </script> Crossing");
        s1.status = StoryStatus::Published;
        s1.theme = Some(StoryTheme::Dark);
        s1.location_label = Some("Tyrol".to_owned());
        s1.location_lat = Some(47.2692);
        s1.location_lon = Some(11.4041);
        s1.cover_asset_id = Some(id1);
        s1.blocks = vec![
            StoryBlock::new_heading("Day 1"),
            StoryBlock::new_text("High passes."),
        ];

        // Story 2: NO explicit story location, only a Map block with bounds -> fallback coordinates!
        let mut s2 = Story::new_draft("Dolomites Loop");
        s2.status = StoryStatus::Published;
        s2.theme = Some(StoryTheme::Light);
        s2.location_label = Some("Cortina".to_owned());
        s2.blocks = vec![
            StoryBlock::new_heading("Sella Ronda"),
            StoryBlock::Map {
                id: crate::stories::new_stable_id(),
                title: Some("Pass route".to_owned()),
                mode: MapMode::RoadRoute {
                    stops: vec![
                        crate::stories::MapStop {
                            label: "Cortina".to_owned(),
                            lat: Some(46.5405),
                            lon: Some(12.1357),
                        },
                        crate::stories::MapStop {
                            label: "Ortisei".to_owned(),
                            lat: Some(46.5750),
                            lon: Some(11.6710),
                        },
                    ],
                    profile: crate::stories::RouteProfile::Driving,
                },
                cached_route: None,
                bounds: Some(crate::stories::MapBounds {
                    min_lat: 46.50,
                    min_lon: 11.60,
                    max_lat: 46.60,
                    max_lon: 12.20,
                }),
            },
        ];

        let site = SiteConfig {
            title: "Road Journal".to_owned(),
            author: "Tester".to_owned(),
            base_url: "https://blog.example.com".to_owned(),
            default_theme: StoryTheme::Dark,
            output_dir: Some(out_dir.path().to_path_buf()),
            image_settings: StoryImageSettings {
                format: StoryImageFormat::Jpeg,
                responsive_widths: vec![400],
                lightbox_width: 400,
                jpeg_quality: 80,
                avif_quality: 68,
            },
            ..SiteConfig::default()
        };

        let broker = ResourceBroker::new(2, 1, 2);
        let pipeline = RenderPipeline::with_broker(cache_dir.path().to_path_buf(), broker, 4);
        let cancel = Arc::new(AtomicBool::new(false));
        let report = build_static_site(
            lib,
            out_dir.path(),
            &site,
            &[s1, s2],
            false,
            &pipeline,
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(report.stories_built, 2);

        // 1. Overview map includes both explicit and route-fallback stories, interactive canvas, and escaped JSON.
        let map_html = fs::read_to_string(out_dir.path().join("map/index.html")).unwrap();
        assert!(map_html.contains("data-theme=\"dark\""));
        assert!(map_html.contains("id=\"stories-overview-map\""));
        assert!(map_html.contains("2 mapped stories"));
        assert!(map_html.contains("46.550, 11.900")); // midpoint of s2 bounds
        assert!(map_html.contains("\\u003c/script\\u003e"));
        assert!(!map_html.contains("Alps </script> Crossing"));

        // 2. Search index contains both stories and headings.
        let search_raw = fs::read_to_string(out_dir.path().join("search-index.json")).unwrap();
        let search_val: serde_json::Value = serde_json::from_str(&search_raw).unwrap();
        let arr = search_val.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert!(
            arr.iter()
                .any(|e| e["headings"] == serde_json::json!(["Sella Ronda"]))
        );

        // 3. Atom feed is well-formed with both links.
        let feed_xml = fs::read_to_string(out_dir.path().join("feed.xml")).unwrap();
        assert!(feed_xml.contains("<feed xmlns=\"http://www.w3.org/2005/Atom\">"));
        assert!(feed_xml.contains("https://blog.example.com/dolomites-loop/"));

        // 4. Static stylesheet includes responsive mobile rules and both theme tokens.
        let css = fs::read_to_string(out_dir.path().join("assets/style.css")).unwrap();
        assert!(css.contains("[data-theme=\"dark\"]"));
        assert!(css.contains("[data-theme=\"light\"]"));
        assert!(css.contains("@media (max-width: 640px)"));
        assert!(css.contains(".overview-map-canvas"));
    }

    #[test]
    fn export_single_story_html_exports_draft_with_live_progress_and_auto_map() {
        let lib_dir = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let lib = lib_dir.path();
        catalog::initialize_test_catalog(lib).unwrap();

        let p1 = lib.join("trip/p1.jpg");
        fs::create_dir_all(p1.parent().unwrap()).unwrap();
        image::RgbImage::from_pixel(600, 400, image::Rgb([40, 80, 120]))
            .save(&p1)
            .unwrap();
        let id1 = catalog::stories::ensure_asset_ids(lib, std::slice::from_ref(&p1)).unwrap()[&p1];

        // Draft story (not Published!) with a photo group and an un-computed GPS map.
        let mut story = Story::new_draft("Weekend Dolomites");
        assert_eq!(story.status, StoryStatus::Draft);
        story.cover_asset_id = Some(id1);
        story.blocks.push(StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            vec![PhotoGroupItem {
                media: StoryMediaRef::LibraryAsset { asset_id: id1 },
                full_row: false,
                caption: None,
                alt: None,
            }],
        ));
        let map = StoryBlock::new_road_map(
            vec![
                super::super::MapStop {
                    label: "Cortina".to_owned(),
                    lat: Some(46.5405),
                    lon: Some(12.1357),
                },
                super::super::MapStop {
                    label: "Bolzano".to_owned(),
                    lat: Some(46.4983),
                    lon: Some(11.3548),
                },
            ],
            super::super::RouteProfile::Driving,
        );
        let map_id = map.id().to_owned();
        story.blocks.push(map);

        let pipeline = RenderPipeline::with_broker(
            cache_dir.path().to_path_buf(),
            crate::scheduler::ResourceBroker::new(2, 1, 2),
            4,
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let mut ticks = Vec::new();
        let report = export_single_story_html(
            lib,
            out_dir.path(),
            &SiteConfig::default(),
            &story,
            &pipeline,
            &cancel,
            |p| ticks.push((p.completed, p.total, p.current_label.clone())),
        )
        .unwrap();

        assert_eq!(report.stories_built, 1);
        assert!(out_dir.path().join("index.html").is_file());
        assert!(out_dir.path().join("assets/style.css").is_file());
        assert!(
            out_dir
                .path()
                .join(format!("media/map-{map_id}.jpg"))
                .is_file()
        );
        assert!(
            out_dir
                .path()
                .join(format!("routes/{map_id}.geojson"))
                .is_file()
        );

        let html = fs::read_to_string(out_dir.path().join("index.html")).unwrap();
        assert!(html.contains("href=\"assets/style.css\""));
        assert!(!html.contains("../index.html"));
        assert!(html.contains(&format!("media/map-{map_id}.jpg")));
        assert!(ticks.len() >= 3);
        assert_eq!(ticks.last().map(|(c, t, _)| (*c, *t)), Some((3, 3)));
    }

    #[test]
    fn photo_group_layouts_emit_expected_classes_sizes_and_css() {
        let mut story = Story::new_draft("Layout Gallery");
        let mut media = ResolvedStoryMedia::default();

        for (idx, layout) in PhotoGroupLayout::ALL.iter().copied().enumerate() {
            let asset_id = (idx + 1) as i64;
            let media_ref = StoryMediaRef::LibraryAsset { asset_id };
            media.photos.insert(
                media_ref.clone(),
                ResolvedPhoto {
                    width: 1600,
                    height: 1067,
                    fallback_src: format!("media/p{asset_id}.jpg"),
                    jpeg_srcset: format!("media/p{asset_id}-800.jpg 800w"),
                    avif_srcset: None,
                    lightbox_href: format!("media/p{asset_id}-2560.jpg"),
                },
            );
            story.blocks.push(StoryBlock::new_photo_group(
                layout,
                vec![PhotoGroupItem {
                    media: media_ref,
                    full_row: false,
                    caption: None,
                    alt: None,
                }],
            ));
        }

        let html = render_story_html(
            &SiteConfig::default(),
            &story,
            &[],
            &media,
            &RenderTarget::Static,
        );

        assert!(html.contains("class=\"story-block photo-group\""));
        assert!(html.contains("class=\"story-block photo-group photo-group--full-bleed\""));
        assert!(html.contains("class=\"story-block photo-group photo-group--inset-center\""));
        assert!(html.contains("class=\"story-block photo-group photo-group--inset-left\""));
        assert!(html.contains("class=\"story-block photo-group photo-group--inset-right\""));
        assert!(html.contains("sizes=\"100vw\""));
        assert!(html.contains("sizes=\"(max-width: 640px) 100vw, 720px\""));
        assert!(
            html.contains("sizes=\"(max-width: 640px) 100vw, (min-width: 2000px) 1680px, 84vw\"")
        );

        // Distinct CSS alignment rules, wide gallery container, and full-viewport hero.
        assert!(
            super::super::assets::STORY_CSS
                .contains("--grid-max: min(100%, max(var(--prose-max), min(84vw, 1680px)));")
        );
        assert!(super::super::assets::STORY_CSS.contains("min-height: 100vh;"));
        assert!(super::super::assets::STORY_CSS.contains(".photo-group--inset-left .photo-row"));
        assert!(super::super::assets::STORY_CSS.contains(".photo-group--inset-center .photo-row"));
        assert!(super::super::assets::STORY_CSS.contains(".photo-group--inset-right .photo-row"));

        // Backward-compatible snake_case serde round-trip for InsetRight.
        let json = serde_json::to_string(&PhotoGroupLayout::InsetRight).unwrap();
        assert_eq!(json, "\"inset_right\"");
        let parsed: PhotoGroupLayout = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, PhotoGroupLayout::InsetRight);
    }
}
