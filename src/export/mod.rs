//! Multi-image export settings, filename templating, resizing, encoding, and
//! background session execution.

use std::{
    collections::HashSet,
    fs,
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use anyhow::{Context as _, Result};
use chrono::{DateTime, Local};
use image::{
    DynamicImage, ImageEncoder as _,
    codecs::{jpeg::JpegEncoder, png::PngEncoder, tiff::TiffEncoder, webp::WebPEncoder},
    imageops::FilterType,
};
use serde::{Deserialize, Serialize};

use crate::{
    catalog::DevelopRecipe,
    rendering::{
        RenderIdentity, RenderVariant,
        pipeline::{RenderInvocation, RenderPipeline},
    },
    scheduler::{ResourceKind, TaskPriority},
};

/// Output image file format for exports.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    #[default]
    Jpeg,
    Png,
    Webp,
    Tiff,
}

impl ExportFormat {
    pub const ALL: [Self; 4] = [Self::Jpeg, Self::Png, Self::Webp, Self::Tiff];

    pub fn label(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Webp => "WebP",
            Self::Tiff => "TIFF",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Tiff => "tiff",
        }
    }

    pub fn supports_quality(self) -> bool {
        matches!(self, Self::Jpeg)
    }

    pub fn summary(self, jpeg_quality: u8) -> String {
        match self {
            Self::Jpeg => format!("JPEG · {}%", jpeg_quality.clamp(1, 100)),
            Self::Png => "PNG · lossless".to_owned(),
            Self::Webp => "WebP · lossless".to_owned(),
            Self::Tiff => "TIFF · lossless".to_owned(),
        }
    }
}

/// How exported filenames are constructed.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ExportNamingRule {
    /// Keep the source file's stem (e.g. `IMG_1432.jpg`).
    #[default]
    Original,
    /// Prefix + padded sequence number (e.g. `Visegrad_001.jpg`).
    Sequence,
    /// Custom token template supporting `{name}`, `{index}`, `{index:0N}`,
    /// `{date}`, and `{album}`.
    Template,
}

impl ExportNamingRule {
    pub const ALL: [Self; 3] = [Self::Original, Self::Sequence, Self::Template];

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Sequence => "Sequence",
            Self::Template => "Template",
        }
    }
}

/// What to do when a target filename already exists on disk.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ExportConflictPolicy {
    /// Append `-1`, `-2`, … to avoid overwriting existing files.
    #[default]
    AutoRename,
    /// Replace existing files at the target path.
    Overwrite,
    /// Leave existing files untouched and skip exporting that photo.
    Skip,
}

impl ExportConflictPolicy {
    pub const ALL: [Self; 3] = [Self::AutoRename, Self::Overwrite, Self::Skip];

    pub fn label(self) -> &'static str {
        match self {
            Self::AutoRename => "Auto-rename",
            Self::Overwrite => "Overwrite",
            Self::Skip => "Skip",
        }
    }
}

/// How optional resizing constrains output dimensions.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ExportResizeMode {
    /// Fit the longer side to `resize_long_edge` pixels.
    #[default]
    LongEdge,
    /// Fit inside `resize_max_width` × `resize_max_height` preserving aspect
    /// ratio.
    FitBounds,
    /// Scale both dimensions by `resize_percent`%.
    Percentage,
}

impl ExportResizeMode {
    pub const ALL: [Self; 3] = [Self::LongEdge, Self::FitBounds, Self::Percentage];

    pub fn label(self) -> &'static str {
        match self {
            Self::LongEdge => "Long edge",
            Self::FitBounds => "Width × Height",
            Self::Percentage => "Scale %",
        }
    }
}

/// Persisted export configuration remembered across export sessions and app
/// restarts.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(default)]
pub struct ExportSettings {
    pub destination: Option<PathBuf>,
    pub naming_rule: ExportNamingRule,
    pub sequence_prefix: String,
    pub naming_template: String,
    pub sequence_start: u32,
    pub conflict_policy: ExportConflictPolicy,
    pub format: ExportFormat,
    pub jpeg_quality: u8,
    pub apply_develop_edits: bool,
    pub resize_enabled: bool,
    pub resize_mode: ExportResizeMode,
    pub resize_long_edge: u32,
    pub resize_max_width: u32,
    pub resize_max_height: u32,
    pub resize_percent: u16,
    pub dont_enlarge: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            destination: None,
            naming_rule: ExportNamingRule::Original,
            sequence_prefix: "photo".to_owned(),
            naming_template: "{date}_{name}".to_owned(),
            sequence_start: 1,
            conflict_policy: ExportConflictPolicy::AutoRename,
            format: ExportFormat::Jpeg,
            jpeg_quality: 90,
            apply_develop_edits: true,
            resize_enabled: false,
            resize_mode: ExportResizeMode::LongEdge,
            resize_long_edge: 2048,
            resize_max_width: 1920,
            resize_max_height: 1080,
            resize_percent: 50,
            dont_enlarge: true,
        }
    }
}

