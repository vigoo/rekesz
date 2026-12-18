use std::{
    collections::HashMap,
    fs,
    io::{BufWriter, Cursor, ErrorKind, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::UNIX_EPOCH,
};

#[cfg(test)]
use image::DynamicImage;
use image::ImageFormat;

use crate::rendering::{
    PhotographicSettings, RenderMetadata, RenderRequest, RenderVariant, RenderedImage,
    SourceIdentity,
};

const CACHE_VERSION: &str = "render-v2";
const DEFAULT_CACHE_BYTES: u64 = crate::config::DEFAULT_RENDER_CACHE_BYTES;
const CLEANUP_INTERVAL: u64 = 32;
const LRU_INDEX_FILENAME: &str = "_lru_index.v1";
const LRU_INDEX_MAGIC: &[u8; 8] = b"RKZLRU01";
const LRU_INDEX_FLUSH_INTERVAL: u64 = 256;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiskCacheUsage {
    pub used_bytes: u64,
    pub max_bytes: u64,
    pub entries: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CacheImageExt {
    Png,
    Qoi,
}

impl CacheImageExt {
    fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Qoi => "qoi",
        }
    }

    fn from_extension(ext: &str) -> Option<Self> {
        match ext {
            "png" => Some(Self::Png),
            "qoi" => Some(Self::Qoi),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CacheEntryMeta {
    ext: CacheImageExt,
    size_bytes: u64,
    last_access_nanos: u128,
}

#[derive(Debug, Default)]
struct CacheIndex {
    initialized: bool,
    total_bytes: u64,
    entries: HashMap<String, CacheEntryMeta>,
    dirty_updates: u64,
    last_timestamp_nanos: u128,
}

impl CacheIndex {
    fn next_access_nanos(&mut self) -> u128 {
        let now = unix_timestamp_nanos();
        let next = if now > self.last_timestamp_nanos {
            now
        } else {
            self.last_timestamp_nanos.saturating_add(1)
        };
        self.last_timestamp_nanos = next;
        next
    }
}

#[derive(Debug)]
struct DiskCacheInner {
    root: PathBuf,
    max_bytes: AtomicU64,
    evictions: AtomicU64,
    clears: AtomicU64,
    /// Serializes writes to `_lru_index.v1`. Lock order: `index_flush_lock` -> `lock` -> `index`.
    index_flush_lock: Mutex<()>,
    lock: RwLock<()>,
    index: Mutex<CacheIndex>,
    stores_since_cleanup: AtomicU64,
}

impl DiskCacheInner {
    fn flush_lru_index_locked(&self) -> Result<(), String> {
        let (initialized, dirty_updates, snapshot) = {
            let idx = self
                .index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if idx.dirty_updates == 0 {
                return Ok(());
            }
            let snapshot: Vec<(String, u128)> = idx
                .entries
                .iter()
                .map(|(key, meta)| (key.clone(), meta.last_access_nanos))
                .collect();
            (idx.initialized, idx.dirty_updates, snapshot)
        };

        if !self.root.is_dir() {
            return Ok(());
        }

        let index_path = self.root.join(LRU_INDEX_FILENAME);
        let merged: Vec<(String, u128)> = if initialized {
            snapshot
        } else {
            let mut map = read_lru_index_file(&index_path);
            for (key, ts) in snapshot {
                map.entry(key)
                    .and_modify(|existing| *existing = (*existing).max(ts))
                    .or_insert(ts);
            }
            map.into_iter().collect()
        };

        write_lru_index_file(&self.root, &index_path, &merged)?;

        let mut idx = self
            .index
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        idx.dirty_updates = idx.dirty_updates.saturating_sub(dirty_updates);
        Ok(())
    }
}

impl Drop for DiskCacheInner {
    fn drop(&mut self) {
        // Persist in-memory LRU timestamps on clean shutdown so access order
        // survives across restarts without writing per-entry `.access` files.
        let _ = self.flush_lru_index_locked();
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DiskRenderCache {
    inner: Arc<DiskCacheInner>,
}

impl DiskRenderCache {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self::with_max_bytes(root, DEFAULT_CACHE_BYTES)
    }

    pub(crate) fn with_max_bytes(root: PathBuf, max_bytes: u64) -> Self {
        Self {
            inner: Arc::new(DiskCacheInner {
                root,
                max_bytes: AtomicU64::new(max_bytes.max(1)),
                evictions: AtomicU64::new(0),
                clears: AtomicU64::new(0),
                index_flush_lock: Mutex::new(()),
                lock: RwLock::new(()),
                index: Mutex::new(CacheIndex::default()),
                stores_since_cleanup: AtomicU64::new(0),
            }),
        }
    }

    pub(crate) fn max_bytes(&self) -> u64 {
        self.inner.max_bytes.load(Ordering::Acquire)
    }

    pub(crate) fn eviction_count(&self) -> u64 {
        self.inner.evictions.load(Ordering::Acquire)
    }

    pub(crate) fn clear_count(&self) -> u64 {
        self.inner.clears.load(Ordering::Acquire)
    }

    /// Updates the cache byte budget atomically without blocking on disk I/O.
    /// Returns `true` if the budget was lowered and the caller should invoke
    /// [`Self::prune_to_budget`] on a background I/O task.
    pub(crate) fn set_max_bytes(&self, max_bytes: u64) -> bool {
        let next = max_bytes.max(1);
        let prev = self.inner.max_bytes.swap(next, Ordering::AcqRel);
        next < prev
    }

    /// Runs LRU eviction against the current `max_bytes` budget. Intended for
    /// background I/O tasks holding a `ResourceKind::DiskIo` permit.
    pub(crate) fn prune_to_budget(&self) -> Result<(), String> {
        self.cleanup_lru()
    }

    /// Metadata-only existence and byte-size check without reading, decoding,
    /// or mutating LRU state.
    pub(crate) fn entry_bytes(
        &self,
        request: &RenderRequest,
        identity: &SourceIdentity,
        settings: &PhotographicSettings,
    ) -> Option<u64> {
        let Ok(key) = cache_key(request, identity, settings) else {
            return None;
        };
        let extension = cache_extension(request.variant());
        let image_path = self.inner.root.join(format!("{key}.{extension}"));
        let metadata_path = self.inner.root.join(format!("{key}.json"));
        let _guard = self
            .inner
            .lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let image_meta = fs::metadata(&image_path).ok()?;
        let metadata_meta = fs::metadata(&metadata_path).ok()?;
        if !image_meta.is_file() || !metadata_meta.is_file() {
            return None;
        }
        Some(image_meta.len().saturating_add(metadata_meta.len()))
    }

    /// Metadata-only existence and byte-size check that also refreshes the
    /// entry's in-memory LRU recency when present so subsequent writes for the
    /// same subtree evict older unrelated cache entries first.
    pub(crate) fn touch_and_entry_bytes(
        &self,
        request: &RenderRequest,
        identity: &SourceIdentity,
        settings: &PhotographicSettings,
    ) -> Option<u64> {
        let Ok(key) = cache_key(request, identity, settings) else {
            return None;
        };
        let ext = cache_image_ext(request.variant());
        let image_path = self.inner.root.join(format!("{key}.{}", ext.as_str()));
        let metadata_path = self.inner.root.join(format!("{key}.json"));
        // Follow lock order `lock -> index` so concurrent `cleanup_lru` / `clear`
        // cannot evict the entry between the filesystem stat and index lookup.
        let (entry_bytes, should_flush) = {
            let _guard = self
                .inner
                .lock
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let image_meta = fs::metadata(&image_path).ok()?;
            let metadata_meta = fs::metadata(&metadata_path).ok()?;
            if !image_meta.is_file() || !metadata_meta.is_file() {
                return None;
            }
            let entry_bytes = image_meta.len().saturating_add(metadata_meta.len());
            let mut idx = self
                .inner
                .index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if idx.entries.contains_key(&key) {
                let ts = idx.next_access_nanos();
                if let Some(meta) = idx.entries.get_mut(&key) {
                    meta.last_access_nanos = ts;
                }
            } else if !idx.initialized {
                let ts = idx.next_access_nanos();
                idx.entries.insert(
                    key,
                    CacheEntryMeta {
                        ext,
                        size_bytes: entry_bytes,
                        last_access_nanos: ts,
                    },
                );
                idx.total_bytes = idx.total_bytes.saturating_add(entry_bytes);
            } else {
                return None;
            }
            idx.dirty_updates = idx.dirty_updates.saturating_add(1);
            let should_flush = idx.dirty_updates >= LRU_INDEX_FLUSH_INTERVAL;
            (entry_bytes, should_flush)
        };
        if should_flush {
            let _ = self.flush_lru_index();
        }
        Some(entry_bytes)
    }

    /// Metadata-only existence check: verifies both the image and metadata
    /// cache files are present without reading, decoding, or mutating LRU state.
    pub(crate) fn contains(
        &self,
        request: &RenderRequest,
        identity: &SourceIdentity,
        settings: &PhotographicSettings,
    ) -> bool {
        let Ok(key) = cache_key(request, identity, settings) else {
            return false;
        };
        let extension = cache_extension(request.variant());
        let image_path = self.inner.root.join(format!("{key}.{extension}"));
        let metadata_path = self.inner.root.join(format!("{key}.json"));
        let _guard = self
            .inner
            .lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        image_path.is_file() && metadata_path.is_file()
    }

    pub(crate) fn load(
        &self,
        request: &RenderRequest,
        identity: &SourceIdentity,
        settings: &PhotographicSettings,
    ) -> Result<Option<RenderedImage>, String> {
        let key = cache_key(request, identity, settings)?;
        let ext = cache_image_ext(request.variant());
        let image_path = self.inner.root.join(format!("{key}.{}", ext.as_str()));
        let metadata_path = self.inner.root.join(format!("{key}.json"));
        let (image_bytes, metadata_bytes) = {
            let _guard = self
                .inner
                .lock
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let image_bytes = match fs::read(&image_path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.to_string()),
            };
            let metadata_bytes = match fs::read(&metadata_path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.to_string()),
            };
            (image_bytes, metadata_bytes)
        };
        let entry_bytes = (image_bytes.len() as u64).saturating_add(metadata_bytes.len() as u64);
        let metadata: RenderMetadata =
            serde_json::from_slice(&metadata_bytes).map_err(|error| error.to_string())?;
        let image = image::ImageReader::new(Cursor::new(image_bytes))
            .with_guessed_format()
            .map_err(|error| error.to_string())?
            .decode()
            .map_err(|error| error.to_string())?;

        // Update LRU recency in memory without touching disk on every hit.
        let should_flush = {
            let mut idx = self
                .inner
                .index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut updated = false;
            if idx.entries.contains_key(&key) {
                let ts = idx.next_access_nanos();
                if let Some(meta) = idx.entries.get_mut(&key) {
                    meta.last_access_nanos = ts;
                }
                updated = true;
            } else if !idx.initialized {
                // Cache has not bootstrapped yet; record this pre-bootstrap
                // hit so `ensure_initialized` preserves its recency.
                let ts = idx.next_access_nanos();
                idx.entries.insert(
                    key,
                    CacheEntryMeta {
                        ext,
                        size_bytes: entry_bytes,
                        last_access_nanos: ts,
                    },
                );
                idx.total_bytes = idx.total_bytes.saturating_add(entry_bytes);
                updated = true;
            }
            // Otherwise the index is already initialized and the key is absent:
            // it was concurrently evicted or cleared while decoding, so do not
            // resurrect it or inflate `total_bytes`.
            if updated {
                idx.dirty_updates = idx.dirty_updates.saturating_add(1);
                idx.dirty_updates >= LRU_INDEX_FLUSH_INTERVAL
            } else {
                false
            }
        };
        if should_flush {
            let _ = self.flush_lru_index();
        }
        Ok(Some(RenderedImage { image, metadata }))
    }

    pub(crate) fn usage(&self) -> Result<DiskCacheUsage, String> {
        let _guard = self
            .inner
            .lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = match fs::read_dir(&self.inner.root) {
            Ok(directory) => directory,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(DiskCacheUsage {
                    max_bytes: self.max_bytes(),
                    ..DiskCacheUsage::default()
                });
            }
            Err(error) => return Err(error.to_string()),
        };

        // Single directory pass using `entry.metadata()` (which avoids extra
        // per-file stat syscalls on platforms whose readdir returns metadata).
        let mut image_sizes: HashMap<String, u64> = HashMap::new();
        let mut sidecar_sizes: HashMap<String, u64> = HashMap::new();
        for entry in directory {
            let entry = entry.map_err(|error| error.to_string())?;
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let Some((stem, ext)) = name.rsplit_once('.') else {
                continue;
            };
            match ext {
                "png" | "qoi" => {
                    let len = entry.metadata().map_err(|error| error.to_string())?.len();
                    *image_sizes.entry(stem.to_owned()).or_default() += len;
                }
                "json" | "access" => {
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    *sidecar_sizes.entry(stem.to_owned()).or_default() += len;
                }
                _ => {}
            }
        }

        let mut usage = DiskCacheUsage {
            max_bytes: self.max_bytes(),
            ..DiskCacheUsage::default()
        };
        for (stem, img_len) in image_sizes {
            let sidecar_len = sidecar_sizes.get(&stem).copied().unwrap_or(0);
            usage.used_bytes = usage
                .used_bytes
                .saturating_add(img_len)
                .saturating_add(sidecar_len);
            usage.entries = usage.entries.saturating_add(1);
        }
        Ok(usage)
    }

    pub(crate) fn clear(&self) -> Result<(), String> {
        let _guard = self
            .inner
            .lock
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entries = match fs::read_dir(&self.inner.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let mut idx = self
                    .inner
                    .index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                idx.entries.clear();
                idx.total_bytes = 0;
                idx.initialized = true;
                idx.dirty_updates = 0;
                self.inner.stores_since_cleanup.store(0, Ordering::Release);
                self.inner.clears.fetch_add(1, Ordering::AcqRel);
                return Ok(());
            }
            Err(error) => return Err(error.to_string()),
        };
        let mut removed_any = false;
        let remove_result: Result<(), String> = (|| {
            for entry in entries {
                let entry = entry.map_err(|error| error.to_string())?;
                // Skip dot-prefixed temp files created by in-flight `store()` calls
                // encoding outside the write lock.
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with('.'))
                {
                    continue;
                }
                if entry
                    .file_type()
                    .map_err(|error| error.to_string())?
                    .is_file()
                {
                    fs::remove_file(entry.path()).map_err(|error| error.to_string())?;
                    removed_any = true;
                }
            }
            Ok(())
        })();
        if let Err(error) = remove_result {
            if removed_any {
                let mut idx = self
                    .inner
                    .index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                idx.initialized = false;
            }
            return Err(error);
        }
        {
            let mut idx = self
                .inner
                .index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            idx.entries.clear();
            idx.total_bytes = 0;
            idx.initialized = true;
            idx.dirty_updates = 0;
        }
        self.inner.stores_since_cleanup.store(0, Ordering::Release);
        self.inner.clears.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    pub(crate) fn store(
        &self,
        request: &RenderRequest,
        identity: &SourceIdentity,
        settings: &PhotographicSettings,
        rendered: &RenderedImage,
    ) -> Result<(), String> {
        let key = cache_key(request, identity, settings)?;
        fs::create_dir_all(&self.inner.root).map_err(|error| error.to_string())?;
        let ext = cache_image_ext(request.variant());
        let image_path = self.inner.root.join(format!("{key}.{}", ext.as_str()));
        let metadata_path = self.inner.root.join(format!("{key}.json"));

        let mut image_temp =
            tempfile::NamedTempFile::new_in(&self.inner.root).map_err(|error| error.to_string())?;
        {
            let mut writer = BufWriter::new(image_temp.as_file_mut());
            let format = cache_format(request.variant());
            // QOI only supports Rgb8 and Rgba8; normalize 10/12-bit HEIF
            // (Rgb16/Rgba16), grayscale (Luma8), and float previews so cache
            // writes never silently fail with ImageError::Unsupported.
            let converted;
            let image_to_write = if format == ImageFormat::Qoi
                && !matches!(
                    rendered.image,
                    image::DynamicImage::ImageRgb8(_) | image::DynamicImage::ImageRgba8(_)
                ) {
                converted = if rendered.image.color().has_alpha() {
                    image::DynamicImage::ImageRgba8(rendered.image.to_rgba8())
                } else {
                    image::DynamicImage::ImageRgb8(rendered.image.to_rgb8())
                };
                &converted
            } else if format == ImageFormat::Png
                && matches!(
                    rendered.image,
                    image::DynamicImage::ImageRgb32F(_) | image::DynamicImage::ImageRgba32F(_)
                )
            {
                // PNG does not support 32-bit float samples; normalize EXR/HDR/
                // float-TIFF derivatives to 16-bit integer before encoding.
                converted = if rendered.image.color().has_alpha() {
                    image::DynamicImage::ImageRgba16(rendered.image.to_rgba16())
                } else {
                    image::DynamicImage::ImageRgb16(rendered.image.to_rgb16())
                };
                &converted
            } else {
                &rendered.image
            };
            if format == ImageFormat::Png {
                let encoder = image::codecs::png::PngEncoder::new_with_quality(
                    &mut writer,
                    image::codecs::png::CompressionType::Fast,
                    image::codecs::png::FilterType::Sub,
                );
                image_to_write
                    .write_with_encoder(encoder)
                    .map_err(|error| error.to_string())?;
            } else {
                image_to_write
                    .write_to(&mut writer, format)
                    .map_err(|error| error.to_string())?;
            }
            writer.flush().map_err(|error| error.to_string())?;
        }
        let image_len = image_temp
            .as_file_mut()
            .stream_position()
            .map_err(|error| error.to_string())?;

        let metadata_bytes =
            serde_json::to_vec(&rendered.metadata).map_err(|error| error.to_string())?;
        let metadata_len = metadata_bytes.len() as u64;
        let mut metadata_temp =
            tempfile::NamedTempFile::new_in(&self.inner.root).map_err(|error| error.to_string())?;
        metadata_temp
            .as_file_mut()
            .write_all(&metadata_bytes)
            .map_err(|error| error.to_string())?;

        let entry_bytes = image_len.saturating_add(metadata_len);
        let (over_budget, should_flush) = {
            let _guard = self
                .inner
                .lock
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            image_temp
                .persist(&image_path)
                .map_err(|error| error.error.to_string())?;
            metadata_temp
                .persist(&metadata_path)
                .map_err(|error| error.error.to_string())?;

            let mut idx = self
                .inner
                .index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ts = idx.next_access_nanos();
            if let Some(prev) = idx.entries.insert(
                key,
                CacheEntryMeta {
                    ext,
                    size_bytes: entry_bytes,
                    last_access_nanos: ts,
                },
            ) {
                idx.total_bytes = idx.total_bytes.saturating_sub(prev.size_bytes);
            }
            idx.total_bytes = idx.total_bytes.saturating_add(entry_bytes);
            idx.dirty_updates = idx.dirty_updates.saturating_add(1);
            (
                idx.total_bytes > self.max_bytes(),
                idx.dirty_updates >= LRU_INDEX_FLUSH_INTERVAL,
            )
        };

        if over_budget
            || self
                .inner
                .stores_since_cleanup
                .fetch_add(1, Ordering::Relaxed)
                + 1
                >= CLEANUP_INTERVAL
        {
            self.inner.stores_since_cleanup.store(0, Ordering::Relaxed);
            let _ = self.cleanup_lru();
        }
        if should_flush {
            let _ = self.flush_lru_index();
        }
        Ok(())
    }

    fn flush_lru_index(&self) -> Result<(), String> {
        let _flush_guard = self
            .inner
            .index_flush_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _read_guard = self
            .inner
            .lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.inner.flush_lru_index_locked()
    }

    /// Bootstraps the in-memory LRU index from disk at most once per cache
    /// lifetime (or after `clear()`), avoiding repeated full directory scans.
    fn ensure_initialized(&self) -> Result<(), String> {
        {
            let idx = self
                .inner
                .index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if idx.initialized {
                return Ok(());
            }
        }

        let mut orphan_jsons = Vec::new();
        let mut legacy_access_files = Vec::new();
        let mut migrated_legacy = false;
        let mut migration_flushed = true;

        {
            // Follow lock order `index_flush_lock -> lock -> index` so reading
            // `_lru_index.v1` is serialized with `flush_lru_index` and `clear`.
            let _flush_guard = self
                .inner
                .index_flush_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _guard = self
                .inner
                .lock
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            // Re-check under read lock in case another thread just initialized.
            {
                let idx = self
                    .inner
                    .index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if idx.initialized {
                    return Ok(());
                }
            }

            let index_path = self.inner.root.join(LRU_INDEX_FILENAME);
            let persisted_timestamps = read_lru_index_file(&index_path);

            let directory = match fs::read_dir(&self.inner.root) {
                Ok(directory) => directory,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    let mut idx = self
                        .inner
                        .index
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    idx.initialized = true;
                    return Ok(());
                }
                Err(error) => return Err(error.to_string()),
            };

            let mut images: HashMap<String, (CacheImageExt, u64, u128)> = HashMap::new();
            let mut jsons: HashMap<String, (u64, u128, PathBuf)> = HashMap::new();
            let mut access_files: Vec<(String, PathBuf)> = Vec::new();

            for entry in directory {
                let entry = entry.map_err(|error| error.to_string())?;
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    continue;
                };
                if name == LRU_INDEX_FILENAME || name.starts_with('.') {
                    continue;
                }
                let Some((stem, ext)) = name.rsplit_once('.') else {
                    continue;
                };
                if let Some(image_ext) = CacheImageExt::from_extension(ext) {
                    let meta = entry.metadata().map_err(|error| error.to_string())?;
                    images.insert(
                        stem.to_owned(),
                        (image_ext, meta.len(), modified_nanos(&meta)),
                    );
                } else if ext == "json" {
                    let meta = entry.metadata().map_err(|error| error.to_string())?;
                    jsons.insert(
                        stem.to_owned(),
                        (meta.len(), modified_nanos(&meta), entry.path()),
                    );
                } else if ext == "access" {
                    access_files.push((stem.to_owned(), entry.path()));
                }
            }

            let mut legacy_timestamps: HashMap<String, u128> = HashMap::new();
            for (stem, path) in access_files {
                // One-time migration: preserve timestamps from legacy `.access`
                // files when not already captured in `_lru_index.v1`.
                if images.contains_key(&stem)
                    && !persisted_timestamps.contains_key(&stem)
                    && let Ok(text) = fs::read_to_string(&path)
                    && let Ok(ts) = text.trim().parse::<u128>()
                {
                    legacy_timestamps.insert(stem, ts);
                    migrated_legacy = true;
                }
                legacy_access_files.push(path);
            }

            for (stem, (_, _, path)) in &jsons {
                if !images.contains_key(stem) {
                    orphan_jsons.push(path.clone());
                }
            }

            {
                let mut idx = self
                    .inner
                    .index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if idx.initialized {
                    return Ok(());
                }

                let mut new_entries = HashMap::with_capacity(images.len());
                let mut total_bytes = 0_u64;
                let mut max_ts = idx.last_timestamp_nanos;

                for (key, (ext, img_len, img_mtime)) in images {
                    let (json_len, json_mtime) = jsons
                        .get(&key)
                        .map(|(len, mtime, _)| (*len, *mtime))
                        .unwrap_or((0, 0));
                    let size_bytes = img_len.saturating_add(json_len);
                    let in_mem_ts = idx
                        .entries
                        .get(&key)
                        .map(|meta| meta.last_access_nanos)
                        .unwrap_or(0);
                    let persisted_ts = persisted_timestamps.get(&key).copied().unwrap_or(0);
                    let legacy_ts = legacy_timestamps.get(&key).copied().unwrap_or(0);
                    let last_access_nanos = in_mem_ts
                        .max(persisted_ts)
                        .max(legacy_ts)
                        .max(img_mtime)
                        .max(json_mtime);
                    max_ts = max_ts.max(last_access_nanos);
                    total_bytes = total_bytes.saturating_add(size_bytes);
                    new_entries.insert(
                        key,
                        CacheEntryMeta {
                            ext,
                            size_bytes,
                            last_access_nanos,
                        },
                    );
                }

                idx.entries = new_entries;
                idx.total_bytes = total_bytes;
                idx.last_timestamp_nanos = max_ts;
                idx.initialized = true;
                if migrated_legacy {
                    idx.dirty_updates = idx.dirty_updates.saturating_add(1);
                }
            }

            // Persist migrated timestamps before deleting legacy `.access` files
            // so a crash or failed write does not discard legacy LRU order.
            if migrated_legacy {
                migration_flushed = self.inner.flush_lru_index_locked().is_ok();
            }
        }

        let remove_legacy = !migrated_legacy || migration_flushed;
        if !orphan_jsons.is_empty() || (remove_legacy && !legacy_access_files.is_empty()) {
            let _guard = self
                .inner
                .lock
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for orphan in orphan_jsons {
                // Re-verify under the write lock so a concurrent store is not removed.
                if let Some(stem) = orphan.file_stem().and_then(|s| s.to_str())
                    && !self.inner.root.join(format!("{stem}.png")).exists()
                    && !self.inner.root.join(format!("{stem}.qoi")).exists()
                {
                    let _ = fs::remove_file(orphan);
                }
            }
            if remove_legacy {
                for legacy in legacy_access_files {
                    let _ = fs::remove_file(legacy);
                }
            }
        }

        Ok(())
    }

    fn cleanup_lru(&self) -> Result<(), String> {
        self.ensure_initialized()?;

        let max_bytes = self.max_bytes();
        let over_budget = {
            let idx = self
                .inner
                .index
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            idx.total_bytes > max_bytes
        };
        if !over_budget {
            return Ok(());
        }

        let evicted = {
            let _guard = self
                .inner
                .lock
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let to_remove: Vec<(String, CacheImageExt)> = {
                let mut idx = self
                    .inner
                    .index
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let max_bytes = self.max_bytes();
                if idx.total_bytes <= max_bytes {
                    return Ok(());
                }

                let mut ordered: Vec<(u128, u64, CacheImageExt, String)> = idx
                    .entries
                    .iter()
                    .map(|(key, meta)| {
                        (
                            meta.last_access_nanos,
                            meta.size_bytes,
                            meta.ext,
                            key.clone(),
                        )
                    })
                    .collect();
                ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.3.cmp(&b.3)));

                let mut remaining = idx.total_bytes;
                let mut remove_list = Vec::new();
                for (_, size, ext, key) in ordered {
                    if remaining <= max_bytes {
                        break;
                    }
                    if idx.entries.remove(&key).is_some() {
                        remaining = remaining.saturating_sub(size);
                        remove_list.push((key, ext));
                    }
                }
                idx.total_bytes = remaining;
                if !remove_list.is_empty() {
                    idx.dirty_updates = idx.dirty_updates.saturating_add(1);
                }
                remove_list
            };

            for (key, ext) in &to_remove {
                let _ = fs::remove_file(self.inner.root.join(format!("{key}.{}", ext.as_str())));
                let _ = fs::remove_file(self.inner.root.join(format!("{key}.json")));
                let _ = fs::remove_file(self.inner.root.join(format!("{key}.access")));
            }
            if !to_remove.is_empty() {
                self.inner
                    .evictions
                    .fetch_add(to_remove.len() as u64, Ordering::AcqRel);
            }
            !to_remove.is_empty()
        };

        if evicted {
            let _ = self.flush_lru_index();
        }
        Ok(())
    }
}

