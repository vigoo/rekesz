//! First-class Photo Stories domain model, authoring helpers, and local static
//! site generation.

pub mod assets;
pub mod draft;
pub mod generator;
pub mod layout;
pub mod markdown;
pub mod media;
pub mod preview_server;
pub mod raw_export;
pub mod routing;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Current serialized schema version of [`StoryDocument`].
pub const STORY_DOCUMENT_VERSION: u32 = 1;

/// Maximum allowed length of a story slug.
pub const MAX_SLUG_LEN: usize = 120;

/// Reserved top-level slugs that collide with static site routes.
pub const RESERVED_SLUGS: &[&str] = &["assets", "map", "feed", "search", "index", "media"];

/// Windows reserved device stems (case-insensitive) that cannot be used as
/// directory or file names across platforms.
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Generates a unique 32-character lowercase hex identifier suitable for
/// story UUIDs and block IDs without requiring an external crate.
pub fn new_stable_id() -> String {
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rekesz-story-id-v1");
    hasher.update(&now_ns.to_le_bytes());
    hasher.update(&seq.to_le_bytes());
    hasher.update(&pid.to_le_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest.as_bytes()[..16])
}

/// Validates that a block ID is a safe single lowercase/alphanumeric ASCII
/// segment (never `"cover"`, no traversal, no Windows reserved names).
pub fn validate_block_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || id == "cover"
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        || is_windows_reserved_name(id)
    {
        bail!("invalid story block id: {id:?}");
    }
    Ok(())
}

/// Validates that an identifier used as a subdirectory under
/// `<catalog_dir>/stories/<uuid>/` is a safe single lowercase ASCII segment
/// (preventing case-insensitive filesystem collisions and Windows reserved names).
pub fn validate_story_uuid(uuid: &str) -> Result<()> {
    if uuid.is_empty()
        || uuid.len() > 64
        || !uuid
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        || is_windows_reserved_name(uuid)
    {
        bail!("invalid story uuid: {uuid:?}");
    }
    Ok(())
}

/// Validates that a relative attachment path stays strictly within the story's
/// own attachment directory across Linux, macOS, and Windows.
pub fn validate_story_relative_path(relative: &str) -> Result<()> {
    if relative.is_empty()
        || relative.contains('\\')
        || relative.contains('\0')
        || relative.starts_with('/')
        || relative.ends_with('/')
    {
        bail!("invalid story attachment path: {relative:?}");
    }
    let mut segment_count = 0usize;
    for segment in relative.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains(':')
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || segment
                .chars()
                .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
            || is_windows_reserved_name(segment)
        {
            bail!("story attachment path contains disallowed segment {segment:?}: {relative:?}");
        }
        segment_count += 1;
    }
    if segment_count == 0 {
        bail!("story attachment path is empty: {relative:?}");
    }
    Ok(())
}

/// Returns `<catalog_dir>/stories/<uuid>` (honoring `REKESZ_CATALOG_DIR`) after
/// validating `story_uuid`.
pub fn story_attachments_dir(library_root: &Path, story_uuid: &str) -> Result<PathBuf> {
    validate_story_uuid(story_uuid)?;
    Ok(crate::catalog::catalog_dir(library_root)
        .join("stories")
        .join(story_uuid))
}

/// Resolves an existing file inside `attachments_dir` while rejecting path
/// traversal, symlinks in any intermediate or final component, and any escape
/// outside the canonicalized `attachments_dir`.
pub fn resolve_safe_story_attachment(
    attachments_dir: &Path,
    relative_path: &str,
) -> Result<PathBuf> {
    validate_story_relative_path(relative_path)?;
    let mut cur = attachments_dir.to_path_buf();
    for component in Path::new(relative_path).components() {
        cur.push(component);
        let meta = std::fs::symlink_metadata(&cur)
            .with_context(|| format!("missing story attachment {relative_path:?}"))?;
        if meta.file_type().is_symlink() {
            bail!("refusing symlink in story attachment path {relative_path:?}");
        }
    }
    let canon_dir = std::fs::canonicalize(attachments_dir).with_context(|| {
        format!(
            "missing story attachments dir {}",
            attachments_dir.display()
        )
    })?;
    let canon_target = std::fs::canonicalize(&cur)
        .with_context(|| format!("missing story attachment {relative_path:?}"))?;
    if !canon_target.starts_with(&canon_dir) {
        bail!("story attachment path escapes attachments dir: {relative_path:?}");
    }
    if !canon_target.is_file() {
        bail!("story attachment is not a regular file: {relative_path:?}");
    }
    Ok(canon_target)
}

fn truncate_slug(slug: &str, max_len: usize) -> String {
    let mut s: String = slug.chars().take(max_len).collect();
    while s.ends_with('-') {
        s.pop();
    }
    if s.is_empty() { "story".to_owned() } else { s }
}

