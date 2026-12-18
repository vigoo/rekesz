use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{BufReader, Read as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::scheduler::{ResourceBroker, ResourceKind, TaskPriority};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone as _};
use rayon::prelude::*;

const CACHE_VERSION: &str = "metadata-v4";
const MAX_XMP_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeoCoordinate {
    latitude: f64,
    longitude: f64,
}

impl GeoCoordinate {
    pub fn new(latitude: f64, longitude: f64) -> Option<Self> {
        (latitude.is_finite()
            && longitude.is_finite()
            && (-90.0..=90.0).contains(&latitude)
            && (-180.0..=180.0).contains(&longitude))
        .then_some(Self {
            latitude,
            longitude,
        })
    }

    pub fn latitude(self) -> f64 {
        self.latitude
    }

    pub fn longitude(self) -> f64 {
        self.longitude
    }
}

#[derive(Clone, Debug)]
pub struct ImageOrderingMetadata {
    pub path: PathBuf,
    pub capture_time: Option<SystemTime>,
    pub fallback_time: Option<SystemTime>,
    pub coordinate: Option<GeoCoordinate>,
}

#[derive(Clone)]
pub struct MetadataLoader {
    cache: Option<Arc<Mutex<rusqlite::Connection>>>,
    foreground_pool: Arc<rayon::ThreadPool>,
    background_pool: Arc<rayon::ThreadPool>,
    broker: ResourceBroker,
}

#[derive(Clone, Copy)]
struct CachedMetadata {
    capture_unix_seconds: Option<i64>,
    coordinate: Option<GeoCoordinate>,
}

impl MetadataLoader {
    pub fn new(cache_root: PathBuf, parallelism: usize, broker: ResourceBroker) -> Self {
        let foreground_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(parallelism.clamp(1, 2))
            .thread_name(|index| format!("rekesz-metadata-fg-{index}"))
            .build()
            .expect("failed to create foreground metadata worker pool");
        let background_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(parallelism.clamp(1, 4))
            .thread_name(|index| format!("rekesz-metadata-bg-{index}"))
            .build()
            .expect("failed to create background metadata worker pool");
        let cache = open_cache(&cache_root.join(format!("{CACHE_VERSION}.sqlite3")))
            .map(|connection| Arc::new(Mutex::new(connection)));
        Self {
            cache,
            foreground_pool: Arc::new(foreground_pool),
            background_pool: Arc::new(background_pool),
            broker,
        }
    }

    pub fn load_directory(
        &self,
        paths: Vec<PathBuf>,
        cancelled: Arc<AtomicBool>,
    ) -> Vec<ImageOrderingMetadata> {
        let (cached_entries, missing) =
            self.load_cached_directory_internal(paths, &cancelled, TaskPriority::NearViewport);
        let (resolved_missing, pending): (Vec<_>, Vec<_>) = self.background_pool.install(|| {
            missing
                .into_par_iter()
                .filter_map(|(path, fallback_time, xmp_path, key)| {
                    if cancelled.load(Ordering::Acquire) {
                        return None;
                    }
                    let _permit = self.broker.acquire(
                        ResourceKind::DiskIo,
                        TaskPriority::NearViewport,
                        &cancelled,
                    )?;
                    Some(resolve_uncached(
                        path,
                        fallback_time,
                        xmp_path,
                        key,
                        &cancelled,
                    ))
                })
                .unzip()
        });
        self.store_batch(pending.into_iter().flatten());
        let mut metadata = cached_entries;
        metadata.extend(resolved_missing);
        metadata
    }

    pub fn load_cached_directory(
        &self,
        paths: Vec<PathBuf>,
        cancelled: Arc<AtomicBool>,
    ) -> (Vec<ImageOrderingMetadata>, Vec<PathBuf>) {
        self.load_cached_directory_with_priority(paths, cancelled, TaskPriority::Interactive)
    }

    pub fn load_cached_directory_with_priority(
        &self,
        paths: Vec<PathBuf>,
        cancelled: Arc<AtomicBool>,
        priority: TaskPriority,
    ) -> (Vec<ImageOrderingMetadata>, Vec<PathBuf>) {
        let (cached_entries, missing) =
            self.load_cached_directory_internal(paths, &cancelled, priority);
        let mut entries = cached_entries;
        let mut missing_paths = Vec::with_capacity(missing.len());
        for (path, fallback_time, _, _) in missing {
            missing_paths.push(path.clone());
            entries.push(ImageOrderingMetadata {
                path,
                capture_time: None,
                fallback_time,
                coordinate: None,
            });
        }
        (entries, missing_paths)
    }