impl ExportSettings {
    /// Clamps persisted values into safe ranges on load.
    pub fn normalize(&mut self) {
        self.jpeg_quality = self.jpeg_quality.clamp(1, 100);
        if self.resize_long_edge == 0 {
            self.resize_long_edge = 2048;
        }
        if self.resize_max_width == 0 {
            self.resize_max_width = 1920;
        }
        if self.resize_max_height == 0 {
            self.resize_max_height = 1080;
        }
        if self.resize_percent == 0 {
            self.resize_percent = 50;
        }
        self.resize_percent = self.resize_percent.clamp(1, 400);
    }

    /// Validates user-edited settings before starting an export job.
    pub fn validate(&self) -> std::result::Result<(), String> {
        let Some(destination) = self.destination.as_ref() else {
            return Err("Choose a destination directory.".to_owned());
        };
        if destination.as_os_str().is_empty() {
            return Err("Choose a destination directory.".to_owned());
        }
        if destination.exists() && !destination.is_dir() {
            return Err("The chosen destination path is a file, not a directory.".to_owned());
        }
        match self.naming_rule {
            ExportNamingRule::Original => {}
            ExportNamingRule::Sequence => {
                if self.sequence_prefix.contains('/') || self.sequence_prefix.contains('\\') {
                    return Err("Filename prefix cannot contain “/” or “\\”.".to_owned());
                }
            }
            ExportNamingRule::Template => {
                let trimmed = self.naming_template.trim();
                if trimmed.is_empty() {
                    return Err("Enter a filename template.".to_owned());
                }
                if trimmed.contains('/') || trimmed.contains('\\') {
                    return Err("Filename template cannot contain “/” or “\\”.".to_owned());
                }
            }
        }
        if !(1..=100).contains(&self.jpeg_quality) {
            return Err("JPEG quality must be between 1 and 100.".to_owned());
        }
        if self.resize_enabled {
            match self.resize_mode {
                ExportResizeMode::LongEdge => {
                    if self.resize_long_edge == 0 || self.resize_long_edge > 65_535 {
                        return Err("Long edge must be between 1 and 65535 pixels.".to_owned());
                    }
                }
                ExportResizeMode::FitBounds => {
                    if self.resize_max_width == 0
                        || self.resize_max_width > 65_535
                        || self.resize_max_height == 0
                        || self.resize_max_height > 65_535
                    {
                        return Err(
                            "Width and height must be between 1 and 65535 pixels.".to_owned()
                        );
                    }
                }
                ExportResizeMode::Percentage => {
                    if !(1..=400).contains(&self.resize_percent) {
                        return Err("Scale percentage must be between 1% and 400%.".to_owned());
                    }
                }
            }
        }
        Ok(())
    }