/// Converts an arbitrary title (including NFC and NFD Hungarian and European
/// diacritics) into a valid lowercase ASCII URL slug of at most [`MAX_SLUG_LEN`] chars.
pub fn slugify_title(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(MAX_SLUG_LEN));
    let mut prev_dash = true;
    for ch in input.chars() {
        if is_combining_mark(ch) {
            continue;
        }
        let mapped: Option<&str> = match ch {
            'a'..='z' | '0'..='9' => {
                out.push(ch);
                prev_dash = false;
                continue;
            }
            'A'..='Z' => {
                out.push(ch.to_ascii_lowercase());
                prev_dash = false;
                continue;
            }
            'á' | 'Á' | 'à' | 'À' | 'â' | 'Â' | 'ä' | 'Ä' | 'ã' | 'Ã' | 'å' | 'Å' => {
                Some("a")
            }
            'é' | 'É' | 'è' | 'È' | 'ê' | 'Ê' | 'ë' | 'Ë' => Some("e"),
            'í' | 'Í' | 'ì' | 'Ì' | 'î' | 'Î' | 'ï' | 'Ï' => Some("i"),
            'ó' | 'Ó' | 'ò' | 'Ò' | 'ô' | 'Ô' | 'ö' | 'Ö' | 'ő' | 'Ő' | 'õ' | 'Õ' | 'ø' | 'Ø' => {
                Some("o")
            }
            'ú' | 'Ú' | 'ù' | 'Ù' | 'û' | 'Û' | 'ü' | 'Ü' | 'ű' | 'Ű' => Some("u"),
            'ç' | 'Ç' | 'č' | 'Č' | 'ć' | 'Ć' => Some("c"),
            'ñ' | 'Ñ' | 'ń' | 'Ń' => Some("n"),
            'š' | 'Š' | 'ś' | 'Ś' => Some("s"),
            'ž' | 'Ž' | 'ź' | 'Ź' | 'ż' | 'Ż' => Some("z"),
            'ý' | 'Ý' | 'ÿ' | 'Ÿ' => Some("y"),
            'ß' => Some("ss"),
            'æ' | 'Æ' => Some("ae"),
            'œ' | 'Œ' => Some("oe"),
            'ł' | 'Ł' => Some("l"),
            'đ' | 'Đ' | 'ď' | 'Ď' => Some("d"),
            'ř' | 'Ř' => Some("r"),
            'ť' | 'Ť' => Some("t"),
            _ => None,
        };
        if let Some(ascii) = mapped {
            out.push_str(ascii);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let out = truncate_slug(&out, MAX_SLUG_LEN);
    if RESERVED_SLUGS.contains(&out.as_str()) || is_windows_reserved_name(&out) {
        format!("{out}-story")
    } else {
        out
    }
}

/// Validates a user-chosen story slug.
pub fn validate_slug(slug: &str) -> Result<()> {
    if slug.is_empty() || slug.len() > MAX_SLUG_LEN {
        bail!("story slug must be between 1 and {MAX_SLUG_LEN} characters");
    }
    if slug.starts_with('-') || slug.ends_with('-') || slug.contains("--") {
        bail!("story slug cannot start/end with '-' or contain '--': {slug:?}");
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        bail!("story slug must contain only lowercase ASCII letters, digits, and '-': {slug:?}");
    }
    if RESERVED_SLUGS.contains(&slug) || is_windows_reserved_name(slug) {
        bail!("story slug {slug:?} is reserved");
    }
    Ok(())
}

/// Picks a valid unique slug (`<= MAX_SLUG_LEN`) derived from `desired` that
/// does not appear in `taken`.
pub fn unique_slug(desired: &str, taken: &HashSet<String>) -> String {
    let base = slugify_title(desired);
    if !taken.contains(&base) {
        return base;
    }
    for n in 2..=10_000 {
        let suffix = format!("-{n}");
        let prefix = truncate_slug(&base, MAX_SLUG_LEN - suffix.len());
        let candidate = format!("{prefix}{suffix}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    let suffix = format!("-{}", &new_stable_id()[..8]);
    let prefix = truncate_slug(&base, MAX_SLUG_LEN - suffix.len());
    format!("{prefix}{suffix}")
}

fn validate_http_url(label: &str, url: &str, allow_mailto: bool) -> Result<()> {
    if url.is_empty() || url != url.trim() {
        bail!("{label} URL cannot be empty or have leading/trailing whitespace: {url:?}");
    }
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
    {
        bail!("{label} URL contains disallowed characters: {url:?}");
    }
    if allow_mailto && let Some(rest) = url.strip_prefix("mailto:") {
        if rest.is_empty() || !rest.contains('@') {
            bail!("{label} mailto URL is missing an email address: {url:?}");
        }
        return Ok(());
    }
    let parsed = reqwest::Url::parse(url)
        .with_context(|| format!("{label} URL is not a valid URL: {url:?}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("{label} URL must start with http:// or https://: {url:?}");
    }
    if parsed.host_str().is_none() {
        bail!("{label} URL is missing a host: {url:?}");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("{label} URL must not include embedded credentials: {url:?}");
    }
    if parsed.fragment().is_some() {
        bail!("{label} URL must not include a #fragment: {url:?}");
    }
    Ok(())
}

fn validate_endpoint_url(label: &str, url: &str, allow_query: bool) -> Result<()> {
    validate_http_url(label, url, false)?;
    let parsed = reqwest::Url::parse(url)?;
    if !allow_query && parsed.query().is_some() {
        bail!("{label} must not include a ?query string: {url:?}");
    }
    if parsed.scheme() == "http" {
        let is_loopback = matches!(
            parsed.host_str(),
            Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
        );
        if !is_loopback {
            bail!("{label} must use https:// (plain http:// is only allowed for localhost)");
        }
    }
    Ok(())
}

fn validate_lat_lon_pair(label: &str, lat: Option<f64>, lon: Option<f64>) -> Result<()> {
    match (lat, lon) {
        (None, None) => Ok(()),
        (Some(lat), Some(lon)) => {
            if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
                bail!("invalid {label} latitude: {lat}");
            }
            if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
                bail!("invalid {label} longitude: {lon}");
            }
            Ok(())
        }
        _ => bail!("{label} latitude and longitude must both be set or both be omitted"),
    }
}

pub fn validate_published_at(value: &str) -> Result<()> {
    if value.len() == 10 {
        chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map_err(|_| anyhow::anyhow!("invalid published_at calendar date: {value:?}"))?;
        return Ok(());
    }
    if chrono::DateTime::parse_from_rfc3339(value).is_ok()
        || chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S").is_ok()
        || chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S").is_ok()
    {
        return Ok(());
    }
    bail!("invalid published_at date/timestamp (expected YYYY-MM-DD or RFC-3339): {value:?}")
}

/// Header-first image dimension reader that avoids invoking full RAW/HEIF
/// decoders (`AGENTS.md` §4). Delegates to [`crate::metadata::read_header_dimensions_fast`].
pub fn read_header_dimensions(path: &Path) -> Option<(u32, u32)> {
    crate::metadata::read_header_dimensions_fast(path)
}

/// Parses a YouTube or Vimeo URL (or `youtube:<id>` / `vimeo:<id>` shorthand)
/// into `(ExternalVideoProvider, video_id, canonical_https_url)`.
pub fn parse_external_video_url(raw: &str) -> Result<(ExternalVideoProvider, String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("enter a YouTube or Vimeo URL");
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
    {
        bail!("video URL contains disallowed characters");
    }
    if let Some(id) = trimmed.strip_prefix("youtube:") {
        let id = id.trim();
        validate_external_video_id(ExternalVideoProvider::YouTube, id)?;
        return Ok((
            ExternalVideoProvider::YouTube,
            id.to_owned(),
            format!("https://www.youtube.com/watch?v={id}"),
        ));
    }
    if let Some(id) = trimmed.strip_prefix("vimeo:") {
        let id = id.trim();
        validate_external_video_id(ExternalVideoProvider::Vimeo, id)?;
        return Ok((
            ExternalVideoProvider::Vimeo,
            id.to_owned(),
            format!("https://vimeo.com/{id}"),
        ));
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| anyhow::anyhow!("video URL must start with https:// or http://"))?;
    let (host_port, rest) = without_scheme
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("video URL is missing a path"))?;
    if host_port.contains('@') {
        bail!("video URL cannot contain userinfo");
    }
    let host = match host_port.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                bail!("invalid port in video URL");
            }
            h.to_ascii_lowercase()
        }
        None => host_port.to_ascii_lowercase(),
    };
    let (path, query) = rest
        .split_once('?')
        .map_or((rest, ""), |(p, q)| (p, q.split('#').next().unwrap_or("")));
    let path = path.split('#').next().unwrap_or(path).trim_matches('/');

    if matches!(host.as_str(), "youtu.be" | "www.youtu.be") {
        let id = path.split('/').next().unwrap_or("");
        validate_external_video_id(ExternalVideoProvider::YouTube, id)?;
        return Ok((
            ExternalVideoProvider::YouTube,
            id.to_owned(),
            format!("https://www.youtube.com/watch?v={id}"),
        ));
    }
    if matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "youtube-nocookie.com"
            | "www.youtube-nocookie.com"
    ) {
        let id = if path == "watch" {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("v="))
                .unwrap_or("")
        } else if let Some(rest_id) = path
            .strip_prefix("embed/")
            .or_else(|| path.strip_prefix("shorts/"))
            .or_else(|| path.strip_prefix("live/"))
        {
            rest_id.split('/').next().unwrap_or("")
        } else {
            ""
        };
        validate_external_video_id(ExternalVideoProvider::YouTube, id)?;
        return Ok((
            ExternalVideoProvider::YouTube,
            id.to_owned(),
            format!("https://www.youtube.com/watch?v={id}"),
        ));
    }
    if matches!(
        host.as_str(),
        "vimeo.com" | "www.vimeo.com" | "player.vimeo.com"
    ) {
        let id = path
            .strip_prefix("video/")
            .unwrap_or(path)
            .split('/')
            .find(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or("");
        validate_external_video_id(ExternalVideoProvider::Vimeo, id)?;
        return Ok((
            ExternalVideoProvider::Vimeo,
            id.to_owned(),
            format!("https://vimeo.com/{id}"),
        ));
    }
    bail!("unsupported video host (supported: YouTube and Vimeo)")
}

