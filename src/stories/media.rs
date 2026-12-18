//! Incremental responsive image & video build pipeline for Photo Stories.
//!
//! Uses Rekesz's [`RenderPipeline`] and [`ResourceBroker`] at
//! [`TaskPriority::UserBatch`] so story builds share CPU/RAW/Disk I/O budgets
//! cleanly with interactive UI work and remain cancellable in the Activity drawer.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    io::{BufWriter, Read as _, Write as _},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use image::{
    DynamicImage, ImageEncoder as _,
    codecs::{avif::AvifEncoder, jpeg::JpegEncoder},
    imageops::FilterType,
};
use serde::{Deserialize, Serialize};

use crate::{
    catalog::{DevelopRecipe, RENDERER_MODEL_VERSION},
    rendering::{
        RenderIdentity, RenderMode, RenderVariant,
        pipeline::{RenderInvocation, RenderPipeline},
    },
    scheduler::{ResourceKind, TaskPriority},
};

use super::{StoryImageFormat, StoryImageSettings};

pub const BUILD_MANIFEST_FILENAME: &str = ".rekesz-build-manifest.json";
const MANIFEST_VERSION: u32 = 2;
const STREAM_COPY_BUF_BYTES: usize = 128 * 1024;

/// One responsive image variant emitted into `<story>/media/`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BuiltImageVariant {
    pub width: u32,
    pub height: u32,
    /// Relative path under `<slug>/`, e.g. `media/<hash>-1600.jpg`.
    pub jpeg_rel_path: String,
    /// Optional AVIF variant relative path (`media/<hash>-1600.avif`).
    #[serde(default)]
    pub avif_rel_path: Option<String>,
}

/// Complete built representation of one story photo across all srcset widths.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BuiltPhotoMedia {
    pub width: u32,
    pub height: u32,
    pub variants: Vec<BuiltImageVariant>,
    pub lightbox_jpeg_rel_path: String,
    pub lightbox_width: u32,
    pub lightbox_height: u32,
}

/// Built representation of one local story video.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuiltVideoMedia {
    pub video_rel_path: String,
    pub mime_type: String,
    pub poster_rel_path: Option<String>,
    pub aspect_ratio: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildManifest {
    pub version: u32,
    #[serde(default)]
    pub built_slugs: BTreeSet<String>,
    #[serde(default)]
    pub photos: BTreeMap<String, BuiltPhotoMedia>,
    #[serde(default)]
    pub videos: BTreeMap<String, BuiltVideoMedia>,
}

impl Default for BuildManifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            built_slugs: BTreeSet::new(),
            photos: BTreeMap::new(),
            videos: BTreeMap::new(),
        }
    }
}

impl BuildManifest {
    pub fn load(output_dir: &Path) -> Self {
        let path = output_dir.join(BUILD_MANIFEST_FILENAME);
        let Ok(bytes) = fs::read(&path) else {
            return Self::default();
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(manifest) if manifest.version == MANIFEST_VERSION => manifest,
            _ => Self::default(),
        }
    }

    pub fn save(&self, output_dir: &Path) -> Result<()> {
        fs::create_dir_all(output_dir)?;
        let json = serde_json::to_vec_pretty(self)?;
        write_atomic(&output_dir.join(BUILD_MANIFEST_FILENAME), &json)
    }
}

/// Atomically writes `bytes` to `destination` via a sibling temp file.
pub fn write_atomic(destination: &Path, bytes: &[u8]) -> Result<()> {
    let parent = destination
        .parent()
        .context("atomic write destination has no parent directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".rekesz-story-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| format!("cannot create temp file in {}", parent.display()))?;
    temp.write_all(bytes)?;
    temp.flush()?;
    temp.persist(destination)
        .map_err(|e| e.error)
        .with_context(|| format!("cannot persist {}", destination.display()))?;
    Ok(())
}

