//! Exposure.co story fetcher, HTML/JSON seed parser, and Range-based JPEG
//! EXIF/XMP + thumbnail inspector with persistent local disk cache.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::{Cursor, Read as _},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{NaiveDate, NaiveDateTime};
use image::{DynamicImage, ImageDecoder as _, ImageReader};
use rekesz::scheduler::{ResourceBroker, TaskPriority, TrackedTaskKind, TrackedTaskStatus};
use serde::{Deserialize, Serialize};

use super::gmaps::decode_html_entities;

const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const HEADER_RANGE_BYTES: usize = 131_072; // 128 KiB covers EXIF + ICC + Adobe XMP packets
const MAX_THUMB_BYTES: u64 = 4 * 1024 * 1024;

/// Validates that a remote URL is strictly `http://` or `https://` with a non-empty host.
pub fn validate_http_url(raw: &str) -> Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(raw).with_context(|| format!("invalid URL: {raw:?}"))?;
    match parsed.scheme() {
        "http" | "https" if parsed.host_str().is_some_and(|h| !h.is_empty()) => Ok(parsed),
        _ => bail!("URL must use http:// or https:// with a valid host: {raw:?}"),
    }
}

/// Converts an untrusted remote key/slug/URL into a safe single-segment cache filename stem
/// that can never traverse directories (`..`, `/`, `\`) or collide across hosts.
pub fn safe_cache_key(raw: &str) -> String {
    let mut prefix = String::with_capacity(48);
    for ch in raw.chars() {
        if prefix.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            prefix.push(ch);
        }
    }
    let hash = hex::encode(&blake3::hash(raw.as_bytes()).as_bytes()[..8]);
    if prefix.is_empty() {
        hash
    } else {
        format!("{prefix}-{hash}")
    }
}

/// Atomically writes bytes to `path` via a sibling temporary file + rename so concurrent
/// readers or interrupted runs never observe truncated cache files.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("failed to create temp file in {}", parent.display()))?;
    std::io::Write::write_all(&mut tmp, bytes)?;
    tmp.persist(path)
        .map_err(|e| anyhow::anyhow!("failed to persist {}: {}", path.display(), e.error))?;
    Ok(())
}

fn decode_image_with_orientation(bytes: &[u8]) -> Result<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("failed to detect image format")?;
    let mut decoder = reader
        .into_decoder()
        .context("failed to initialize image decoder")?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).context("failed to decode image")?;
    if let Some(orient) = orientation {
        img.apply_orientation(orient);
    }
    Ok(img)
}

/// HTTP client + persistent disk cache under `<cache_root>/exposure-import-cache/`.
pub struct ExposureClient {
    http: reqwest::blocking::Client,
    cache_dir: PathBuf,
}