fn validate_external_video_id(provider: ExternalVideoProvider, id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 64 {
        bail!("invalid video ID");
    }
    match provider {
        ExternalVideoProvider::YouTube => {
            if !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                bail!("invalid YouTube video ID");
            }
        }
        ExternalVideoProvider::Vimeo => {
            if !id.bytes().all(|b| b.is_ascii_digit()) {
                bail!("invalid Vimeo video ID");
            }
        }
    }
    Ok(())
}

/// Visual theme for rendered story pages.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoryTheme {
    #[default]
    Dark,
    Light,
}

impl StoryTheme {
    pub const ALL: [Self; 2] = [Self::Dark, Self::Light];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }
}

/// Publication lifecycle state of a story.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoryStatus {
    #[default]
    Draft,
    Published,
}

impl StoryStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Published => "published",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Draft => "Draft",
            Self::Published => "Published",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "draft" => Some(Self::Draft),
            "published" => Some(Self::Published),
            _ => None,
        }
    }
}

/// Web image output format strategy (pure-Rust, permissive licenses).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoryImageFormat {
    /// Universal JPEG variants (`srcset`), fast encoding.
    #[default]
    Jpeg,
    /// `<picture>` emitting AVIF (`ravif`) + JPEG fallback.
    JpegAndAvif,
}