    /// Suggested default destination directory when none has been saved yet.
    pub fn fallback_destination(source_hint: Option<&Path>) -> PathBuf {
        if let Some(user_dirs) = directories::UserDirs::new() {
            if let Some(pictures) = user_dirs.picture_dir() {
                return pictures.join("Rekesz Exports");
            }
            if let Some(desktop) = user_dirs.desktop_dir() {
                return desktop.to_path_buf();
            }
            return user_dirs.home_dir().join("Rekesz Exports");
        }
        source_hint
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// Builds a sanitized filename stem for item `position` (0-based) within a
/// batch of `batch_len` photos.
pub fn render_stem(
    settings: &ExportSettings,
    source_path: &Path,
    capture_time: Option<SystemTime>,
    position: usize,
    batch_len: usize,
) -> String {
    let original_stem = source_path
        .file_stem()
        .unwrap_or(source_path.as_os_str())
        .to_string_lossy();
    let seq_number = u64::from(settings.sequence_start).saturating_add(position as u64);
    let max_number =
        u64::from(settings.sequence_start).saturating_add(batch_len.saturating_sub(1) as u64);
    let default_pad = decimal_digits(max_number).max(3);

    let raw = match settings.naming_rule {
        ExportNamingRule::Original => original_stem.into_owned(),
        ExportNamingRule::Sequence => {
            let prefix = settings.sequence_prefix.trim();
            if prefix.is_empty() {
                format!("{seq_number:0default_pad$}")
            } else {
                format!("{prefix}_{seq_number:0default_pad$}")
            }
        }
        ExportNamingRule::Template => expand_template(
            &settings.naming_template,
            &original_stem,
            source_path,
            capture_time,
            seq_number,
            default_pad,
        ),
    };
    sanitize_filename_stem(&raw)
}

/// Computes preview output filenames for up to `max_examples` items from a
/// pending export list, including batch-internal collision deduplication.
pub fn preview_filenames(
    settings: &ExportSettings,
    items: &[(PathBuf, Option<SystemTime>)],
    max_examples: usize,
) -> Vec<String> {
    let ext = settings.format.extension();
    let mut reserved = HashSet::new();
    let mut out = Vec::with_capacity(items.len().min(max_examples));
    for (position, (path, capture_time)) in items.iter().take(max_examples).enumerate() {
        let stem = render_stem(settings, path, *capture_time, position, items.len());
        let name = reserve_unique_filename(&stem, ext, &mut reserved);
        out.push(name);
    }
    out
}

fn expand_template(
    template: &str,
    original_stem: &str,
    source_path: &Path,
    capture_time: Option<SystemTime>,
    seq_number: u64,
    default_pad: usize,
) -> String {
    let mut result = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        result.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            result.push_str(&rest[open..]);
            return result;
        };
        let token = &after_open[..close];
        match token {
            "name" => result.push_str(original_stem),
            "index" => result.push_str(&format!("{seq_number:0default_pad$}")),
            "date" => result.push_str(&format_export_date(source_path, capture_time)),
            "album" => {
                let album = source_path
                    .parent()
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "album".to_owned());
                result.push_str(&album);
            }
            other if other.starts_with("index:0") => {
                if let Ok(width) = other["index:0".len()..].parse::<usize>()
                    && (1..=9).contains(&width)
                {
                    result.push_str(&format!("{seq_number:0width$}"));
                } else {
                    result.push('{');
                    result.push_str(other);
                    result.push('}');
                }
            }
            unknown => {
                result.push('{');
                result.push_str(unknown);
                result.push('}');
            }
        }
        rest = &after_open[close + 1..];
    }
    result.push_str(rest);
    result
}

fn format_export_date(source_path: &Path, capture_time: Option<SystemTime>) -> String {
    let time = capture_time
        .or_else(|| {
            fs::metadata(source_path)
                .ok()
                .and_then(|m| m.modified().ok())
        })
        .unwrap_or_else(SystemTime::now);
    let local: DateTime<Local> = DateTime::from(time);
    local.format("%Y-%m-%d").to_string()
}

fn decimal_digits(mut value: u64) -> usize {
    let mut digits = 1;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

fn sanitize_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "export".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn reserve_unique_filename(stem: &str, ext: &str, reserved: &mut HashSet<String>) -> String {
    let candidate = format!("{stem}.{ext}");
    if reserved.insert(candidate.to_lowercase()) {
        return candidate;
    }
    for suffix in 1_u32.. {
        let candidate = format!("{stem}-{suffix}.{ext}");
        if reserved.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    unreachable!("unbounded suffix loop")
}

/// Resolution result for a single export destination path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResolvedDestination {
    Write(PathBuf),
    Skip(PathBuf),
}

/// Computes the target path in `destination_dir`, avoiding collisions with both
/// earlier files in the same batch (`reserved`) and pre-existing files on disk
/// according to `policy`.
pub fn resolve_destination_path(
    destination_dir: &Path,
    stem: &str,
    ext: &str,
    policy: ExportConflictPolicy,
    reserved: &mut HashSet<String>,
) -> ResolvedDestination {
    let base = reserve_unique_filename(stem, ext, reserved);
    let initial_path = destination_dir.join(&base);
    if !initial_path.exists() {
        return ResolvedDestination::Write(initial_path);
    }
    match policy {
        ExportConflictPolicy::Overwrite => ResolvedDestination::Write(initial_path),
        ExportConflictPolicy::Skip => ResolvedDestination::Skip(initial_path),
        ExportConflictPolicy::AutoRename => {
            let base_stem = Path::new(&base)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| stem.to_owned());
            for suffix in 1_u32.. {
                let candidate = format!("{base_stem}-{suffix}.{ext}");
                let path = destination_dir.join(&candidate);
                if !path.exists() && reserved.insert(candidate.to_lowercase()) {
                    return ResolvedDestination::Write(path);
                }
            }
            unreachable!("unbounded conflict loop")
        }
    }
}