/// Streams `source` to `destination` atomically in bounded chunks (avoiding OOM
/// on multi-GB videos or RAWs) while checking `cancelled` between chunks.
pub fn copy_atomic(source: &Path, destination: &Path, cancelled: &AtomicBool) -> Result<()> {
    let parent = destination
        .parent()
        .context("atomic copy destination has no parent directory")?;
    fs::create_dir_all(parent)?;
    let mut reader = fs::File::open(source)
        .with_context(|| format!("cannot open {} for copy", source.display()))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".rekesz-copy-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| format!("cannot create temp copy in {}", parent.display()))?;
    let mut buf = vec![0u8; STREAM_COPY_BUF_BYTES];
    loop {
        if cancelled.load(Ordering::Acquire) {
            bail!("copy cancelled");
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        temp.write_all(&buf[..n])?;
    }
    temp.flush()?;
    temp.persist(destination)
        .map_err(|e| e.error)
        .with_context(|| format!("cannot persist copied file {}", destination.display()))?;
    Ok(())
}

/// Builds a [`RenderIdentity`] respecting any imported `DevelopRecipe`.
pub fn render_identity_for_recipe(recipe: Option<&DevelopRecipe>) -> Result<RenderIdentity> {
    if let Some(recipe) = recipe {
        Ok(RenderIdentity {
            mode: RenderMode::Developed,
            recipe_digest: recipe.digest()?,
            renderer_model: RENDERER_MODEL_VERSION,
        })
    } else {
        Ok(RenderIdentity::default())
    }
}

/// Computes a deterministic content-addressed cache key for one story photo.
pub fn photo_cache_key(
    slug: &str,
    source_path: &Path,
    recipe_digest: &[u8; 32],
    settings: &StoryImageSettings,
) -> Result<String> {
    let meta = fs::metadata(source_path)
        .with_context(|| format!("cannot stat story photo {}", source_path.display()))?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0u128, |d| d.as_nanos());

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rekesz-story-photo-v1");
    hasher.update(slug.as_bytes());
    hasher.update(b"\0");
    hasher.update(source_path.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(&size.to_le_bytes());
    hasher.update(&mtime_ns.to_le_bytes());
    hasher.update(recipe_digest);
    hasher.update(&RENDERER_MODEL_VERSION.to_le_bytes());
    hasher.update(&[match settings.format {
        StoryImageFormat::Jpeg => 1,
        StoryImageFormat::JpegAndAvif => 2,
    }]);
    hasher.update(&[settings.jpeg_quality, settings.avif_quality]);
    for &w in &settings.responsive_widths {
        hasher.update(&w.to_le_bytes());
    }
    hasher.update(&settings.lightbox_width.to_le_bytes());
    Ok(hex::encode(&hasher.finalize().as_bytes()[..12]))
}

fn photo_files_present(story_dir: &Path, built: &BuiltPhotoMedia) -> bool {
    if !story_dir.join(&built.lightbox_jpeg_rel_path).is_file() {
        return false;
    }
    for v in &built.variants {
        if !story_dir.join(&v.jpeg_rel_path).is_file() {
            return false;
        }
        if let Some(avif) = &v.avif_rel_path
            && !story_dir.join(avif).is_file()
        {
            return false;
        }
    }
    true
}

/// Renders (or reuses cached) responsive variants for one photo in a story.
/// Returns `(manifest_key, BuiltPhotoMedia, cache_hit)`.
#[allow(clippy::too_many_arguments)]
pub fn prepare_story_photo(
    slug: &str,
    story_dir: &Path,
    source_path: &Path,
    recipe: Option<&DevelopRecipe>,
    settings: &StoryImageSettings,
    pipeline: &RenderPipeline,
    manifest: &mut BuildManifest,
    cancelled: &Arc<AtomicBool>,
) -> Result<(String, BuiltPhotoMedia, bool)> {
    if cancelled.load(Ordering::Acquire) {
        bail!("story build cancelled");
    }
    let identity = render_identity_for_recipe(recipe)?;
    let key = photo_cache_key(slug, source_path, &identity.recipe_digest, settings)?;
    let manifest_key = format!("{slug}:{key}");

    if let Some(existing) = manifest.photos.get(&manifest_key)
        && photo_files_present(story_dir, existing)
    {
        return Ok((manifest_key, existing.clone(), true));
    }

    let max_needed_w = settings
        .responsive_widths
        .iter()
        .copied()
        .chain(std::iter::once(settings.lightbox_width))
        .max()
        .unwrap_or(2048);
    let render_variant = if max_needed_w <= 2400 {
        RenderVariant::Preview {
            max_width: max_needed_w,
            max_height: max_needed_w,
        }
    } else {
        RenderVariant::Full
    };

    let rendered = pipeline
        .render_with_recipe(
            RenderInvocation {
                path: source_path.to_path_buf(),
                variant: render_variant,
                render_identity: identity,
                recipe,
                priority: TaskPriority::UserBatch,
                durable_cache_write: false,
            },
            cancelled,
        )
        .map_err(|e| anyhow::anyhow!("render failed for {}: {e}", source_path.display()))?;

    if cancelled.load(Ordering::Acquire) {
        bail!("story build cancelled");
    }

    let broker = pipeline.broker();
    let full_image = match Arc::try_unwrap(rendered) {
        Ok(owned) => owned.image,
        Err(shared) => shared.image.clone(),
    };
    let (src_w, src_h) = (full_image.width().max(1), full_image.height().max(1));

    let media_dir = story_dir.join("media");
    {
        let Some(_disk) = broker.acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
        else {
            bail!("story build cancelled");
        };
        fs::create_dir_all(&media_dir)?;
    }

    let mut target_widths: Vec<u32> = settings
        .responsive_widths
        .iter()
        .map(|&w| w.min(src_w).max(1))
        .collect();
    target_widths.sort_unstable();
    target_widths.dedup();
    if target_widths.is_empty() {
        target_widths.push(src_w);
    }

    let lightbox_target_w = settings.lightbox_width.min(src_w).max(1);
    let mut variants = Vec::with_capacity(target_widths.len());
    let mut encoded_jpegs: HashMap<u32, (String, u32, u32)> = HashMap::new();

    for target_w in target_widths {
        if cancelled.load(Ordering::Acquire) {
            bail!("story build cancelled");
        }
        // Acquire Cpu per variant so Interactive/Visible UI work can preempt
        // cleanly between variants, and drop Cpu before writing under DiskIo.
        let (w, h, jpeg_bytes, avif_bytes) = {
            let Some(_cpu) = broker.acquire(ResourceKind::Cpu, TaskPriority::UserBatch, cancelled)
            else {
                bail!("story build cancelled");
            };
            let resized = resize_to_width(&full_image, target_w);
            let (w, h) = (resized.width(), resized.height());
            let jpeg_bytes = encode_jpeg_bytes(&resized, settings.jpeg_quality)?;
            let avif_bytes = if settings.format == StoryImageFormat::JpegAndAvif {
                if cancelled.load(Ordering::Acquire) {
                    bail!("story build cancelled");
                }
                Some(encode_avif_bytes(&resized, settings.avif_quality)?)
            } else {
                None
            };
            (w, h, jpeg_bytes, avif_bytes)
        };

        let jpeg_rel = format!("media/{key}-{w}.jpg");
        let avif_rel = avif_bytes.as_ref().map(|_| format!("media/{key}-{w}.avif"));
        {
            let Some(_disk) =
                broker.acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
            else {
                bail!("story build cancelled");
            };
            write_atomic(&story_dir.join(&jpeg_rel), &jpeg_bytes)?;
            if let (Some(rel), Some(bytes)) = (&avif_rel, &avif_bytes) {
                write_atomic(&story_dir.join(rel), bytes)?;
            }
        }

        encoded_jpegs.insert(w, (jpeg_rel.clone(), w, h));
        variants.push(BuiltImageVariant {
            width: w,
            height: h,
            jpeg_rel_path: jpeg_rel,
            avif_rel_path: avif_rel,
        });
    }

    let (lightbox_jpeg_rel_path, lightbox_width, lightbox_height) = if let Some(existing) =
        encoded_jpegs.get(&lightbox_target_w)
    {
        existing.clone()
    } else {
        let (w, h, jpeg_bytes) = {
            let Some(_cpu) = broker.acquire(ResourceKind::Cpu, TaskPriority::UserBatch, cancelled)
            else {
                bail!("story build cancelled");
            };
            let resized = resize_to_width(&full_image, lightbox_target_w);
            let (w, h) = (resized.width(), resized.height());
            let bytes = encode_jpeg_bytes(&resized, settings.jpeg_quality)?;
            (w, h, bytes)
        };
        let rel = format!("media/{key}-{w}.jpg");
        {
            let Some(_disk) =
                broker.acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
            else {
                bail!("story build cancelled");
            };
            write_atomic(&story_dir.join(&rel), &jpeg_bytes)?;
        }
        (rel, w, h)
    };

    let built = BuiltPhotoMedia {
        width: src_w,
        height: src_h,
        variants,
        lightbox_jpeg_rel_path,
        lightbox_width,
        lightbox_height,
    };
    manifest.photos.insert(manifest_key.clone(), built.clone());
    Ok((manifest_key, built, false))
}

fn resize_to_width(image: &DynamicImage, target_w: u32) -> DynamicImage {
    let (src_w, src_h) = (image.width().max(1), image.height().max(1));
    if target_w >= src_w {
        return image.clone();
    }
    let target_h = ((u64::from(src_h) * u64::from(target_w) + u64::from(src_w) / 2)
        / u64::from(src_w))
    .max(1) as u32;
    image.resize_exact(target_w, target_h, FilterType::Lanczos3)
}

pub fn encode_jpeg_bytes(image: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let rgb = image.to_rgb8();
    let mut out = Vec::with_capacity(64 * 1024);
    {
        let mut writer = BufWriter::new(&mut out);
        let mut encoder = JpegEncoder::new_with_quality(&mut writer, quality.clamp(1, 100));
        encoder
            .encode(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .context("JPEG encoding failed")?;
        writer.flush()?;
    }
    Ok(out)
}

pub fn encode_avif_bytes(image: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let rgb = image.to_rgb8();
    let mut out = Vec::with_capacity(64 * 1024);
    {
        let mut writer = BufWriter::new(&mut out);
        // Bound ravif to 1 thread so AVIF encoding honors ResourceBroker's CPU
        // permit budget instead of saturating Rayon's global thread pool.
        let encoder = AvifEncoder::new_with_speed_quality(&mut writer, 6, quality.clamp(1, 100))
            .with_num_threads(Some(1));
        encoder
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .context("AVIF encoding failed")?;
        writer.flush()?;
    }
    Ok(out)
}

/// Checks whether `ffmpeg` is available on `PATH` (memoized across the process).
pub fn ffmpeg_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        Command::new("ffmpeg")
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Probes video pixel dimensions via `ffprobe`, aborting promptly if
/// `cancelled` is set or if `ffprobe` takes longer than 5 seconds.
pub fn probe_video_dimensions_cancellable(
    path: &Path,
    cancelled: &AtomicBool,
) -> Option<(u32, u32)> {
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let child = Command::new("ffprobe")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=s=x:p=0",
        ])
        .arg(path)
        .spawn()
        .ok()?;
    let mut guard = ChildKillGuard { child: Some(child) };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if cancelled.load(Ordering::Acquire) || std::time::Instant::now() >= deadline {
            return None;
        }
        let child = guard.child.as_mut()?;
        if let Some(status) = child.try_wait().ok()? {
            let mut finished = guard.child.take()?;
            if !status.success() {
                return None;
            }
            let mut stdout = finished.stdout.take()?;
            let mut buf = Vec::new();
            stdout.by_ref().take(256).read_to_end(&mut buf).ok()?;
            let text = String::from_utf8_lossy(&buf);
            let line = text.lines().next()?.trim();
            let (w, h) = line.split_once('x')?;
            let width: u32 = w.parse().ok()?;
            let height: u32 = h.parse().ok()?;
            return (width > 0 && height > 0).then_some((width, height));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn video_mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("ogv") => "video/ogg",
        _ => "video/mp4",
    }
}