impl ExposureClient {
    pub fn new(cache_root: &Path) -> Result<Self> {
        let cache_dir = cache_root.join("exposure-import-cache");
        fs::create_dir_all(&cache_dir)?;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static(
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            ),
        );
        headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static("en-US,en;q=0.9"),
        );
        let http = reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .build()
            .context("failed to initialize HTTP client")?;
        Ok(Self { http, cache_dir })
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Discovers all story URLs from `<site_base>/index.md`.
    pub fn discover_story_urls(&self, site_base: &str, refresh: bool) -> Result<Vec<String>> {
        validate_http_url(site_base)?;
        let base = site_base.trim_end_matches('/');
        let index_url = format!("{base}/index.md");
        let cache_file = format!("{}.md", safe_cache_key(&index_url));
        let md = self.fetch_text_cached("index", &cache_file, &index_url, refresh)?;
        let mut urls = BTreeSet::new();
        let needle = "[Read full story](";
        let mut rest = md.as_str();
        while let Some(pos) = rest.find(needle) {
            rest = &rest[pos + needle.len()..];
            if let Some(end) = rest.find(')') {
                let url = rest[..end].trim();
                if validate_http_url(url).is_ok() {
                    urls.insert(url.to_owned());
                }
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }
        Ok(urls.into_iter().collect())
    }

    /// Fetches and parses a single Exposure story page.
    pub fn fetch_story(&self, story_url: &str, refresh: bool) -> Result<ExposureStory> {
        validate_http_url(story_url)?;
        let cache_file = format!("{}.html", safe_cache_key(story_url));
        let html = self.fetch_text_cached("stories", &cache_file, story_url, refresh)?;
        parse_exposure_story_html(story_url, &html)
    }

    /// Range-fetches the first 128 KiB of an Exposure `original.jpg` (or cover JPEG)
    /// and parses its embedded EXIF + Adobe XMP metadata (cached as JSON on disk).
    pub fn fetch_image_header_meta(
        &self,
        cache_key: &str,
        original_url: &str,
    ) -> Result<ExposureImageMeta> {
        validate_http_url(original_url)?;
        let meta_dir = self.cache_dir.join("meta");
        fs::create_dir_all(&meta_dir)?;
        let safe_key = safe_cache_key(cache_key);
        let meta_path = meta_dir.join(format!("{safe_key}.json"));
        if meta_path.is_file()
            && let Ok(text) = fs::read_to_string(&meta_path)
            && let Ok(meta) = serde_json::from_str::<ExposureImageMeta>(&text)
        {
            return Ok(meta);
        }

        let range_header = format!("bytes=0-{}", HEADER_RANGE_BYTES - 1);
        let mut last_err = String::new();
        let mut fetched_bytes: Option<Vec<u8>> = None;
        for attempt in 0..3u64 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(attempt * 500));
            }
            match self
                .http
                .get(original_url)
                .header(reqwest::header::RANGE, &range_header)
                .send()
            {
                Ok(resp) if resp.status().is_success() => {
                    let mut bytes = Vec::with_capacity(HEADER_RANGE_BYTES.min(64 * 1024));
                    match resp.take(HEADER_RANGE_BYTES as u64).read_to_end(&mut bytes) {
                        Ok(_) => {
                            fetched_bytes = Some(bytes);
                            break;
                        }
                        Err(err) => {
                            last_err = format!("body read error: {err}");
                        }
                    }
                }
                Ok(resp) if resp.status().as_u16() == 429 || resp.status().is_server_error() => {
                    last_err = format!("HTTP {}", resp.status());
                }
                Ok(resp) => {
                    bail!(
                        "HTTP {} fetching image header from {original_url}",
                        resp.status()
                    );
                }
                Err(err) => {
                    last_err = format!("{err:#}");
                }
            }
        }
        let bytes = fetched_bytes.ok_or_else(|| {
            anyhow::anyhow!("failed to fetch header bytes from {original_url} ({last_err})")
        })?;
        // Reject soft-200 HTML error/challenge pages so they never poison the meta cache.
        if !looks_like_image_header(&bytes) {
            bail!("non-image response fetching header from {original_url}");
        }
        let meta = parse_jpeg_header_meta(&bytes);
        if let Ok(encoded) = serde_json::to_string(&meta) {
            let _ = write_atomic(&meta_path, encoded.as_bytes());
        }
        Ok(meta)
    }

    /// Fetches and caches a small 256px JPEG thumbnail from Exposure's CDN for
    /// fast local visual verification / matching.
    pub fn fetch_thumbnail_256(
        &self,
        cache_key: &str,
        original_url: &str,
    ) -> Result<(PathBuf, DynamicImage)> {
        validate_http_url(original_url)?;
        let thumb_dir = self.cache_dir.join("thumbs");
        fs::create_dir_all(&thumb_dir)?;
        let safe_key = safe_cache_key(cache_key);
        let thumb_path = thumb_dir.join(format!("{safe_key}.jpg"));
        if thumb_path.is_file() {
            if let Ok(bytes) = fs::read(&thumb_path)
                && let Ok(img) = decode_image_with_orientation(&bytes)
            {
                return Ok((thumb_path, img));
            }
            // Cached file was corrupt/HTML challenge — evict and re-fetch cleanly.
            let _ = fs::remove_file(&thumb_path);
        }

        let resized_url = format!("{original_url};resize(256,_).jpeg");
        let mut last_err = String::new();
        let mut fetched_data: Option<Vec<u8>> = None;
        for attempt in 0..3u64 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(attempt * 500));
            }
            match self.http.get(&resized_url).send() {
                Ok(resp) if resp.status().is_success() => {
                    let mut data = Vec::new();
                    match resp.take(MAX_THUMB_BYTES + 1).read_to_end(&mut data) {
                        Ok(_) => {
                            if data.len() as u64 > MAX_THUMB_BYTES {
                                bail!(
                                    "Exposure thumbnail exceeded {MAX_THUMB_BYTES} bytes for {cache_key}"
                                );
                            }
                            fetched_data = Some(data);
                            break;
                        }
                        Err(err) => {
                            last_err = format!("body read error: {err}");
                        }
                    }
                }
                Ok(resp) if resp.status().as_u16() == 429 || resp.status().is_server_error() => {
                    last_err = format!("HTTP {}", resp.status());
                }
                Ok(resp) => {
                    bail!("HTTP {} fetching thumbnail {resized_url}", resp.status());
                }
                Err(err) => {
                    last_err = format!("{err:#}");
                }
            }
        }
        let data = fetched_data.ok_or_else(|| {
            anyhow::anyhow!("failed to fetch thumbnail {resized_url} ({last_err})")
        })?;
        // Validate & decode BEFORE persisting so error/challenge pages never poison cache.
        let img = decode_image_with_orientation(&data)
            .with_context(|| format!("failed to decode Exposure thumbnail for {cache_key}"))?;
        let _ = write_atomic(&thumb_path, &data);
        Ok((thumb_path, img))
    }

    /// Prefetches EXIF/XMP headers (128 KiB Range requests) and 256px thumbnails
    /// concurrently using work-stealing scoped threads tracked via `ResourceBroker`.
    pub fn prefetch_headers_and_thumbs(
        &self,
        items: &[(String, String)],
        broker: &ResourceBroker,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<HashMap<String, ExposureImageMeta>> {
        if cancelled.load(Ordering::Acquire) {
            bail!("exposure prefetch cancelled");
        }
        if items.is_empty() {
            return Ok(HashMap::new());
        }
        let _task = broker.track_task(
            TrackedTaskKind::StoryBuild,
            format!("Prefetch {} Exposure headers & thumbs", items.len()),
            TaskPriority::Visible,
            TrackedTaskStatus::Running,
            Some(Arc::clone(cancelled)),
        );
        let workers = 8usize.min(items.len()).max(1);
        let next_idx = AtomicUsize::new(0);
        let batches: Vec<Vec<(String, ExposureImageMeta)>> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let next_idx = &next_idx;
                handles.push(scope.spawn(move || {
                    let mut out = Vec::new();
                    while !cancelled.load(Ordering::Acquire) {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some((key, url)) = items.get(idx) else {
                            break;
                        };
                        let meta = match self.fetch_image_header_meta(key, url) {
                            Ok(m) => m,
                            Err(err) => {
                                eprintln!("  [warn] header fetch failed for {key}: {err:#}");
                                ExposureImageMeta::default()
                            }
                        };
                        if cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(err) = self.fetch_thumbnail_256(key, url) {
                            eprintln!("  [warn] thumbnail fetch failed for {key}: {err:#}");
                        }
                        out.push((key.clone(), meta));
                    }
                    out
                }));
            }
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        if cancelled.load(Ordering::Acquire) {
            bail!("exposure prefetch cancelled");
        }
        let mut map = HashMap::with_capacity(items.len());
        for batch in batches {
            for (k, m) in batch {
                map.insert(k, m);
            }
        }
        Ok(map)
    }

    fn fetch_text_cached(
        &self,
        subdir: &str,
        filename: &str,
        url: &str,
        refresh: bool,
    ) -> Result<String> {
        validate_http_url(url)?;
        let dir = self.cache_dir.join(subdir);
        fs::create_dir_all(&dir)?;
        let path = dir.join(filename);
        if !refresh
            && path.is_file()
            && let Ok(text) = fs::read_to_string(&path)
            && !text.is_empty()
        {
            return Ok(text);
        }
        // Exposure.co requires HTTP/2 on Cloudflare edges while reqwest here is HTTP/1.1-only;
        // use system curl (HTTP/2) with strict scheme/timeout/argument-injection guards.
        let mut last_err = String::new();
        for attempt in 0..3u64 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(attempt * 2));
            }
            let output = std::process::Command::new("curl")
                .args([
                    "-fsSL",
                    "-g",
                    "--proto",
                    "=http,https",
                    "--proto-redir",
                    "=http,https",
                    "--connect-timeout",
                    "15",
                    "--max-time",
                    "60",
                    "-A",
                    USER_AGENT,
                    "-H",
                    "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                    "-H",
                    "Accept-Language: en-US,en;q=0.9",
                    "--",
                    url,
                ])
                .output()
                .with_context(|| format!("curl failed for {url}"))?;
            if output.status.success() {
                let text = String::from_utf8(output.stdout)
                    .with_context(|| format!("non-UTF-8 response from {url}"))?;
                let _ = write_atomic(&path, text.as_bytes());
                return Ok(text);
            }
            last_err = format!(
                "{}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        bail!("GET {url} failed after retries ({last_err})")
    }
}