    #[allow(clippy::type_complexity)]
    fn load_cached_directory_internal(
        &self,
        paths: Vec<PathBuf>,
        cancelled: &AtomicBool,
        priority: TaskPriority,
    ) -> (
        Vec<ImageOrderingMetadata>,
        Vec<(PathBuf, Option<SystemTime>, Option<PathBuf>, Option<String>)>,
    ) {
        let pool = if priority.is_foreground() {
            &self.foreground_pool
        } else {
            &self.background_pool
        };
        let prepared: Vec<_> = pool.install(|| {
            paths
                .into_par_iter()
                .filter_map(|path| {
                    if cancelled.load(Ordering::Acquire) {
                        return None;
                    }
                    let _permit = self
                        .broker
                        .acquire(ResourceKind::DiskIo, priority, cancelled)?;
                    let source_metadata = fs::metadata(&path).ok();
                    let fallback_time = source_metadata
                        .as_ref()
                        .and_then(|metadata| metadata.modified().ok());
                    let xmp_path = adjacent_xmp(&path);
                    let key = metadata_cache_key(&path, xmp_path.as_deref()).ok();
                    Some((path, fallback_time, xmp_path, key))
                })
                .collect()
        });
        let keys: Vec<&str> = prepared
            .iter()
            .filter_map(|(_, _, _, key)| key.as_deref())
            .collect();
        let cached_map = self.load_cache_batch(&keys);
        let mut cached_entries = Vec::new();
        let mut missing = Vec::new();
        for (path, fallback_time, xmp_path, key) in prepared {
            if let Some(cached) = key.as_deref().and_then(|k| cached_map.get(k)) {
                cached_entries.push(ImageOrderingMetadata {
                    path,
                    capture_time: cached.capture_unix_seconds.and_then(unix_time),
                    fallback_time,
                    coordinate: cached.coordinate,
                });
            } else {
                missing.push((path, fallback_time, xmp_path, key));
            }
        }
        (cached_entries, missing)
    }

    fn load_cache_batch(&self, keys: &[&str]) -> HashMap<String, CachedMetadata> {
        let mut results = HashMap::new();
        if keys.is_empty() {
            return results;
        }
        let Some(cache) = &self.cache else {
            return results;
        };
        let cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut statement = match cache.prepare_cached(
            "SELECT capture_unix_seconds, latitude, longitude FROM image_metadata WHERE identity = ?1",
        ) {
            Ok(statement) => statement,
            Err(error) => {
                crate::trace::slow_event(&format!("metadata cache query prepare failed: {error}"));
                return results;
            }
        };
        for &key in keys {
            if let Ok(cached) = statement.query_row([key], |row| {
                Ok(CachedMetadata {
                    capture_unix_seconds: row.get::<_, Option<i64>>(0)?,
                    coordinate: match (row.get(1)?, row.get(2)?) {
                        (Some(latitude), Some(longitude)) => {
                            GeoCoordinate::new(latitude, longitude)
                        }
                        _ => None,
                    },
                })
            }) {
                results.insert(key.to_owned(), cached);
            }
        }
        results
    }

    fn store_batch(&self, metadata: impl Iterator<Item = (String, CachedMetadata)>) {
        let Some(cache) = &self.cache else {
            return;
        };
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let transaction = match cache
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        {
            Ok(transaction) => transaction,
            Err(error) => {
                crate::trace::slow_event(&format!("metadata cache transaction failed: {error}"));
                return;
            }
        };
        {
            let mut statement = match transaction.prepare_cached(
                "INSERT INTO image_metadata(identity, capture_unix_seconds, latitude, longitude) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(identity) DO UPDATE SET capture_unix_seconds = excluded.capture_unix_seconds, \
                 latitude = excluded.latitude, longitude = excluded.longitude",
            ) {
                Ok(statement) => statement,
                Err(error) => {
                    crate::trace::slow_event(&format!("metadata cache insert prepare failed: {error}"));
                    return;
                }
            };
            for (key, metadata) in metadata {
                if let Err(error) = statement.execute(rusqlite::params![
                    key,
                    metadata.capture_unix_seconds,
                    metadata.coordinate.map(GeoCoordinate::latitude),
                    metadata.coordinate.map(GeoCoordinate::longitude),
                ]) {
                    crate::trace::slow_event(&format!("metadata cache insert failed: {error}"));
                }
            }
        }
        if let Err(error) = transaction.commit() {
            crate::trace::slow_event(&format!("metadata cache commit failed: {error}"));
        }
    }
}