struct ChildKillGuard {
    child: Option<std::process::Child>,
}

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run_cancellable_command(command: &mut Command, cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Acquire) {
        bail!("story build cancelled");
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to spawn external process")?;
    let mut guard = ChildKillGuard { child: Some(child) };
    loop {
        if cancelled.load(Ordering::Acquire) {
            bail!("story build cancelled");
        }
        let Some(child) = guard.child.as_mut() else {
            bail!("external process handle missing");
        };
        if let Some(status) = child.try_wait()? {
            guard.child = None;
            if status.success() {
                return Ok(());
            }
            bail!("external process failed with status {status}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Copies (or optionally transcodes via `ffmpeg`) a local video into
/// `<story_dir>/media/`, caching results in [`BuildManifest`].
/// Returns `(manifest_key, BuiltVideoMedia, cache_hit)`.
#[allow(clippy::too_many_arguments)]
pub fn prepare_story_video(
    slug: &str,
    story_dir: &Path,
    source_path: &Path,
    transcode_for_web: bool,
    pipeline: &RenderPipeline,
    manifest: &mut BuildManifest,
    cancelled: &Arc<AtomicBool>,
) -> Result<(String, BuiltVideoMedia, bool)> {
    if cancelled.load(Ordering::Acquire) {
        bail!("story build cancelled");
    }
    let meta = fs::metadata(source_path)
        .with_context(|| format!("cannot stat story video {}", source_path.display()))?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0u128, |d| d.as_nanos());
    let can_ffmpeg = ffmpeg_available();

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rekesz-story-video-v2");
    hasher.update(slug.as_bytes());
    hasher.update(b"\0");
    hasher.update(source_path.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(&size.to_le_bytes());
    hasher.update(&mtime_ns.to_le_bytes());
    hasher.update(&[u8::from(transcode_for_web), u8::from(can_ffmpeg)]);
    let key = hex::encode(&hasher.finalize().as_bytes()[..12]);
    let manifest_key = format!("{slug}:vid:{key}");

    if let Some(existing) = manifest.videos.get(&manifest_key)
        && story_dir.join(&existing.video_rel_path).is_file()
        && existing
            .poster_rel_path
            .as_ref()
            .is_none_or(|p| story_dir.join(p).is_file())
    {
        return Ok((manifest_key, existing.clone(), true));
    }

    let media_dir = story_dir.join("media");
    fs::create_dir_all(&media_dir)?;
    let broker = pipeline.broker();
    let probed_aspect = {
        let Some(_disk) = broker.acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
        else {
            bail!("story build cancelled");
        };
        probe_video_dimensions_cancellable(source_path, cancelled)
            .map(|(w, h)| w as f32 / h as f32)
            .filter(|r| r.is_finite() && (0.05..=20.0).contains(r))
    };
    if cancelled.load(Ordering::Acquire) {
        bail!("story build cancelled");
    }

    let (video_rel_path, mime_type) = if transcode_for_web && can_ffmpeg {
        let Some(_cpu_permit) =
            broker.acquire(ResourceKind::Cpu, TaskPriority::UserBatch, cancelled)
        else {
            bail!("story build cancelled");
        };
        let rel = format!("media/{key}.mp4");
        let dest = story_dir.join(&rel);
        let temp_path = tempfile::Builder::new()
            .prefix(".rekesz-vid-")
            .suffix(".mp4")
            .tempfile_in(&media_dir)?
            .into_temp_path();
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-y", "-i"])
            .arg(source_path)
            .args([
                "-threads",
                "2",
                "-c:v",
                "libx264",
                "-crf",
                "23",
                "-preset",
                "medium",
                "-vf",
                "scale='min(1920,iw)':'min(1920,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-movflags",
                "+faststart",
            ])
            .arg(&*temp_path);
        run_cancellable_command(&mut cmd, cancelled)?;
        temp_path
            .persist(&dest)
            .map_err(|e| e.error)
            .with_context(|| format!("cannot persist transcoded video {}", dest.display()))?;
        (rel, "video/mp4".to_owned())
    } else {
        let Some(_disk_permit) =
            broker.acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancelled)
        else {
            bail!("story build cancelled");
        };
        let ext = source_path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| {
                !e.is_empty() && e.len() <= 16 && e.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .unwrap_or("mp4");
        let rel = format!("media/{key}.{ext}");
        let dest = story_dir.join(&rel);
        copy_atomic(source_path, &dest, cancelled)?;
        (rel, video_mime_type(source_path).to_owned())
    };

    if cancelled.load(Ordering::Acquire) {
        bail!("story build cancelled");
    }

    let poster_rel_path = if can_ffmpeg {
        let Some(_cpu_permit) =
            broker.acquire(ResourceKind::Cpu, TaskPriority::UserBatch, cancelled)
        else {
            bail!("story build cancelled");
        };
        let rel = format!("media/{key}-poster.jpg");
        let dest = story_dir.join(&rel);
        let temp_path = tempfile::Builder::new()
            .prefix(".rekesz-poster-")
            .suffix(".jpg")
            .tempfile_in(&media_dir)?
            .into_temp_path();
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-y", "-ss", "00:00:00.5", "-i"])
            .arg(source_path)
            .args(["-frames:v", "1", "-q:v", "3"])
            .arg(&*temp_path);
        match run_cancellable_command(&mut cmd, cancelled) {
            Ok(()) if temp_path.metadata().is_ok_and(|m| m.len() > 0) => {
                temp_path
                    .persist(&dest)
                    .map_err(|e| e.error)
                    .with_context(|| format!("cannot persist poster {}", dest.display()))?;
                Some(rel)
            }
            Ok(()) => None,
            Err(_) if cancelled.load(Ordering::Acquire) => bail!("story build cancelled"),
            Err(_) => None,
        }
    } else {
        None
    };

    let built = BuiltVideoMedia {
        video_rel_path,
        mime_type,
        poster_rel_path,
        aspect_ratio: probed_aspect,
    };
    manifest.videos.insert(manifest_key.clone(), built.clone());
    Ok((manifest_key, built, false))
}

/// Removes files inside `<story_dir>/<subdir>/` that are not in `keep_rel_paths`.
pub fn prune_stale_subdir(
    story_dir: &Path,
    subdir: &str,
    keep_rel_paths: &HashSet<String>,
) -> Result<usize> {
    let dir = story_dir.join(subdir);
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut pruned = 0usize;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let rel = format!("{subdir}/{}", name.to_string_lossy());
        if !keep_rel_paths.contains(&rel) {
            fs::remove_file(entry.path())?;
            pruned += 1;
        }
    }
    Ok(pruned)
}