pub fn slug_from_url(url: &str) -> String {
    let without_frag = url.split('#').next().unwrap_or(url);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let candidate = without_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("story");
    let cleaned: String = candidate
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "story".to_owned()
    } else {
        cleaned
    }
}

/// Complete parsed Exposure story from its HTML page.
#[derive(Clone, Debug)]
pub struct ExposureStory {
    pub url: String,
    pub post_id: u64,
    pub slug: String,
    pub title: String,
    pub subtitle: String,
    pub published_at_unix: Option<i64>,
    pub dark_theme: bool,
    pub location: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub cover_url: Option<String>,
    pub cover_file_name: Option<String>,
    pub groups: Vec<ExposureGroup>,
}

#[derive(Clone, Debug)]
pub struct ExposureGroup {
    pub id: u64,
    pub group_type: String,
    pub title: Option<String>,
    pub content_html: Option<String>,
    pub caption: Option<String>,
    pub full_width: bool,
    pub align: Option<String>,
    pub video_url: Option<String>,
    pub video_embed_html: Option<String>,
    pub photos: Vec<ExposurePhoto>,
}

#[derive(Clone, Debug)]
pub struct ExposurePhoto {
    pub photo_key: String,
    pub asset_url: String,
    pub fill_width: bool,
    pub caption: Option<String>,
    pub alt_text: Option<String>,
    pub upload_file_name: Option<String>,
    pub page_exif: Option<ExposurePageExif>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ExposurePageExif {
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_make: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length_mm: Option<f64>,
    pub aperture: Option<f64>,
    pub exposure_seconds: Option<f64>,
    pub iso: Option<u32>,
}

/// EXIF + XMP metadata extracted from the first 128 KiB of an Exposure `original.jpg`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ExposureImageMeta {
    /// `YYYY-MM-DD HH:MM:SS` from EXIF DateTimeOriginal or XMP CreateDate.
    pub capture_datetime: Option<String>,
    /// `YYYY-MM-DD` date prefix if available.
    pub capture_date: Option<String>,
    /// Original camera filename preserved by Lightroom in XMP (`crs:RawFileName` / `xmpMM:PreservedFileName`).
    pub preserved_file_name: Option<String>,
    pub original_document_id: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length_mm: Option<f64>,
    pub aperture: Option<f64>,
    pub exposure_seconds: Option<f64>,
    pub iso: Option<u32>,
    pub gps_lat: Option<f64>,
    pub gps_lon: Option<f64>,
}