impl StoryImageFormat {
    pub const ALL: [Self; 2] = [Self::Jpeg, Self::JpegAndAvif];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG (fast)",
            Self::JpegAndAvif => "AVIF + JPEG fallback",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StoryImageSettings {
    #[serde(default)]
    pub format: StoryImageFormat,
    #[serde(default = "default_responsive_widths")]
    pub responsive_widths: Vec<u32>,
    #[serde(default = "default_lightbox_width")]
    pub lightbox_width: u32,
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
    #[serde(default = "default_avif_quality")]
    pub avif_quality: u8,
}

fn default_responsive_widths() -> Vec<u32> {
    vec![800, 1600]
}

fn default_lightbox_width() -> u32 {
    2400
}

fn default_jpeg_quality() -> u8 {
    86
}

fn default_avif_quality() -> u8 {
    68
}

impl Default for StoryImageSettings {
    fn default() -> Self {
        Self {
            format: StoryImageFormat::default(),
            responsive_widths: default_responsive_widths(),
            lightbox_width: default_lightbox_width(),
            jpeg_quality: default_jpeg_quality(),
            avif_quality: default_avif_quality(),
        }
    }
}

impl StoryImageSettings {
    pub fn validate(&self) -> Result<()> {
        if !(1..=100).contains(&self.jpeg_quality) {
            bail!(
                "jpeg_quality must be in 1..=100 (got {})",
                self.jpeg_quality
            );
        }
        if !(1..=100).contains(&self.avif_quality) {
            bail!(
                "avif_quality must be in 1..=100 (got {})",
                self.avif_quality
            );
        }
        if self.responsive_widths.is_empty() {
            bail!("responsive_widths cannot be empty");
        }
        for &w in &self.responsive_widths {
            if !(100..=16_384).contains(&w) {
                bail!("responsive image width {w} out of allowed range 100..=16384");
            }
        }
        if !(200..=16_384).contains(&self.lightbox_width) {
            bail!(
                "lightbox_width {} out of allowed range 200..=16384",
                self.lightbox_width
            );
        }
        Ok(())
    }
}

/// Configurable provider for authoring-time geocoding & road routing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingProviderKind {
    /// Politely throttled public OSM services (Photon + Valhalla/OSRM demo) for
    /// low-volume personal authoring, cached permanently in story GeoJSON.
    #[default]
    PublicOsm,
    /// OpenRouteService API (requires free personal API key).
    OpenRouteService,
    /// Stadia Maps Valhalla API (requires API key).
    StadiaValhalla,
    /// GraphHopper Directions API (requires API key).
    GraphHopper,
    /// Self-hosted or custom Valhalla endpoint URL.
    CustomValhalla,
    /// Self-hosted or custom OSRM endpoint URL.
    CustomOsrm,
}

impl RoutingProviderKind {
    pub const ALL: [Self; 6] = [
        Self::PublicOsm,
        Self::OpenRouteService,
        Self::StadiaValhalla,
        Self::GraphHopper,
        Self::CustomValhalla,
        Self::CustomOsrm,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::PublicOsm => "Public OSM (OSRM + Photon)",
            Self::OpenRouteService => "OpenRouteService",
            Self::StadiaValhalla => "Stadia Maps (Valhalla)",
            Self::GraphHopper => "GraphHopper",
            Self::CustomValhalla => "Custom Valhalla",
            Self::CustomOsrm => "Custom OSRM",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoutingSettings {
    #[serde(default)]
    pub provider: RoutingProviderKind,
    #[serde(default)]
    pub endpoint_override: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub geocoder_endpoint_override: Option<String>,
}

impl RoutingSettings {
    pub fn validate(&self) -> Result<()> {
        if let Some(url) = &self.endpoint_override
            && !url.trim().is_empty()
        {
            validate_endpoint_url("routing endpoint_override", url.trim(), false)?;
        }
        if let Some(url) = &self.geocoder_endpoint_override
            && !url.trim().is_empty()
        {
            validate_endpoint_url("geocoder_endpoint_override", url.trim(), true)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SocialLink {
    pub label: String,
    pub url: String,
}

/// Site-wide configuration stored once per library catalog.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SiteConfig {
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub default_theme: StoryTheme,
    #[serde(default)]
    pub output_dir: Option<PathBuf>,
    #[serde(default)]
    pub image_settings: StoryImageSettings,
    #[serde(default)]
    pub routing_settings: RoutingSettings,
    #[serde(default)]
    pub social_links: Vec<SocialLink>,
}

impl Default for SiteConfig {
    fn default() -> Self {
        Self {
            title: "Photo Stories".to_owned(),
            author: String::new(),
            base_url: String::new(),
            default_theme: StoryTheme::Dark,
            output_dir: None,
            image_settings: StoryImageSettings::default(),
            routing_settings: RoutingSettings::default(),
            social_links: Vec::new(),
        }
    }
}

impl SiteConfig {
    pub fn validate(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            bail!("site title cannot be empty");
        }
        if !self.base_url.is_empty() {
            validate_http_url("site base_url", &self.base_url, false)?;
        }
        if let Some(dir) = &self.output_dir
            && dir.as_os_str().is_empty()
        {
            bail!("site output_dir cannot be empty");
        }
        self.image_settings.validate()?;
        self.routing_settings.validate()?;
        for link in &self.social_links {
            if link.label.trim().is_empty() {
                bail!("social link label cannot be empty");
            }
            validate_http_url("social link", &link.url, true)?;
        }
        Ok(())
    }
}

/// Reference to a photo or video inside a story.
///
/// Prepared for future library-wide video indexing: when Rekesz indexes videos
/// into `assets`, video blocks can reference `LibraryAsset { asset_id }` with
/// zero schema migration.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StoryMediaRef {
    /// Move/rename-stable reference to `assets.id` in `catalog.sqlite3`.
    LibraryAsset { asset_id: i64 },
    /// Story-local attachment under `<catalog_dir>/stories/<uuid>/<relative_path>`.
    StoryFile { relative_path: String },
}

/// Presentation layout for a [`StoryBlock::PhotoGroup`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoGroupLayout {
    /// Aspect-preserving justified multi-photo rows (`~1054px` max-width).
    #[default]
    Justified,
    /// Edge-to-edge `100vw` single photo / panorama.
    FullBleed,
    /// Narrow (`~700px`) inset column aligned to the left edge of the photo grid.
    InsetLeft,
    /// Narrow (`~700px`) inset column centered with the prose column.
    InsetCenter,
    /// Narrow (`~700px`) inset column aligned to the right edge of the photo grid.
    InsetRight,
}

impl PhotoGroupLayout {
    pub const ALL: [Self; 5] = [
        Self::Justified,
        Self::FullBleed,
        Self::InsetCenter,
        Self::InsetLeft,
        Self::InsetRight,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Justified => "Justified grid",
            Self::FullBleed => "Full bleed",
            Self::InsetCenter => "Inset (center)",
            Self::InsetLeft => "Inset (left)",
            Self::InsetRight => "Inset (right)",
        }
    }