/// Computes the target output dimensions for `resize_for_export`.
pub fn compute_target_dimensions(width: u32, height: u32, settings: &ExportSettings) -> (u32, u32) {
    if !settings.resize_enabled || width == 0 || height == 0 {
        return (width, height);
    }
    let scale = match settings.resize_mode {
        ExportResizeMode::LongEdge => {
            let long_side = width.max(height);
            if settings.dont_enlarge && long_side <= settings.resize_long_edge {
                return (width, height);
            }
            f64::from(settings.resize_long_edge) / f64::from(long_side)
        }
        ExportResizeMode::FitBounds => {
            if settings.dont_enlarge
                && width <= settings.resize_max_width
                && height <= settings.resize_max_height
            {
                return (width, height);
            }
            let sx = f64::from(settings.resize_max_width) / f64::from(width);
            let sy = f64::from(settings.resize_max_height) / f64::from(height);
            sx.min(sy)
        }
        ExportResizeMode::Percentage => {
            if settings.dont_enlarge && settings.resize_percent >= 100 {
                return (width, height);
            }
            f64::from(settings.resize_percent) / 100.0
        }
    };
    let target_w = (f64::from(width) * scale).round().max(1.0) as u32;
    let target_h = (f64::from(height) * scale).round().max(1.0) as u32;
    (target_w, target_h)
}

/// Resizes `image` according to `settings` using high-quality Lanczos3
/// resampling. Returns `image` untouched when resizing is disabled or
/// `dont_enlarge` prevents upscaling.
pub fn resize_for_export(image: DynamicImage, settings: &ExportSettings) -> DynamicImage {
    let (src_w, src_h) = (image.width(), image.height());
    let (target_w, target_h) = compute_target_dimensions(src_w, src_h, settings);
    if target_w == src_w && target_h == src_h {
        return image;
    }
    image.resize_exact(target_w, target_h, FilterType::Lanczos3)
}

/// Encodes `image` to `destination` atomically via a temporary file in the same
/// directory, returning the number of bytes written.
pub fn encode_image_to_file(
    image: &DynamicImage,
    format: ExportFormat,
    jpeg_quality: u8,
    destination: &Path,
) -> Result<u64> {
    let parent = destination
        .parent()
        .context("export destination has no parent directory")?;
    let mut temp = tempfile::Builder::new()
        .prefix(".rekesz-export-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| {
            format!(
                "cannot create temporary export file in {}",
                parent.display()
            )
        })?;

    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        match format {
            ExportFormat::Jpeg => {
                let rgb = image.to_rgb8();
                let mut encoder =
                    JpegEncoder::new_with_quality(&mut writer, jpeg_quality.clamp(1, 100));
                encoder
                    .encode(
                        rgb.as_raw(),
                        rgb.width(),
                        rgb.height(),
                        image::ExtendedColorType::Rgb8,
                    )
                    .context("JPEG encoding failed")?;
            }
            ExportFormat::Png => {
                let rgba = image.to_rgba8();
                let encoder = PngEncoder::new(&mut writer);
                encoder
                    .write_image(
                        rgba.as_raw(),
                        rgba.width(),
                        rgba.height(),
                        image::ExtendedColorType::Rgba8,
                    )
                    .context("PNG encoding failed")?;
            }
            ExportFormat::Webp => {
                let rgba = image.to_rgba8();
                let encoder = WebPEncoder::new_lossless(&mut writer);
                encoder
                    .encode(
                        rgba.as_raw(),
                        rgba.width(),
                        rgba.height(),
                        image::ExtendedColorType::Rgba8,
                    )
                    .context("WebP encoding failed")?;
            }
            ExportFormat::Tiff => {
                let rgb = image.to_rgb8();
                let encoder = TiffEncoder::new(&mut writer);
                encoder
                    .write_image(
                        rgb.as_raw(),
                        rgb.width(),
                        rgb.height(),
                        image::ExtendedColorType::Rgb8,
                    )
                    .context("TIFF encoding failed")?;
            }
        }
        writer.flush().context("flushing exported image failed")?;
    }

    let bytes = temp.as_file().metadata().map(|m| m.len()).unwrap_or(0);
    temp.persist(destination)
        .map_err(|error| error.error)
        .with_context(|| format!("cannot write exported file {}", destination.display()))?;
    Ok(bytes)
}