impl ExposureImageMeta {
    pub fn parsed_datetime(&self) -> Option<NaiveDateTime> {
        let raw = self.capture_datetime.as_deref()?;
        NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S").ok()
    }

    pub fn parsed_date(&self) -> Option<NaiveDate> {
        let raw = self.capture_date.as_deref()?;
        NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()
    }
}

#[derive(Deserialize)]
struct RawPostSeed {
    id: u64,
    slug: String,
    title: String,
    published_at: Option<i64>,
    #[serde(default)]
    dark_theme: bool,
    location: Option<String>,
    lat: Option<f64>,
    lon: Option<f64>,
    cover_photo_file_name: Option<String>,
    cover_photo_updated_at: Option<i64>,
}

#[derive(Deserialize)]
struct RawPhotoGroup {
    id: u64,
    #[serde(default)]
    position: i64,
    group_type: String,
    title: Option<String>,
    content: Option<String>,
    caption: Option<String>,
    #[serde(default)]
    full_width: bool,
    align: Option<String>,
    video_url: Option<String>,
    video_embed: Option<serde_json::Value>,
    #[serde(default)]
    video_embeds: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawPhoto {
    id: u64,
    photo_key: String,
    asset_url: String,
    #[serde(default)]
    fill_width: bool,
    caption: Option<String>,
    alt_text: Option<String>,
    file_name: Option<String>,
}

pub fn parse_exposure_story_html(url: &str, html: &str) -> Result<ExposureStory> {
    let post_json = extract_js_var_json(html, "postSeed")
        .context("missing `postSeed` JSON in Exposure story HTML")?;
    let groups_json = extract_js_var_json(html, "photoGroups")
        .context("missing `photoGroups` JSON in Exposure story HTML")?;
    let photos_json = extract_js_var_json(html, "photos")
        .context("missing `photos` JSON in Exposure story HTML")?;

    let post: RawPostSeed =
        serde_json::from_str(post_json).context("failed to parse postSeed JSON")?;
    let mut raw_groups: Vec<RawPhotoGroup> =
        serde_json::from_str(groups_json).context("failed to parse photoGroups JSON")?;
    let raw_photos_map: HashMap<String, Vec<RawPhoto>> =
        serde_json::from_str(photos_json).context("failed to parse photos JSON")?;

    let page_exif_map = extract_page_exif_map(html);
    let subtitle = extract_subtitle(html).unwrap_or_default();

    let cover_url = extract_cover_url(html, post.id, post.cover_photo_updated_at);

    raw_groups.sort_by_key(|g| g.position);

    let mut groups = Vec::with_capacity(raw_groups.len());
    for g in raw_groups {
        let video_embed_html = extract_embed_html(&g.video_embed, &g.video_embeds);
        let group_photos = raw_photos_map
            .get(&g.id.to_string())
            .cloned_or_empty()
            .into_iter()
            .map(|p| ExposurePhoto {
                photo_key: p.photo_key,
                asset_url: p.asset_url,
                fill_width: p.fill_width,
                caption: p.caption.filter(|s| !s.trim().is_empty()),
                alt_text: p.alt_text.filter(|s| !s.trim().is_empty()),
                upload_file_name: p.file_name.filter(|s| !s.trim().is_empty()),
                page_exif: page_exif_map.get(&p.id.to_string()).cloned(),
            })
            .collect();

        groups.push(ExposureGroup {
            id: g.id,
            group_type: g.group_type,
            title: g.title.filter(|s| !s.trim().is_empty()),
            content_html: g.content,
            caption: g.caption.filter(|s| !s.trim().is_empty()),
            full_width: g.full_width,
            align: g.align,
            video_url: g.video_url.filter(|s| !s.trim().is_empty()),
            video_embed_html,
            photos: group_photos,
        });
    }

    Ok(ExposureStory {
        url: url.to_owned(),
        post_id: post.id,
        slug: post.slug,
        title: post.title.trim().to_owned(),
        subtitle,
        published_at_unix: post.published_at,
        dark_theme: post.dark_theme,
        location: post.location.filter(|s| !s.trim().is_empty()),
        lat: post.lat,
        lon: post.lon,
        cover_url,
        cover_file_name: post.cover_photo_file_name.filter(|s| !s.trim().is_empty()),
        groups,
    })
}

trait OptionVecExt<T> {
    fn cloned_or_empty(self) -> Vec<T>;
}

impl<T> OptionVecExt<T> for Option<&Vec<T>>
where
    T: Clone,
{
    fn cloned_or_empty(self) -> Vec<T> {
        self.cloned().unwrap_or_default()
    }
}

impl Clone for RawPhoto {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            photo_key: self.photo_key.clone(),
            asset_url: self.asset_url.clone(),
            fill_width: self.fill_width,
            caption: self.caption.clone(),
            alt_text: self.alt_text.clone(),
            file_name: self.file_name.clone(),
        }
    }
}