fn read_lru_index_file(path: &Path) -> HashMap<String, u128> {
    let Ok(bytes) = fs::read(path) else {
        return HashMap::new();
    };
    parse_lru_index_bytes(&bytes)
}

fn parse_lru_index_bytes(bytes: &[u8]) -> HashMap<String, u128> {
    if bytes.len() < LRU_INDEX_MAGIC.len() + 4 || &bytes[..LRU_INDEX_MAGIC.len()] != LRU_INDEX_MAGIC
    {
        return HashMap::new();
    }
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let mut offset = 12_usize;
    let mut map = HashMap::with_capacity(count.min(bytes.len() / 18));
    for _ in 0..count {
        if bytes.len().saturating_sub(offset) < 2 {
            break;
        }
        let key_len = u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap()) as usize;
        offset += 2;
        if bytes.len().saturating_sub(offset) < key_len + 16 {
            break;
        }
        let Ok(key) = std::str::from_utf8(&bytes[offset..offset + key_len]) else {
            break;
        };
        offset += key_len;
        let ts = u128::from_le_bytes(bytes[offset..offset + 16].try_into().unwrap());
        offset += 16;
        map.insert(key.to_owned(), ts);
    }
    map
}

fn write_lru_index_file(
    root: &Path,
    index_path: &Path,
    entries: &[(String, u128)],
) -> Result<(), String> {
    let valid_entries: Vec<(&str, u128)> = entries
        .iter()
        .filter(|(key, _)| key.len() <= usize::from(u16::MAX))
        .take(u32::MAX as usize)
        .map(|(key, ts)| (key.as_str(), *ts))
        .collect();
    let mut buf = Vec::with_capacity(12 + valid_entries.len() * 82);
    buf.extend_from_slice(LRU_INDEX_MAGIC);
    let count = valid_entries.len() as u32;
    buf.extend_from_slice(&count.to_le_bytes());
    for (key, ts) in valid_entries {
        let key_len = key.len() as u16;
        buf.extend_from_slice(&key_len.to_le_bytes());
        buf.extend_from_slice(key.as_bytes());
        buf.extend_from_slice(&ts.to_le_bytes());
    }
    let mut temp = tempfile::NamedTempFile::new_in(root).map_err(|error| error.to_string())?;
    temp.as_file_mut()
        .write_all(&buf)
        .map_err(|error| error.to_string())?;
    temp.persist(index_path)
        .map_err(|error| error.error.to_string())?;
    Ok(())
}