fn resolve_uncached(
    path: PathBuf,
    fallback_time: Option<SystemTime>,
    xmp_path: Option<PathBuf>,
    key: Option<String>,
    cancelled: &AtomicBool,
) -> (ImageOrderingMetadata, Option<(String, CachedMetadata)>) {
    let (xmp_time, xmp_coord) = xmp_path
        .as_deref()
        .map(xmp_metadata)
        .unwrap_or((None, None));
    let (embedded_time, embedded_coord) =
        if (xmp_time.is_none() || xmp_coord.is_none()) && !cancelled.load(Ordering::Acquire) {
            embedded_metadata(&path)
        } else {
            (None, None)
        };
    let capture_time = xmp_time.or(embedded_time);
    let coordinate = xmp_coord.or(embedded_coord);
    let pending = (!cancelled.load(Ordering::Acquire))
        .then(|| {
            key.map(|key| {
                (
                    key,
                    CachedMetadata {
                        capture_unix_seconds: capture_time.and_then(to_unix_seconds),
                        coordinate,
                    },
                )
            })
        })
        .flatten();
    (
        ImageOrderingMetadata {
            path,
            capture_time,
            fallback_time,
            coordinate,
        },
        pending,
    )
}

fn open_cache(path: &Path) -> Option<rusqlite::Connection> {
    if let Err(error) = fs::create_dir_all(path.parent()?) {
        crate::trace::slow_event(&format!("metadata cache dir create failed: {error}"));
        return None;
    }
    let connection = match rusqlite::Connection::open(path) {
        Ok(connection) => connection,
        Err(error) => {
            crate::trace::slow_event(&format!("metadata cache open failed: {error}"));
            return None;
        }
    };
    if let Err(error) = connection.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA busy_timeout=5000;
         CREATE TABLE IF NOT EXISTS image_metadata (
             identity TEXT PRIMARY KEY NOT NULL,
             capture_unix_seconds INTEGER,
             latitude REAL,
             longitude REAL
         ) WITHOUT ROWID;",
    ) {
        crate::trace::slow_event(&format!("metadata cache init failed: {error}"));
        return None;
    }
    Some(connection)
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