fn extract_embed_html(
    single: &Option<serde_json::Value>,
    list: &[serde_json::Value],
) -> Option<String> {
    if let Some(val) = single
        && let Some(h) = embed_value_html(val)
    {
        return Some(h);
    }
    for val in list {
        if let Some(h) = embed_value_html(val) {
            return Some(h);
        }
    }
    None
}

fn embed_value_html(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        serde_json::Value::Object(map) => map
            .get("html")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
        _ => None,
    }
}

fn extract_subtitle(html: &str) -> Option<String> {
    let needle = r#"data-field-name="subtitle""#;
    let pos = html.find(needle)?;
    let open_lt = html[..pos].rfind('<')?;
    let tag_name = html[open_lt + 1..pos]
        .split_whitespace()
        .next()
        .unwrap_or("h2")
        .to_ascii_lowercase();
    let after = &html[pos..];
    let gt = after.find('>')?;
    let body = &after[gt + 1..];
    let close_needle = format!("</{tag_name}");
    let body_lower = body.to_ascii_lowercase();
    let end = body_lower.find(&close_needle)?;
    let raw = strip_html_tags(&body[..end]);
    let decoded = decode_html_entities(&raw);
    let cleaned = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn extract_cover_url(html: &str, post_id: u64, cover_updated_at: Option<i64>) -> Option<String> {
    let prefix =
        format!("https://exposure.accelerator.net/production/posts/{post_id}/cover-photo/");
    if let Some(pos) = html.find(&prefix) {
        let rest = &html[pos..];
        let end = rest
            .find([';', '"', '\'', ')', ' ', '\n', '\r', '<', '>'])
            .unwrap_or(rest.len());
        let url = &rest[..end];
        if url.len() > prefix.len() {
            return Some(url.to_owned());
        }
    }
    cover_updated_at.map(|ts| format!("{prefix}cover-{ts}.jpg"))
}

fn extract_page_exif_map(html: &str) -> HashMap<String, ExposurePageExif> {
    let Some(pos) = html.find("data-exif='") else {
        return HashMap::new();
    };
    let rest = &html[pos + "data-exif='".len()..];
    let Some(end) = rest.find('\'') else {
        return HashMap::new();
    };
    let decoded = decode_html_entities(&rest[..end]);
    serde_json::from_str(&decoded).unwrap_or_default()
}

/// Extracts a balanced JSON object/array assigned to `var_name = ...` in JS.
pub fn extract_js_var_json<'a>(html: &'a str, var_name: &str) -> Option<&'a str> {
    let mut search_from = 0usize;
    while let Some(rel) = html[search_from..].find(var_name) {
        let start = search_from + rel;
        let prev_ok = start == 0 || {
            let b = html.as_bytes()[start - 1];
            !b.is_ascii_alphanumeric() && !matches!(b, b'_' | b'.' | b'"' | b'\'' | b'-')
        };
        let after_name = &html[start + var_name.len()..];
        let trimmed = after_name.trim_start();
        if prev_ok
            && let Some(after_eq) = trimmed.strip_prefix('=')
            && !after_eq.starts_with('=')
        {
            let val_start_slice = after_eq.trim_start();
            if let Some(first) = val_start_slice.as_bytes().first().copied()
                && (first == b'{' || first == b'[')
            {
                let offset = val_start_slice.as_ptr() as usize - html.as_ptr() as usize;
                if let Some(end) = find_balanced_json_end(&html[offset..]) {
                    let slice = &html[offset..offset + end];
                    if serde_json::from_str::<serde_json::Value>(slice).is_ok() {
                        return Some(slice);
                    }
                }
            }
        }
        search_from = start + var_name.len();
    }
    None
}