/// One photo queued inside an export session.
#[derive(Clone, Debug)]
pub struct ExportJobItem {
    pub path: PathBuf,
    pub capture_time: Option<SystemTime>,
    pub render_identity: RenderIdentity,
    pub recipe: Option<DevelopRecipe>,
}

/// Per-file error recorded during an export session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportFileError {
    pub source: PathBuf,
    pub message: String,
}

/// Lifecycle state of an export session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportStatus {
    Queued,
    Running,
    Completed,
    Cancelled,
}

/// Live progress snapshot of one background export session, shared between the
/// worker thread and the UI's status bar / activity drawer.
#[derive(Clone, Debug)]
pub struct ExportJobState {
    pub id: u64,
    pub scope_label: String,
    pub destination: PathBuf,
    pub format_summary: String,
    pub total: usize,
    pub completed: usize,
    pub exported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub bytes_written: u64,
    pub current_file: Option<String>,
    pub status: ExportStatus,
    pub errors: Vec<ExportFileError>,
}

impl ExportJobState {
    pub fn new(
        id: u64,
        scope_label: String,
        destination: PathBuf,
        settings: &ExportSettings,
        total: usize,
    ) -> Self {
        Self {
            id,
            scope_label,
            destination,
            format_summary: settings.format.summary(settings.jpeg_quality),
            total,
            completed: 0,
            exported: 0,
            skipped: 0,
            failed: 0,
            bytes_written: 0,
            current_file: None,
            status: ExportStatus::Running,
            errors: Vec::new(),
        }
    }

    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            (self.completed as f32 / self.total as f32).clamp(0.0, 1.0)
        }
    }

    /// Status-bar summary text (`design/ui-guidelines.md` §4: precise, never
    /// optimistic).
    pub fn status_bar_label(&self) -> String {
        if self.status == ExportStatus::Queued {
            return format!(
                "Export queued · 0/{} {}",
                self.total,
                if self.total == 1 { "photo" } else { "photos" }
            );
        }
        let mut label = format!(
            "Exporting… {}/{} {}",
            self.completed,
            self.total,
            if self.total == 1 { "photo" } else { "photos" }
        );
        if let Some(current) = &self.current_file {
            label.push_str(" · ");
            label.push_str(current);
        }
        label
    }

    /// Concise completion message for the app status banner.
    pub fn completion_banner(&self) -> String {
        let dest_name = self
            .destination
            .file_name()
            .unwrap_or(self.destination.as_os_str())
            .to_string_lossy();
        match self.status {
            ExportStatus::Cancelled => format!(
                "Export cancelled · {}/{} exported to {}",
                self.exported, self.total, dest_name
            ),
            ExportStatus::Completed if self.failed > 0 => format!(
                "Export finished with {} {} ({} exported, {} skipped) — open details for errors",
                self.failed,
                if self.failed == 1 { "error" } else { "errors" },
                self.exported,
                self.skipped
            ),
            ExportStatus::Completed if self.skipped > 0 => format!(
                "Exported {} {} to {} ({} skipped)",
                self.exported,
                if self.exported == 1 {
                    "photo"
                } else {
                    "photos"
                },
                dest_name,
                self.skipped
            ),
            ExportStatus::Completed => format!(
                "Exported {} {} to {}",
                self.exported,
                if self.exported == 1 {
                    "photo"
                } else {
                    "photos"
                },
                dest_name
            ),
            ExportStatus::Queued | ExportStatus::Running => self.status_bar_label(),
        }
    }
}