fn adjacent_xmp(path: &Path) -> Option<PathBuf> {
    [
        append_suffix(path, ".xmp"),
        path.with_extension("xmp"),
        append_suffix(path, ".XMP"),
        path.with_extension("XMP"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

fn metadata_cache_key(path: &Path, xmp: Option<&Path>) -> Result<String, std::io::Error> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CACHE_VERSION.as_bytes());
    hash_file_identity(&mut hasher, path)?;
    if let Some(xmp) = xmp {
        hash_file_identity(&mut hasher, xmp)?;
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn hash_file_identity(hasher: &mut blake3::Hasher, path: &Path) -> Result<(), std::io::Error> {
    let metadata = fs::metadata(path)?;
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.update(&metadata.len().to_le_bytes());
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    hasher.update(&modified.as_secs().to_le_bytes());
    hasher.update(&modified.subsec_nanos().to_le_bytes());
    Ok(())
}

fn read_bounded_xmp(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_XMP_BYTES).read_to_end(&mut buf).ok()?;
    match String::from_utf8(buf) {
        Ok(text) => Some(text),
        Err(error) if error.utf8_error().error_len().is_none() => {
            // `MAX_XMP_BYTES` split a trailing multi-byte UTF-8 codepoint: keep
            // the valid UTF-8 prefix instead of dropping the whole sidecar.
            let valid_up_to = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(valid_up_to);
            String::from_utf8(bytes).ok()
        }
        Err(_) => None,
    }
}

fn xmp_metadata(path: &Path) -> (Option<SystemTime>, Option<GeoCoordinate>) {
    let Some(text) = read_bounded_xmp(path) else {
        return (None, None);
    };
    let capture_time = xmp_field(&text, "exif:DateTimeOriginal").and_then(parse_exif_time);
    let coordinate = (|| {
        let latitude = xmp_field(&text, "exif:GPSLatitude")?;
        let longitude = xmp_field(&text, "exif:GPSLongitude")?;
        GeoCoordinate::new(
            parse_xmp_angle(latitude, ['N', 'S'])?,
            parse_xmp_angle(longitude, ['E', 'W'])?,
        )
    })();
    (capture_time, coordinate)
}

fn xmp_field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    // Support both XML attribute (`name="value"`) and element (`<name>value</name>`) forms.
    if let Some((_, rest)) = text.split_once(&format!("{name}=\""))
        && let Some((value, _)) = rest.split_once('"')
    {
        return Some(value.trim());
    }
    if let Some((_, rest)) = text.split_once(&format!("<{name}>"))
        && let Some((value, _)) = rest.split_once(&format!("</{name}>"))
    {
        return Some(value.trim());
    }
    None
}

fn parse_xmp_angle(value: &str, allowed_directions: [char; 2]) -> Option<f64> {
    let value = value.trim();
    let direction = value.chars().last().filter(|c| "NSEWnsew".contains(*c));
    let unsigned = direction
        .map_or(value, |_| &value[..value.len() - 1])
        .trim();
    let parts = unsigned
        .split([',', ' '])
        .filter(|part| !part.is_empty())
        .map(str::parse::<f64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let first = *parts.first()?;
    if parts.iter().any(|value| !value.is_finite()) {
        return None;
    }
    if direction.is_some_and(|value| {
        !allowed_directions.contains(&value.to_ascii_uppercase()) || first.is_sign_negative()
    }) {
        return None;
    }
    let magnitude = match parts.as_slice() {
        [decimal] => decimal.abs(),
        [degrees, minutes] if (0.0..60.0).contains(minutes) => degrees.abs() + minutes / 60.0,
        [degrees, minutes, seconds]
            if (0.0..60.0).contains(minutes) && (0.0..60.0).contains(seconds) =>
        {
            degrees.abs() + minutes / 60.0 + seconds / 3600.0
        }
        _ => return None,
    };
    let sign = match direction.map(|c| c.to_ascii_uppercase()) {
        Some('S' | 'W') => -1.0,
        Some('N' | 'E') => 1.0,
        None if first.is_sign_negative() => -1.0,
        None => 1.0,
        _ => return None,
    };
    Some(sign * magnitude)
}

fn embedded_metadata(path: &Path) -> (Option<SystemTime>, Option<GeoCoordinate>) {
    if crate::formats::is_raw(path) {
        // Most camera RAW formats (NEF, CR2, DNG, ARW, ORF, PEF) are standard
        // TIFF/EXIF containers: read only the EXIF header via streaming
        // `BufReader` first instead of initializing Rawler on every file.
        // Fall back to Rawler only for non-TIFF RAW containers (e.g. CR3/RAF)
        // where `exif_metadata` finds nothing.
        let (exif_time, exif_coord) = exif_metadata(path);
        if exif_time.is_some() || exif_coord.is_some() {
            return (exif_time, exif_coord);
        }
        raw_metadata(path)
    } else if path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "heic" | "heif"))
    {
        // `kamadak-exif` reads HEIF/ISOBMFF EXIF boxes via streaming BufReader
        // without reading the whole file into memory; only fall back to libheif
        // when `exif_metadata` finds nothing.
        let (exif_time, exif_coord) = exif_metadata(path);
        if exif_time.is_some() || exif_coord.is_some() {
            return (exif_time, exif_coord);
        }
        heif_metadata(path)
    } else {
        exif_metadata(path)
    }
}

/// Best-effort capture time for an arbitrary file: an adjacent XMP sidecar's
/// `exif:DateTimeOriginal`, else the embedded EXIF/RAW capture time. Used by
/// the import engine for files that are not in the library yet.
pub fn file_capture_time(path: &Path) -> Option<SystemTime> {
    file_time_and_gps(path).0
}