fn find_balanced_json_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn looks_like_image_header(data: &[u8]) -> bool {
    if data.len() < 4 {
        return false;
    }
    // JPEG (FFD8), PNG (89504E47), GIF (GIF87a/GIF89a), WebP (RIFF....WEBP), TIFF/HEIF/AVIF
    (data[0] == 0xFF && data[1] == 0xD8)
        || data.starts_with(b"\x89PNG")
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP")
        || data.starts_with(b"II*\0")
        || data.starts_with(b"MM\0*")
        || (data.len() >= 12 && &data[4..8] == b"ftyp")
}

/// Parses EXIF + Adobe XMP metadata from the leading bytes of a JPEG (or PNG/WebP/TIFF) file.
pub fn parse_jpeg_header_meta(data: &[u8]) -> ExposureImageMeta {
    let mut meta = ExposureImageMeta::default();
    if data.len() < 4 {
        return meta;
    }
    if data[0] != 0xFF || data[1] != 0xD8 {
        // Fallback for PNG/WebP/HEIF uploads via kamadak-exif container reader.
        let mut cursor = Cursor::new(data);
        if let Ok(exif) = exif::Reader::new().read_from_container(&mut cursor) {
            populate_meta_from_exif(&exif, &mut meta);
        }
        if meta.capture_date.is_none()
            && let Some(dt) = &meta.capture_datetime
            && dt.len() >= 10
        {
            meta.capture_date = Some(dt[..10].to_owned());
        }
        return meta;
    }

    let mut i = 2usize;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            break;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        // Start of Scan or End of Image -> stop scanning metadata headers.
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // Standalone markers without length
        if matches!(marker, 0xD0..=0xD8 | 0x01) {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 {
            break;
        }
        if i + seg_len > data.len() {
            // Even if an APP1 XMP packet straddles the 128 KiB Range cutoff, its leading
            // bytes still contain `crs:RawFileName` / `xmp:CreateDate` — parse the prefix!
            if marker == 0xE1
                && let Some(tail) = data.get(i + 2..)
                && let Some(xmp_prefix) = tail.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0")
            {
                let xmp_str = String::from_utf8_lossy(xmp_prefix);
                parse_xmp_into(&xmp_str, &mut meta);
            }
            break;
        }
        let seg = &data[i + 2..i + seg_len];
        if marker == 0xE1 {
            if seg.starts_with(b"Exif\0\0") {
                parse_exif_tiff_into(&seg[6..], &mut meta);
            } else if let Some(xmp_bytes) = seg.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0")
                && let Ok(xmp_str) = std::str::from_utf8(xmp_bytes)
            {
                parse_xmp_into(xmp_str, &mut meta);
            }
        }
        i += seg_len;
    }

    if meta.capture_date.is_none()
        && let Some(dt) = &meta.capture_datetime
        && dt.len() >= 10
    {
        meta.capture_date = Some(dt[..10].to_owned());
    }

    meta
}