fn modified_nanos(metadata: &fs::Metadata) -> u128 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn cache_image_ext(variant: RenderVariant) -> CacheImageExt {
    match variant {
        RenderVariant::Preview { .. } => CacheImageExt::Qoi,
        RenderVariant::Thumbnail { .. }
        | RenderVariant::FaceCrop { .. }
        | RenderVariant::FaceContext { .. }
        | RenderVariant::Full => CacheImageExt::Png,
    }
}

fn cache_extension(variant: RenderVariant) -> &'static str {
    cache_image_ext(variant).as_str()
}

fn cache_format(variant: RenderVariant) -> ImageFormat {
    match variant {
        RenderVariant::Preview { .. } => ImageFormat::Qoi,
        RenderVariant::Thumbnail { .. }
        | RenderVariant::FaceCrop { .. }
        | RenderVariant::FaceContext { .. }
        | RenderVariant::Full => ImageFormat::Png,
    }
}

fn unix_timestamp_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

pub(crate) fn source_identity(request: &RenderRequest) -> Result<Option<SourceIdentity>, String> {
    let source = match fs::metadata(request.path()) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let modified = source
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    Ok(Some(SourceIdentity {
        length: source.len(),
        modified_seconds: modified.as_secs(),
        modified_nanos: modified.subsec_nanos(),
    }))
}

fn cache_key(
    request: &RenderRequest,
    identity: &SourceIdentity,
    settings: &PhotographicSettings,
) -> Result<String, String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CACHE_VERSION.as_bytes());
    hasher.update(request.path().as_os_str().as_encoded_bytes());
    hasher.update(&identity.length.to_le_bytes());
    hasher.update(&identity.modified_seconds.to_le_bytes());
    hasher.update(&identity.modified_nanos.to_le_bytes());
    hasher.update(
        &serde_json::to_vec(&(request.variant(), request.identity(), settings))
            .map_err(|error| error.to_string())?,
    );
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