/// Best-effort single-pass capture time and GPS coordinate for an arbitrary
/// file (adjacent XMP sidecar first, falling back to header-first embedded EXIF).
pub fn file_time_and_gps(path: &Path) -> (Option<SystemTime>, Option<GeoCoordinate>) {
    let (xmp_time, xmp_gps) = adjacent_xmp(path)
        .as_deref()
        .map(xmp_metadata)
        .unwrap_or((None, None));
    if xmp_time.is_some() && xmp_gps.is_some() {
        return (xmp_time, xmp_gps);
    }
    let (emb_time, emb_gps) = embedded_metadata(path);
    (xmp_time.or(emb_time), xmp_gps.or(emb_gps))
}

#[derive(Default)]
struct FileHeaderMeta {
    exif_time: Option<SystemTime>,
    exif_gps: Option<GeoCoordinate>,
    mtime: Option<SystemTime>,
    dims: Option<(u32, u32)>,
}

/// Single-open header-first reader returning `(effective_capture_time, gps, dimensions)`
/// without opening the image file twice (`AGENTS.md` §4).
pub fn file_header_meta_single_open(
    path: &Path,
) -> (
    Option<SystemTime>,
    Option<GeoCoordinate>,
    Option<(u32, u32)>,
) {
    let (xmp_time, xmp_gps) = adjacent_xmp(path)
        .as_deref()
        .map(xmp_metadata)
        .unwrap_or((None, None));
    let header = read_file_header_meta(path, true);
    let need_container_fallback = header.exif_time.is_none()
        && header.exif_gps.is_none()
        && !(xmp_time.is_some() && xmp_gps.is_some());
    let (fallback_time, fallback_gps) = if need_container_fallback {
        if crate::formats::is_heif(path) {
            heif_metadata(path)
        } else if crate::formats::is_raw(path) {
            raw_metadata(path)
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    (
        xmp_time
            .or(header.exif_time)
            .or(fallback_time)
            .or(header.mtime),
        xmp_gps.or(header.exif_gps).or(fallback_gps),
        header.dims,
    )
}

/// Header-first image dimension reader that avoids invoking full RAW/HEIF
/// decoders (`AGENTS.md` §4).
pub fn read_header_dimensions_fast(path: &Path) -> Option<(u32, u32)> {
    read_file_header_meta(path, false).dims
}

fn read_file_header_meta(path: &Path, read_time_and_gps: bool) -> FileHeaderMeta {
    use std::io::{Seek, SeekFrom};

    let Ok(file) = fs::File::open(path) else {
        return FileHeaderMeta::default();
    };
    let mtime = if read_time_and_gps {
        file.metadata().ok().and_then(|m| m.modified().ok())
    } else {
        None
    };
    let mut reader = BufReader::new(file);

    let mut exif_time = None;
    let mut exif_gps = None;
    let mut exif_orientation: u32 = 1;
    let mut exif_dims: Option<(u32, u32)> = None;

    let is_raw = crate::formats::is_raw(path);
    if let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) {
        if read_time_and_gps {
            exif_time = capture_time_from_exif(&exif);
            exif_gps = coordinate_from_exif(&exif);
        }
        if let Some(orient) = exif
            .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
            .and_then(|f| f.value.get_uint(0))
        {
            exif_orientation = orient;
        }
        let px_w = exif
            .get_field(exif::Tag::PixelXDimension, exif::In::PRIMARY)
            .and_then(|f| f.value.get_uint(0));
        let px_h = exif
            .get_field(exif::Tag::PixelYDimension, exif::In::PRIMARY)
            .and_then(|f| f.value.get_uint(0));
        let img_dims = exif
            .get_field(exif::Tag::ImageWidth, exif::In::PRIMARY)
            .and_then(|f| f.value.get_uint(0))
            .zip(
                exif.get_field(exif::Tag::ImageLength, exif::In::PRIMARY)
                    .and_then(|f| f.value.get_uint(0)),
            )
            .filter(|&(w, h)| {
                if !is_raw {
                    return true;
                }
                // On TIFF/EP RAWs, IFD0 often holds a 160×120 reduced-res thumbnail
                // (`NewSubfileType & 1 != 0`). Reject thumbnails so we never distort
                // aspect ratios or cover selection.
                let is_reduced = exif
                    .get_field(exif::Tag(exif::Context::Tiff, 0x00FE), exif::In::PRIMARY)
                    .and_then(|f| f.value.get_uint(0))
                    .is_some_and(|v| (v & 1) != 0);
                !is_reduced && w.max(h) >= 512
            });
        if let Some((w, h)) = px_w.zip(px_h).or(img_dims)
            && w > 0
            && h > 0
        {
            exif_dims = Some((w, h));
        }
    }

    let container_dims = if is_raw {
        // Never invoke `image::ImageReader` fallback on RAW containers (CR3,
        // ARW, NEF, RAF, DNG, etc.): header guessing on multi-MB RAW streams
        // is slow and often reads tiny embedded TIFF thumbnail IFDs instead of
        // sensor dimensions.
        None
    } else if reader.seek(SeekFrom::Start(0)).is_ok() {
        image::ImageReader::new(reader)
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            .filter(|&(w, h)| w > 0 && h > 0)
    } else {
        None
    };

    let raw_dims = if is_raw {
        exif_dims
    } else {
        container_dims.or(exif_dims)
    };
    let dims = raw_dims.map(|(w, h)| {
        if matches!(exif_orientation, 5..=8) {
            (h, w)
        } else {
            (w, h)
        }
    });

    FileHeaderMeta {
        exif_time,
        exif_gps,
        mtime,
        dims,
    }
}

fn heif_metadata(path: &Path) -> (Option<SystemTime>, Option<GeoCoordinate>) {
    let bytes;
    let context = if let Some(path_str) = path.to_str() {
        match libheif_rs::HeifContext::read_from_file(path_str) {
            Ok(context) => context,
            Err(_) => return (None, None),
        }
    } else {
        let Ok(raw) = fs::read(path) else {
            return (None, None);
        };
        bytes = raw;
        let Ok(context) = libheif_rs::HeifContext::read_from_bytes(&bytes) else {
            return (None, None);
        };
        context
    };
    let Ok(handle) = context.primary_image_handle() else {
        return (None, None);
    };
    let mut ids = vec![0; handle.number_of_metadata_blocks(b"Exif").max(0) as usize];
    let count = handle.metadata_block_ids(&mut ids, b"Exif");
    ids.truncate(count);
    let mut time = None;
    let mut coord = None;
    for id in ids {
        if let Ok(data) = handle.metadata(id) {
            let (t, c) = heif_exif_metadata(&data);
            time = time.or(t);
            coord = coord.or(c);
            if time.is_some() && coord.is_some() {
                break;
            }
        }
    }
    (time, coord)
}

fn heif_exif_metadata(data: &[u8]) -> (Option<SystemTime>, Option<GeoCoordinate>) {
    let Some(header) = data.get(..4).and_then(|slice| slice.try_into().ok()) else {
        return (None, None);
    };
    let offset = u32::from_be_bytes(header) as usize;
    let Some(start) = 4_usize.checked_add(offset) else {
        return (None, None);
    };
    let Some(tiff) = data.get(start..) else {
        return (None, None);
    };
    let Ok(exif) = exif::Reader::new().read_raw(tiff.to_vec()) else {
        return (None, None);
    };
    (capture_time_from_exif(&exif), coordinate_from_exif(&exif))
}

fn raw_metadata(path: &Path) -> (Option<SystemTime>, Option<GeoCoordinate>) {
    use rawler::{decoders::RawDecodeParams, rawsource::RawSource};

    let Ok(source) = RawSource::new(path) else {
        return (None, None);
    };
    let Ok(decoder) = rawler::global_loader().get_decoder(&source) else {
        return (None, None);
    };
    let Ok(metadata) = decoder.raw_metadata(&source, &RawDecodeParams::default()) else {
        return (None, None);
    };
    let capture_time = metadata
        .exif
        .date_time_original
        .as_deref()
        .and_then(parse_exif_time);
    let coordinate = metadata.exif.gps.and_then(|gps| {
        let latitude = raw_dms(
            gps.gps_latitude?,
            gps.gps_latitude_ref.as_deref()?,
            ['N', 'S'],
        )?;
        let longitude = raw_dms(
            gps.gps_longitude?,
            gps.gps_longitude_ref.as_deref()?,
            ['E', 'W'],
        )?;
        GeoCoordinate::new(latitude, longitude)
    });
    (capture_time, coordinate)
}

fn raw_dms(
    values: [rawler::formats::tiff::Rational; 3],
    direction: &str,
    allowed_directions: [char; 2],
) -> Option<f64> {
    let values = values
        .into_iter()
        .map(|value| f32::try_from(value).ok().map(f64::from))
        .collect::<Option<Vec<_>>>()?
        .try_into()
        .ok()?;
    dms_coordinate(values, direction, allowed_directions)
}

fn exif_metadata(path: &Path) -> (Option<SystemTime>, Option<GeoCoordinate>) {
    let Ok(file) = fs::File::open(path) else {
        return (None, None);
    };
    let Ok(exif) = exif::Reader::new().read_from_container(&mut BufReader::new(file)) else {
        return (None, None);
    };
    (capture_time_from_exif(&exif), coordinate_from_exif(&exif))
}

fn capture_time_from_exif(exif: &exif::Exif) -> Option<SystemTime> {
    let field = exif.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)?;
    let exif::Value::Ascii(values) = &field.value else {
        return None;
    };
    std::str::from_utf8(values.first()?)
        .ok()
        .map(|value| value.trim_matches(['\0', ' ']))
        .and_then(parse_exif_time)
}