    /// Compact name for toolbar trigger buttons and visual picker tiles.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Justified => "Justified",
            Self::FullBleed => "Full Bleed",
            Self::InsetCenter => "Inset Center",
            Self::InsetLeft => "Inset Left",
            Self::InsetRight => "Inset Right",
        }
    }

    /// Short description shown in the visual layout picker footer.
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Justified => "Multi-photo rows filling the 1054px grid column",
            Self::FullBleed => "Edge-to-edge full viewport width (one photo per row)",
            Self::InsetCenter => "700px centered inset matching the story prose column",
            Self::InsetLeft => "700px inset anchored to the left edge of the grid",
            Self::InsetRight => "700px inset anchored to the right edge of the grid",
        }
    }
}

/// One photo entry inside a [`StoryBlock::PhotoGroup`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PhotoGroupItem {
    pub media: StoryMediaRef,
    /// Forces this photo onto its own 1-up full-width row within a justified
    /// group, reflowing neighboring photos around it.
    #[serde(default)]
    pub full_row: bool,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub alt: Option<String>,
}

/// Transport mode used when computing a road route between map destinations.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteProfile {
    #[default]
    Driving,
    Cycling,
    Walking,
}

impl RouteProfile {
    pub const ALL: [Self; 3] = [Self::Driving, Self::Cycling, Self::Walking];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Driving => "Driving / Motorcycle",
            Self::Cycling => "Cycling",
            Self::Walking => "Walking",
        }
    }
}

/// A named stop or pin on a story map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapStop {
    pub label: String,
    #[serde(default)]
    pub lat: Option<f64>,
    #[serde(default)]
    pub lon: Option<f64>,
}