/// Runs a multi-image export session synchronously on a background thread,
/// updating `progress` after every photo and honoring `cancelled`.
pub fn run_export_session(
    pipeline: &RenderPipeline,
    items: &[ExportJobItem],
    settings: &ExportSettings,
    progress: &Arc<Mutex<ExportJobState>>,
    cancelled: &Arc<AtomicBool>,
    on_update: impl Fn(),
) {
    let Some(destination_dir) = settings.destination.as_ref() else {
        if let Ok(mut state) = progress.lock() {
            state.failed = items.len();
            state.completed = items.len();
            state.status = ExportStatus::Completed;
            state.errors.push(ExportFileError {
                source: PathBuf::new(),
                message: "No destination directory configured.".to_owned(),
            });
        }
        on_update();
        return;
    };

    let broker = pipeline.broker();
    let dir_create = {
        let Some(_disk_permit) =
            broker.acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
        else {
            if let Ok(mut state) = progress.lock() {
                state.current_file = None;
                state.status = ExportStatus::Cancelled;
            }
            on_update();
            return;
        };
        fs::create_dir_all(destination_dir)
    };
    if let Err(error) = dir_create {
        if let Ok(mut state) = progress.lock() {
            state.failed = items.len();
            state.completed = items.len();
            state.status = ExportStatus::Completed;
            state.errors.push(ExportFileError {
                source: destination_dir.clone(),
                message: format!(
                    "Could not create destination directory {}: {error}",
                    destination_dir.display()
                ),
            });
        }
        on_update();
        return;
    }

    let ext = settings.format.extension();
    let mut reserved = HashSet::new();

    for (position, item) in items.iter().enumerate() {
        if cancelled.load(Ordering::Acquire) {
            if let Ok(mut state) = progress.lock() {
                state.current_file = None;
                state.status = ExportStatus::Cancelled;
            }
            on_update();
            return;
        }

        let display_name = item
            .path
            .file_name()
            .unwrap_or(item.path.as_os_str())
            .to_string_lossy()
            .into_owned();
        if let Ok(mut state) = progress.lock() {
            state.current_file = Some(display_name);
        }
        on_update();

        let stem = render_stem(
            settings,
            &item.path,
            item.capture_time,
            position,
            items.len(),
        );
        let resolved = resolve_destination_path(
            destination_dir,
            &stem,
            ext,
            settings.conflict_policy,
            &mut reserved,
        );
        let target_path = match resolved {
            ResolvedDestination::Skip(_) => {
                if let Ok(mut state) = progress.lock() {
                    state.skipped += 1;
                    state.completed += 1;
                }
                on_update();
                continue;
            }
            ResolvedDestination::Write(path) => path,
        };

        let rendered = pipeline.render_with_recipe(
            RenderInvocation {
                path: item.path.clone(),
                variant: RenderVariant::Full,
                render_identity: item.render_identity,
                recipe: item.recipe.as_ref(),
                priority: TaskPriority::UserBatch,
                durable_cache_write: false,
            },
            cancelled,
        );

        if cancelled.load(Ordering::Acquire) {
            if let Ok(mut state) = progress.lock() {
                state.current_file = None;
                state.status = ExportStatus::Cancelled;
            }
            on_update();
            return;
        }

        let write_result = match rendered {
            Ok(rendered) => {
                let Some(_cpu_permit) =
                    broker.acquire(ResourceKind::Cpu, TaskPriority::UserBatch, cancelled)
                else {
                    if let Ok(mut state) = progress.lock() {
                        state.current_file = None;
                        state.status = ExportStatus::Cancelled;
                    }
                    on_update();
                    return;
                };
                let image = match Arc::try_unwrap(rendered) {
                    Ok(owned) => owned.image,
                    Err(shared) => shared.image.clone(),
                };
                let resized = resize_for_export(image, settings);
                encode_image_to_file(
                    &resized,
                    settings.format,
                    settings.jpeg_quality,
                    &target_path,
                )
            }
            Err(error) => Err(anyhow::anyhow!("{error}")),
        };

        if let Ok(mut state) = progress.lock() {
            match write_result {
                Ok(bytes) => {
                    state.exported += 1;
                    state.bytes_written = state.bytes_written.saturating_add(bytes);
                }
                Err(error) => {
                    state.failed += 1;
                    state.errors.push(ExportFileError {
                        source: item.path.clone(),
                        message: format!("{error:#}"),
                    });
                }
            }
            state.completed += 1;
        }
        on_update();
    }

    if let Ok(mut state) = progress.lock() {
        state.current_file = None;
        state.status = if cancelled.load(Ordering::Acquire) {
            ExportStatus::Cancelled
        } else {
            ExportStatus::Completed
        };
    }
    on_update();
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use image::{Rgb, RgbImage};
    use test_r::test;

    fn sample_image(w: u32, h: u32) -> DynamicImage {
        let mut img = RgbImage::new(w, h);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            *pixel = Rgb([
                ((x * 255) / w.max(1)) as u8,
                ((y * 255) / h.max(1)) as u8,
                128,
            ]);
        }
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn naming_rules_and_sanitization() {
        let dt = Local.with_ymd_and_hms(2026, 7, 14, 15, 30, 0).unwrap();
        let capture_time = Some(SystemTime::from(dt));
        let source = Path::new("/photos/2026/Visegrad/IMG_1432.CR3");

        let mut settings = ExportSettings::default();
        assert_eq!(
            render_stem(&settings, source, capture_time, 0, 5),
            "IMG_1432"
        );

        settings.naming_rule = ExportNamingRule::Sequence;
        settings.sequence_prefix = "Trip".to_owned();
        settings.sequence_start = 10;
        assert_eq!(
            render_stem(&settings, source, capture_time, 2, 5),
            "Trip_012"
        );

        settings.naming_rule = ExportNamingRule::Template;
        settings.naming_template = "{date}_{album}_{name}_{index:04}".to_owned();
        settings.sequence_start = 1;
        assert_eq!(
            render_stem(&settings, source, capture_time, 0, 5),
            "2026-07-14_Visegrad_IMG_1432_0001"
        );

        // Path traversal / illegal filename characters are sanitized.
        settings.naming_template = "../bad:name?*{name}".to_owned();
        let stem = render_stem(&settings, source, capture_time, 0, 1);
        assert!(!stem.contains('/'));
        assert!(!stem.contains(':'));
        assert!(!stem.contains('*'));
        assert!(!stem.contains('?'));
    }

    #[test]
    fn preview_filenames_deduplicates_identical_stems_in_batch() {
        let settings = ExportSettings::default();
        let items = vec![
            (PathBuf::from("/a/IMG_0001.CR3"), None),
            (PathBuf::from("/b/IMG_0001.CR3"), None),
        ];
        assert_eq!(
            preview_filenames(&settings, &items, 3),
            vec!["IMG_0001.jpg".to_owned(), "IMG_0001-1.jpg".to_owned()]
        );
    }

    #[test]
    fn destination_conflict_policies() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("photo.jpg");
        fs::write(&existing, b"existing").unwrap();

        let mut reserved = HashSet::new();
        assert_eq!(
            resolve_destination_path(
                dir.path(),
                "photo",
                "jpg",
                ExportConflictPolicy::Skip,
                &mut reserved
            ),
            ResolvedDestination::Skip(existing.clone())
        );

        let mut reserved = HashSet::new();
        assert_eq!(
            resolve_destination_path(
                dir.path(),
                "photo",
                "jpg",
                ExportConflictPolicy::Overwrite,
                &mut reserved
            ),
            ResolvedDestination::Write(existing.clone())
        );

        let mut reserved = HashSet::new();
        assert_eq!(
            resolve_destination_path(
                dir.path(),
                "photo",
                "jpg",
                ExportConflictPolicy::AutoRename,
                &mut reserved
            ),
            ResolvedDestination::Write(dir.path().join("photo-1.jpg"))
        );
    }

    #[test]
    fn resize_modes_preserve_aspect_and_respect_dont_enlarge() {
        let mut settings = ExportSettings {
            resize_enabled: true,
            resize_mode: ExportResizeMode::LongEdge,
            resize_long_edge: 1000,
            dont_enlarge: true,
            ..Default::default()
        };
        assert_eq!(
            compute_target_dimensions(4000, 3000, &settings),
            (1000, 750)
        );
        assert_eq!(compute_target_dimensions(800, 600, &settings), (800, 600));

        settings.dont_enlarge = false;
        assert_eq!(compute_target_dimensions(800, 600, &settings), (1000, 750));

        settings.resize_mode = ExportResizeMode::FitBounds;
        settings.resize_max_width = 1920;
        settings.resize_max_height = 1080;
        settings.dont_enlarge = true;
        assert_eq!(
            compute_target_dimensions(4000, 3000, &settings),
            (1440, 1080)
        );
        assert_eq!(
            compute_target_dimensions(4000, 2000, &settings),
            (1920, 960)
        );

        settings.resize_mode = ExportResizeMode::Percentage;
        settings.resize_percent = 50;
        assert_eq!(compute_target_dimensions(400, 200, &settings), (200, 100));
    }

    #[test]
    fn encodes_all_supported_formats_and_quality_affects_jpeg_size() {
        let dir = tempfile::tempdir().unwrap();
        let img = sample_image(120, 80);

        for format in ExportFormat::ALL {
            let path = dir.path().join(format!("out.{}", format.extension()));
            let bytes = encode_image_to_file(&img, format, 90, &path).unwrap();
            assert!(bytes > 0);
            let decoded = image::open(&path).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (120, 80));
        }

        let low_path = dir.path().join("low.jpg");
        let high_path = dir.path().join("high.jpg");
        let low = encode_image_to_file(&img, ExportFormat::Jpeg, 20, &low_path).unwrap();
        let high = encode_image_to_file(&img, ExportFormat::Jpeg, 98, &high_path).unwrap();
        assert!(high > low);
    }

    #[test]
    fn settings_validation_catches_invalid_inputs() {
        let mut settings = ExportSettings::default();
        assert!(settings.validate().is_err());

        let dir = tempfile::tempdir().unwrap();
        settings.destination = Some(dir.path().to_path_buf());
        assert!(settings.validate().is_ok());

        settings.naming_rule = ExportNamingRule::Template;
        settings.naming_template = "   ".to_owned();
        assert!(settings.validate().is_err());

        settings.naming_template = "sub/file".to_owned();
        assert!(settings.validate().is_err());

        settings.naming_template = "{name}".to_owned();
        settings.resize_enabled = true;
        settings.resize_mode = ExportResizeMode::LongEdge;
        settings.resize_long_edge = 0;
        assert!(settings.validate().is_err());
    }

    #[test]
    fn export_session_respects_broker_cpu_and_cancels_while_waiting_on_permit() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("photo.png");
        let destination = dir.path().join("out");
        sample_image(32, 32).save(&source).unwrap();

        let broker = crate::scheduler::ResourceBroker::new(1, 1, 2);
        let held_cpu = broker
            .acquire(
                ResourceKind::Cpu,
                TaskPriority::Visible,
                &AtomicBool::new(false),
            )
            .unwrap();
        let pipeline = RenderPipeline::with_broker(dir.path().join("cache"), broker.clone(), 1);

        let settings = ExportSettings {
            destination: Some(destination.clone()),
            ..ExportSettings::default()
        };
        let items = vec![ExportJobItem {
            path: source,
            capture_time: None,
            render_identity: RenderIdentity::default(),
            recipe: None,
        }];
        let progress = Arc::new(Mutex::new(ExportJobState::new(
            1,
            "Test".to_owned(),
            destination,
            &settings,
            items.len(),
        )));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = {
            let progress = Arc::clone(&progress);
            let cancelled = Arc::clone(&cancelled);
            std::thread::spawn(move || {
                run_export_session(&pipeline, &items, &settings, &progress, &cancelled, || {});
            })
        };

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while broker.snapshot().cpu.waiters == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "export session did not wait on shared Cpu broker"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        cancelled.store(true, Ordering::Release);
        worker.join().unwrap();
        assert_eq!(progress.lock().unwrap().status, ExportStatus::Cancelled);
        drop(held_cpu);
    }

    #[test]
    fn export_session_cancels_while_waiting_on_disk_io_dir_create() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("photo.png");
        let destination = dir.path().join("nested/out");
        sample_image(16, 16).save(&source).unwrap();

        let broker = crate::scheduler::ResourceBroker::new(2, 1, 1);
        let held_disk = broker
            .acquire(
                ResourceKind::DiskIo,
                TaskPriority::Interactive,
                &AtomicBool::new(false),
            )
            .unwrap();
        let pipeline = RenderPipeline::with_broker(dir.path().join("cache"), broker.clone(), 1);
        let settings = ExportSettings {
            destination: Some(destination.clone()),
            ..ExportSettings::default()
        };
        let items = vec![ExportJobItem {
            path: source,
            capture_time: None,
            render_identity: RenderIdentity::default(),
            recipe: None,
        }];
        let progress = Arc::new(Mutex::new(ExportJobState::new(
            1,
            "Test".to_owned(),
            destination.clone(),
            &settings,
            items.len(),
        )));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = {
            let progress = Arc::clone(&progress);
            let cancelled = Arc::clone(&cancelled);
            std::thread::spawn(move || {
                run_export_session(&pipeline, &items, &settings, &progress, &cancelled, || {});
            })
        };

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while broker.snapshot().disk_io.waiters == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "export session did not wait on shared DiskIo broker"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        cancelled.store(true, Ordering::Release);
        worker.join().unwrap();
        assert_eq!(progress.lock().unwrap().status, ExportStatus::Cancelled);
        assert!(!destination.exists());
        drop(held_disk);
    }
}