fn coordinate_from_exif(exif: &exif::Exif) -> Option<GeoCoordinate> {
    let latitude = exif_dms(
        exif,
        exif::Tag::GPSLatitude,
        exif::Tag::GPSLatitudeRef,
        ['N', 'S'],
    )?;
    let longitude = exif_dms(
        exif,
        exif::Tag::GPSLongitude,
        exif::Tag::GPSLongitudeRef,
        ['E', 'W'],
    )?;
    GeoCoordinate::new(latitude, longitude)
}

fn exif_dms(
    exif: &exif::Exif,
    tag: exif::Tag,
    reference: exif::Tag,
    allowed_directions: [char; 2],
) -> Option<f64> {
    let exif::Value::Rational(values) = &exif.get_field(tag, exif::In::PRIMARY)?.value else {
        return None;
    };
    let values: [f64; 3] = values
        .iter()
        .take(3)
        .map(|value| value.to_f64())
        .collect::<Vec<_>>()
        .try_into()
        .ok()?;
    let direction = exif
        .get_field(reference, exif::In::PRIMARY)?
        .display_value()
        .to_string();
    dms_coordinate(
        values,
        direction.trim_matches(['\"', '\0', ' ']),
        allowed_directions,
    )
}

fn dms_coordinate(values: [f64; 3], direction: &str, allowed_directions: [char; 2]) -> Option<f64> {
    if values
        .iter()
        .any(|value| !value.is_finite() || *value < 0.0)
        || values[1] >= 60.0
        || values[2] >= 60.0
    {
        return None;
    }
    let direction = direction.trim().to_ascii_uppercase();
    if !allowed_directions
        .iter()
        .any(|allowed| direction == allowed.to_string())
    {
        return None;
    }
    let sign = match direction.as_str() {
        "N" | "E" => 1.0,
        "S" | "W" => -1.0,
        _ => return None,
    };
    Some(sign * (values[0] + values[1] / 60.0 + values[2] / 3600.0))
}