impl MapStop {
    pub fn validate(&self) -> Result<()> {
        validate_lat_lon_pair("map stop", self.lat, self.lon)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapBounds {
    pub min_lat: f64,
    pub min_lon: f64,
    pub max_lat: f64,
    pub max_lon: f64,
}

impl MapBounds {
    pub fn validate(&self) -> Result<()> {
        validate_lat_lon_pair("map bounds min", Some(self.min_lat), Some(self.min_lon))?;
        validate_lat_lon_pair("map bounds max", Some(self.max_lat), Some(self.max_lon))?;
        if self.min_lat > self.max_lat || self.min_lon > self.max_lon {
            bail!("map bounds min cannot exceed max");
        }
        Ok(())
    }
}

impl From<StoryTheme> for crate::map::MapTheme {
    fn from(theme: StoryTheme) -> Self {
        match theme {
            StoryTheme::Dark => Self::Dark,
            StoryTheme::Light => Self::Light,
        }
    }
}

/// Authoring-time computed route geometry cached locally so previews and
/// published static sites never call routing services.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedRoute {
    /// Relative path inside `<catalog_dir>/stories/<uuid>/`, e.g. `routes/<id>.geojson`.
    pub geojson_relative_path: String,
    pub distance_meters: f64,
    pub duration_seconds: f64,
    pub resolved_stops: Vec<MapStop>,
    pub computed_at: String,
    /// Visual theme used when rendering the cached `maps/<id>.jpg` snapshot.
    /// Legacy entries without this field default to [`StoryTheme::Dark`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_theme: Option<StoryTheme>,
}

impl CachedRoute {
    pub fn validate(&self) -> Result<()> {
        validate_story_relative_path(&self.geojson_relative_path)?;
        if !self.distance_meters.is_finite() || self.distance_meters < 0.0 {
            bail!(
                "invalid cached route distance_meters: {}",
                self.distance_meters
            );
        }
        if !self.duration_seconds.is_finite() || self.duration_seconds < 0.0 {
            bail!(
                "invalid cached route duration_seconds: {}",
                self.duration_seconds
            );
        }
        for stop in &self.resolved_stops {
            stop.validate()?;
        }
        Ok(())
    }
}

/// How a [`StoryBlock::Map`] defines its geography.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MapMode {
    /// Primary workflow: 2+ destinations connected by road transport.
    RoadRoute {
        stops: Vec<MapStop>,
        #[serde(default)]
        profile: RouteProfile,
    },
    /// Regional overview or pin map without directions.
    AreaPins {
        center_lat: f64,
        center_lon: f64,
        zoom: f64,
        #[serde(default)]
        pins: Vec<MapStop>,
    },
    /// Imported GPX track stored in the story attachments directory.
    GpxTrack {
        relative_path: String,
        #[serde(default)]
        label: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalVideoProvider {
    YouTube,
    Vimeo,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VideoSource {
    Local {
        media: StoryMediaRef,
        #[serde(default)]
        transcode_for_web: bool,
    },
    External {
        url: String,
        provider: ExternalVideoProvider,
        video_id: String,
    },
}

/// Ordered content blocks forming a story body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StoryBlock {
    Heading {
        id: String,
        text: String,
    },
    Text {
        id: String,
        markdown: String,
    },
    PhotoGroup {
        id: String,
        #[serde(default)]
        layout: PhotoGroupLayout,
        #[serde(default)]
        items: Vec<PhotoGroupItem>,
    },
    Map {
        id: String,
        #[serde(default)]
        title: Option<String>,
        mode: MapMode,
        #[serde(default)]
        cached_route: Option<CachedRoute>,
        #[serde(default)]
        bounds: Option<MapBounds>,
    },
    Video {
        id: String,
        source: VideoSource,
        #[serde(default)]
        aspect_ratio: Option<f32>,
        #[serde(default)]
        poster: Option<StoryMediaRef>,
        #[serde(default)]
        caption: Option<String>,
    },
}

impl StoryBlock {
    pub fn id(&self) -> &str {
        match self {
            Self::Heading { id, .. }
            | Self::Text { id, .. }
            | Self::PhotoGroup { id, .. }
            | Self::Map { id, .. }
            | Self::Video { id, .. } => id,
        }
    }

    pub fn new_heading(text: impl Into<String>) -> Self {
        Self::Heading {
            id: new_stable_id(),
            text: text.into(),
        }
    }

    pub fn new_text(markdown: impl Into<String>) -> Self {
        Self::Text {
            id: new_stable_id(),
            markdown: markdown.into(),
        }
    }

    pub fn new_photo_group(layout: PhotoGroupLayout, items: Vec<PhotoGroupItem>) -> Self {
        Self::PhotoGroup {
            id: new_stable_id(),
            layout,
            items,
        }
    }

    pub fn new_road_map(stops: Vec<MapStop>, profile: RouteProfile) -> Self {
        Self::Map {
            id: new_stable_id(),
            title: None,
            mode: MapMode::RoadRoute { stops, profile },
            cached_route: None,
            bounds: None,
        }
    }
}

/// Versioned envelope serialized into `stories.document_json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoryDocument {
    pub version: u32,
    pub blocks: Vec<StoryBlock>,
}

impl Default for StoryDocument {
    fn default() -> Self {
        Self {
            version: STORY_DOCUMENT_VERSION,
            blocks: Vec::new(),
        }
    }
}

/// Pinned library folder navigation shortcut for a story (not 1-to-1 ownership).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StorySource {
    /// Library-absolute directory path (matching `AlbumSelection` conventions).
    pub directory: PathBuf,
    /// Optional saved selection name within `directory` to pre-filter the picker.
    #[serde(default)]
    pub default_selection_name: Option<String>,
}

/// Lightweight story metadata for the Stories Index list/grid.
#[derive(Clone, Debug, PartialEq)]
pub struct StorySummary {
    pub id: i64,
    pub uuid: String,
    pub slug: String,
    pub title: String,
    pub subtitle: String,
    pub location_label: Option<String>,
    pub location_lat: Option<f64>,
    pub location_lon: Option<f64>,
    pub published_at: Option<String>,
    pub status: StoryStatus,
    pub theme: Option<StoryTheme>,
    pub cover_asset_id: Option<i64>,
    pub photo_count: usize,
    pub updated_at: String,
}

/// Full story record persisted in `catalog.sqlite3`.
#[derive(Clone, Debug, PartialEq)]
pub struct Story {
    pub id: Option<i64>,
    pub uuid: String,
    pub slug: String,
    pub title: String,
    pub subtitle: String,
    pub location_label: Option<String>,
    pub location_lat: Option<f64>,
    pub location_lon: Option<f64>,
    pub published_at: Option<String>,
    pub status: StoryStatus,
    pub theme: Option<StoryTheme>,
    pub cover_asset_id: Option<i64>,
    /// Darkening overlay opacity (`0.0..=1.0`) behind cover typography.
    pub cover_scrim: f32,
    pub blocks: Vec<StoryBlock>,
    pub sources: Vec<StorySource>,
    pub created_at: String,
    pub updated_at: String,
}