fn parse_exif_tiff_into(tiff_bytes: &[u8], meta: &mut ExposureImageMeta) {
    let Ok(exif) = exif::Reader::new().read_raw(tiff_bytes.to_vec()) else {
        return;
    };
    populate_meta_from_exif(&exif, meta);
}

fn populate_meta_from_exif(exif: &exif::Exif, meta: &mut ExposureImageMeta) {
    if let Some(field) = exif
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .or_else(|| exif.get_field(exif::Tag::DateTimeDigitized, exif::In::PRIMARY))
    {
        let raw = field.display_value().to_string();
        if let Some(norm) = normalize_exif_datetime(&raw) {
            meta.capture_datetime = Some(norm);
        }
    }

    if let Some(field) = exif.get_field(exif::Tag::Model, exif::In::PRIMARY) {
        let s = clean_exif_string(&field.display_value().to_string());
        if !s.is_empty() {
            meta.camera_model = Some(s);
        }
    }
    if let Some(field) = exif.get_field(exif::Tag::LensModel, exif::In::PRIMARY) {
        let s = clean_exif_string(&field.display_value().to_string());
        if !s.is_empty() {
            meta.lens_model = Some(s);
        }
    }
    if let Some(field) = exif.get_field(exif::Tag::FocalLength, exif::In::PRIMARY)
        && let exif::Value::Rational(ref r) = field.value
        && let Some(first) = r.first()
        && first.denom != 0
    {
        meta.focal_length_mm = Some(first.to_f64());
    }
    if let Some(field) = exif.get_field(exif::Tag::FNumber, exif::In::PRIMARY)
        && let exif::Value::Rational(ref r) = field.value
        && let Some(first) = r.first()
        && first.denom != 0
    {
        meta.aperture = Some(first.to_f64());
    }
    if let Some(field) = exif.get_field(exif::Tag::ExposureTime, exif::In::PRIMARY)
        && let exif::Value::Rational(ref r) = field.value
        && let Some(first) = r.first()
        && first.denom != 0
    {
        meta.exposure_seconds = Some(first.to_f64());
    }
    if let Some(field) = exif.get_field(exif::Tag::PhotographicSensitivity, exif::In::PRIMARY)
        && let Some(v) = field.value.get_uint(0)
    {
        meta.iso = Some(v);
    }

    if let (Some(lat), Some(lon)) = (
        parse_exif_gps(exif, exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef),
        parse_exif_gps(exif, exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef),
    ) {
        meta.gps_lat = Some(lat);
        meta.gps_lon = Some(lon);
    }
}

fn parse_exif_gps(exif: &exif::Exif, coord_tag: exif::Tag, ref_tag: exif::Tag) -> Option<f64> {
    let field = exif.get_field(coord_tag, exif::In::PRIMARY)?;
    let exif::Value::Rational(ref vals) = field.value else {
        return None;
    };
    if vals.len() < 3 || vals[0].denom == 0 || vals[1].denom == 0 || vals[2].denom == 0 {
        return None;
    }
    let mut deg = vals[0].to_f64() + vals[1].to_f64() / 60.0 + vals[2].to_f64() / 3600.0;
    if let Some(ref_field) = exif.get_field(ref_tag, exif::In::PRIMARY) {
        let r = clean_exif_string(&ref_field.display_value().to_string());
        if r.starts_with('S') || r.starts_with('W') {
            deg = -deg;
        }
    }
    if deg.is_finite() { Some(deg) } else { None }
}