fn parse_exif_time(value: &str) -> Option<SystemTime> {
    let trimmed = value.trim();
    if let Ok(rfc3339) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(rfc3339.into());
    }
    let prefix = trimmed.get(..19).unwrap_or(trimmed);
    for format in [
        "%Y:%m:%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(prefix, format)
            && let Some(local) = Local.from_local_datetime(&naive).earliest()
        {
            return Some(local.into());
        }
    }
    None
}

#[cfg(test)]
fn embedded_capture_time(path: &Path) -> Option<SystemTime> {
    embedded_metadata(path).0
}

#[cfg(test)]
fn embedded_coordinate(path: &Path) -> Option<GeoCoordinate> {
    embedded_metadata(path).1
}

#[cfg(test)]
fn exif_coordinate(path: &Path) -> Option<GeoCoordinate> {
    exif_metadata(path).1
}

#[cfg(test)]
fn heif_coordinate(path: &Path) -> Option<GeoCoordinate> {
    heif_metadata(path).1
}

#[cfg(test)]
fn heif_exif_coordinate(data: &[u8]) -> Option<GeoCoordinate> {
    heif_exif_metadata(data).1
}

fn to_unix_seconds(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).ok(),
        Err(before) => {
            let secs = before.duration().as_secs();
            i64::try_from(secs)
                .ok()
                .and_then(|value| value.checked_neg())
        }
    }
}

fn unix_time(seconds: i64) -> Option<SystemTime> {
    if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