impl Story {
    pub fn new_draft(title: impl Into<String>) -> Self {
        let title = title.into();
        let slug = slugify_title(&title);
        Self {
            id: None,
            uuid: new_stable_id(),
            slug,
            title,
            subtitle: String::new(),
            location_label: None,
            location_lat: None,
            location_lon: None,
            published_at: None,
            status: StoryStatus::Draft,
            theme: None,
            cover_asset_id: None,
            cover_scrim: 0.35,
            blocks: Vec::new(),
            sources: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    /// Resolves the effective visual theme using the site default as fallback.
    pub fn effective_theme(&self, site: &SiteConfig) -> StoryTheme {
        self.theme.unwrap_or(site.default_theme)
    }

    /// Counts photos placed in `PhotoGroup` blocks.
    pub fn photo_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| match block {
                StoryBlock::PhotoGroup { items, .. } => items.len(),
                _ => 0,
            })
            .sum()
    }

    /// Collects every catalog `assets.id` reference in deterministic order
    /// `(asset_id, block_id, position)` for syncing `story_asset_refs`.
    pub fn referenced_asset_entries(&self) -> Vec<(i64, String, usize)> {
        let mut refs = Vec::new();
        if let Some(cover_id) = self.cover_asset_id {
            refs.push((cover_id, "cover".to_owned(), 0));
        }
        for block in &self.blocks {
            match block {
                StoryBlock::PhotoGroup { id, items, .. } => {
                    for (pos, item) in items.iter().enumerate() {
                        if let StoryMediaRef::LibraryAsset { asset_id } = item.media {
                            refs.push((asset_id, id.clone(), pos));
                        }
                    }
                }
                StoryBlock::Video {
                    id, source, poster, ..
                } => {
                    if let VideoSource::Local {
                        media: StoryMediaRef::LibraryAsset { asset_id },
                        ..
                    } = source
                    {
                        refs.push((*asset_id, id.clone(), 0));
                    }
                    if let Some(StoryMediaRef::LibraryAsset { asset_id }) = poster {
                        refs.push((*asset_id, id.clone(), 1));
                    }
                }
                StoryBlock::Heading { .. } | StoryBlock::Text { .. } | StoryBlock::Map { .. } => {}
            }
        }
        refs
    }

    /// Returns the set of all catalog `assets.id`s currently used in this story
    /// (including the cover photo).
    pub fn referenced_asset_id_set(&self) -> HashSet<i64> {
        self.referenced_asset_entries()
            .into_iter()
            .map(|(asset_id, _, _)| asset_id)
            .collect()
    }