fn parse_xmp_into(xmp: &str, meta: &mut ExposureImageMeta) {
    if meta.preserved_file_name.is_none() {
        meta.preserved_file_name = extract_xmp_attr(xmp, "crs:RawFileName")
            .or_else(|| extract_xmp_attr(xmp, "xmpMM:PreservedFileName"))
            .filter(|s| !s.trim().is_empty());
    }
    if meta.original_document_id.is_none() {
        meta.original_document_id =
            extract_xmp_attr(xmp, "xmpMM:OriginalDocumentID").filter(|s| !s.trim().is_empty());
    }
    if meta.capture_datetime.is_none()
        && let Some(raw_dt) = extract_xmp_attr(xmp, "xmp:CreateDate")
            .or_else(|| extract_xmp_attr(xmp, "photoshop:DateCreated"))
        && let Some(norm) = normalize_iso_datetime(&raw_dt)
    {
        meta.capture_datetime = Some(norm);
    }
}

fn extract_xmp_attr(xmp: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    if let Some(pos) = xmp.find(&needle) {
        let rest = &xmp[pos + needle.len()..];
        let end = rest.find('"')?;
        return Some(decode_html_entities(&rest[..end]));
    }
    // Also check element form: `<crs:RawFileName>...</crs:RawFileName>`
    let open = format!("<{attr}>");
    let close = format!("</{attr}>");
    if let Some(pos) = xmp.find(&open) {
        let rest = &xmp[pos + open.len()..];
        let end = rest.find(&close)?;
        return Some(decode_html_entities(rest[..end].trim()));
    }
    None
}

fn clean_exif_string(s: &str) -> String {
    s.trim().trim_matches('"').trim().to_owned()
}

/// Normalizes EXIF `"2025-08-16 16:58:05"` or `"2025:08:16 16:58:05"` to `"YYYY-MM-DD HH:MM:SS"`.
pub fn normalize_exif_datetime(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches('"').trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    let date_part = format!(
        "{}-{}-{}",
        std::str::from_utf8(&bytes[0..4]).ok()?,
        std::str::from_utf8(&bytes[5..7]).ok()?,
        std::str::from_utf8(&bytes[8..10]).ok()?,
    );
    let time_part = std::str::from_utf8(&bytes[11..19]).ok()?;
    let combined = format!("{date_part} {time_part}");
    NaiveDateTime::parse_from_str(&combined, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|_| combined)
}

fn normalize_iso_datetime(raw: &str) -> Option<String> {
    let bytes = raw.trim().as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let date_part = std::str::from_utf8(&bytes[0..10]).ok()?;
    let time_part = std::str::from_utf8(&bytes[11..19]).ok()?;
    let candidate = format!("{date_part} {time_part}");
    NaiveDateTime::parse_from_str(&candidate, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|_| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn extracts_balanced_js_json_vars_with_nested_strings() {
        let html = r#"<script>
            var postSeed = {"id": 42, "title": "A } B [ C"},
                photoGroups = [{"id": 1, "title": "Day 1"}],
                photos = {"1": [{"id": 99}]};
        </script>"#;
        assert_eq!(
            extract_js_var_json(html, "postSeed"),
            Some(r#"{"id": 42, "title": "A } B [ C"}"#)
        );
        assert_eq!(
            extract_js_var_json(html, "photoGroups"),
            Some(r#"[{"id": 1, "title": "Day 1"}]"#)
        );
        assert_eq!(
            extract_js_var_json(html, "photos"),
            Some(r#"{"1": [{"id": 99}]}"#)
        );
    }

    #[test]
    fn parses_xmp_attributes_for_raw_filename_and_date() {
        let xmp = r#"<rdf:Description xmp:CreateDate="2025-08-16T16:58:05.045-04:00" crs:RawFileName="IMG_2707.HEIC" xmpMM:OriginalDocumentID="ABC123"/>"#;
        let mut meta = ExposureImageMeta::default();
        parse_xmp_into(xmp, &mut meta);
        assert_eq!(meta.preserved_file_name.as_deref(), Some("IMG_2707.HEIC"));
        assert_eq!(meta.original_document_id.as_deref(), Some("ABC123"));
        assert_eq!(
            meta.capture_datetime.as_deref(),
            Some("2025-08-16 16:58:05")
        );
    }

    #[test]
    fn guards_against_path_traversal_bad_urls_and_multibyte_iso_dates() {
        let key = safe_cache_key("../../etc/passwd");
        assert!(!key.contains('/') && !key.contains(".."));
        assert!(validate_http_url("https://vigoo.exposure.co/story").is_ok());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("-K/etc/passwd").is_err());
        // Must not panic on multi-byte UTF-8 dates at byte index 10.
        assert_eq!(normalize_iso_datetime("2025年08月16日 16:58:05"), None);
        assert_eq!(normalize_iso_datetime("éééééééééééééééééééé"), None);
    }
}