    /// Validates story fields, floats, URLs, and attachment paths prior to persistence.
    pub fn validate(&self) -> Result<()> {
        validate_story_uuid(&self.uuid)?;
        validate_slug(&self.slug)?;
        if self.title.trim().is_empty() {
            bail!("story title cannot be empty");
        }
        if !self.cover_scrim.is_finite() || !(0.0..=1.0).contains(&self.cover_scrim) {
            bail!("cover_scrim must be in 0.0..=1.0");
        }
        validate_lat_lon_pair("story location", self.location_lat, self.location_lon)?;
        if let Some(published_at) = &self.published_at {
            validate_published_at(published_at)?;
        }
        let mut seen_block_ids = HashSet::new();
        for block in &self.blocks {
            let block_id = block.id();
            validate_block_id(block_id)?;
            if !seen_block_ids.insert(block_id) {
                bail!("story contains duplicate block id: {block_id:?}");
            }
            match block {
                StoryBlock::PhotoGroup { items, .. } => {
                    for item in items {
                        if let StoryMediaRef::StoryFile { relative_path } = &item.media {
                            validate_story_relative_path(relative_path)?;
                        }
                    }
                }
                StoryBlock::Map {
                    mode,
                    cached_route,
                    bounds,
                    ..
                } => {
                    match mode {
                        MapMode::RoadRoute { stops, .. } => {
                            for stop in stops {
                                stop.validate()?;
                            }
                        }
                        MapMode::AreaPins {
                            center_lat,
                            center_lon,
                            zoom,
                            pins,
                        } => {
                            validate_lat_lon_pair(
                                "map center",
                                Some(*center_lat),
                                Some(*center_lon),
                            )?;
                            if !zoom.is_finite() || !(0.0..=22.0).contains(zoom) {
                                bail!("invalid map zoom: {zoom}");
                            }
                            for pin in pins {
                                pin.validate()?;
                            }
                        }
                        MapMode::GpxTrack { relative_path, .. } => {
                            validate_story_relative_path(relative_path)?;
                        }
                    }
                    if let Some(route) = cached_route {
                        route.validate()?;
                    }
                    if let Some(bounds) = bounds {
                        bounds.validate()?;
                    }
                }
                StoryBlock::Video {
                    source,
                    aspect_ratio,
                    poster,
                    ..
                } => {
                    match source {
                        VideoSource::Local {
                            media: StoryMediaRef::StoryFile { relative_path },
                            ..
                        } => validate_story_relative_path(relative_path)?,
                        VideoSource::Local {
                            media: StoryMediaRef::LibraryAsset { .. },
                            ..
                        } => {}
                        VideoSource::External {
                            provider,
                            url,
                            video_id,
                        } => {
                            if !url.trim().is_empty() || !video_id.trim().is_empty() {
                                validate_http_url("external video", url, false)?;
                                validate_external_video_id(*provider, video_id)?;
                            }
                        }
                    }
                    if let Some(ratio) = aspect_ratio
                        && (!ratio.is_finite() || !(0.05..=20.0).contains(ratio))
                    {
                        bail!("invalid video aspect_ratio: {ratio}");
                    }
                    if let Some(StoryMediaRef::StoryFile { relative_path }) = poster {
                        validate_story_relative_path(relative_path)?;
                    }
                }
                StoryBlock::Heading { .. } | StoryBlock::Text { .. } => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn slugify_handles_hungarian_diacritics_nfd_length_and_reserved_names() {
        assert_eq!(slugify_title("Észak-Thaiföld"), "eszak-thaifold");
        assert_eq!(
            slugify_title("E\u{0301}szak-Thaifo\u{0308}ld"),
            "eszak-thaifold"
        );
        assert_eq!(slugify_title("Déli túra 2026!"), "deli-tura-2026");
        assert_eq!(
            slugify_title("Bosznia-Hercegovina és Montenegró"),
            "bosznia-hercegovina-es-montenegro"
        );
        assert_eq!(slugify_title("   "), "story");
        assert_eq!(slugify_title("map"), "map-story");
        assert_eq!(slugify_title("Assets"), "assets-story");
        assert_eq!(slugify_title("CON"), "con-story");
        assert!(validate_slug("nul").is_err());

        let long_slug = slugify_title(&"a".repeat(200));
        assert_eq!(long_slug.len(), MAX_SLUG_LEN);
        validate_slug(&long_slug).unwrap();
    }

    #[test]
    fn unique_slug_respects_max_length_on_collision() {
        let long_title = "a".repeat(200);
        let base = slugify_title(&long_title);
        let mut taken = HashSet::new();
        taken.insert(base);
        let next = unique_slug(&long_title, &taken);
        assert!(next.len() <= MAX_SLUG_LEN);
        validate_slug(&next).unwrap();
    }

    #[test]
    fn validate_rejects_unsafe_paths_uuids_nan_floats_and_xss_urls() {
        assert!(validate_story_relative_path("routes/day1.geojson").is_ok());
        assert!(validate_story_relative_path("../secret.txt").is_err());
        assert!(validate_story_relative_path("/etc/passwd").is_err());
        assert!(validate_story_relative_path("routes\\day1.geojson").is_err());
        assert!(validate_story_relative_path("routes/./day1.geojson").is_err());
        assert!(validate_story_relative_path("routes//day1.geojson").is_err());
        assert!(validate_story_relative_path("routes/").is_err());
        assert!(validate_story_relative_path("routes/a\0b.geojson").is_err());
        assert!(validate_story_relative_path("C:secret.txt").is_err());
        assert!(validate_story_relative_path("routes/CON.geojson").is_err());

        assert!(validate_story_uuid("Abc123").is_err());
        assert!(validate_story_uuid("con").is_err());
        assert!(validate_story_uuid(&new_stable_id()).is_ok());

        // NaN float in Map block must be rejected before serialization.
        let mut nan_story = Story::new_draft("Alpok");
        nan_story.blocks.push(StoryBlock::Map {
            id: new_stable_id(),
            title: None,
            mode: MapMode::AreaPins {
                center_lat: f64::NAN,
                center_lon: 15.0,
                zoom: 8.0,
                pins: vec![],
            },
            cached_route: None,
            bounds: None,
        });
        assert!(nan_story.validate().is_err());

        // Block id == "cover" sentinel rejected.
        let mut cover_collision = Story::new_draft("Alpok");
        cover_collision.blocks.push(StoryBlock::Heading {
            id: "cover".to_owned(),
            text: "Hi".to_owned(),
        });
        assert!(cover_collision.validate().is_err());

        // XSS URL in External video rejected.
        let mut xss_story = Story::new_draft("Alpok");
        xss_story.blocks.push(StoryBlock::Video {
            id: new_stable_id(),
            source: VideoSource::External {
                url: "javascript:alert(1)".to_owned(),
                provider: ExternalVideoProvider::YouTube,
                video_id: "dQw4w9WgXcQ".to_owned(),
            },
            aspect_ratio: Some(16.0 / 9.0),
            poster: None,
            caption: None,
        });
        assert!(xss_story.validate().is_err());

        // Unpaired lat/lon rejected.
        let mut half_coord = Story::new_draft("Alpok");
        half_coord.location_lat = Some(47.0);
        assert!(half_coord.validate().is_err());

        // Invalid SiteConfig rejected.
        let mut bad_site = SiteConfig::default();
        bad_site.image_settings.jpeg_quality = 0;
        assert!(bad_site.validate().is_err());
    }

    #[test]
    fn resolve_safe_story_attachment_rejects_symlinks_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let attach = dir.path().join("attach");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(attach.join("routes")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(attach.join("routes/ok.geojson"), b"{}").unwrap();
        std::fs::write(outside.join("secret.txt"), b"top-secret").unwrap();

        // Valid regular file succeeds.
        assert!(resolve_safe_story_attachment(&attach, "routes/ok.geojson").is_ok());
        // Directory rejected.
        assert!(resolve_safe_story_attachment(&attach, "routes").is_err());
        // Traversal rejected.
        assert!(resolve_safe_story_attachment(&attach, "../outside/secret.txt").is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(outside.join("secret.txt"), attach.join("routes/leaf.txt")).unwrap();
            symlink(&outside, attach.join("linked_dir")).unwrap();
            assert!(resolve_safe_story_attachment(&attach, "routes/leaf.txt").is_err());
            assert!(resolve_safe_story_attachment(&attach, "linked_dir/secret.txt").is_err());
        }
    }
}
