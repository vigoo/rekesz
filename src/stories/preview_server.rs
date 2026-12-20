//! In-process localhost HTTP/1.1 + SSE live preview server for Photo Stories.
//!
//! Serves both the embedded `winio::WebView` and `"Open in External Browser"`
//! using the exact same HTML renderer as static site builds, rendering developed
//! library images on-the-fly via [`RenderPipeline`] at [`TaskPriority::Visible`].
//!
//! Uses `std::net::TcpListener` driven on `compio::runtime::spawn_blocking`
//! (zero Tokio, zero ad-hoc `std::thread::spawn`, passes `AGENTS.md` allowlist).

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    io::{BufWriter, Read as _, Seek as _, SeekFrom, Write as _},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use image::codecs::jpeg::JpegEncoder;

use crate::{
    catalog::{self, RecipeEntry},
    controller::stories::PreviewAction,
    rendering::{
        RenderVariant,
        pipeline::{RenderInvocation, RenderPipeline},
    },
    scheduler::{ResourceKind, TaskPriority, TrackedTaskKind, TrackedTaskStatus},
};

use super::{
    SiteConfig, Story, StoryBlock, StoryMediaRef, VideoSource,
    assets::{LIGHTBOX_JS, STORY_CLIENT_JS, STORY_CSS},
    generator::{
        RenderTarget, ResolvedMap, ResolvedPhoto, ResolvedStoryMedia, ResolvedVideo,
        render_story_html,
    },
    media::{render_identity_for_recipe, video_mime_type},
    read_header_dimensions, resolve_safe_story_attachment,
    routing::{
        build_route_geojson, extract_map_preview_geometry, load_route_points_from_geojson,
        render_story_map_snapshot_jpeg_bytes,
    },
    story_attachments_dir, validate_story_relative_path,
};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 64;
const MAX_CONCURRENT_PREVIEW_RENDERS: usize = 3;
const ASSET_JPEG_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const CACHE_CONTROL_NO_STORE: &str = "no-store";
const CACHE_CONTROL_IMMUTABLE: &str = "private, max-age=3600, immutable";
const REQUEST_READ_DEADLINE: Duration = Duration::from_secs(5);
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

type JpegCacheKey = (i64, u32, u64);

struct JpegCacheEntry {
    bytes: Arc<Vec<u8>>,
    last_used: u64,
}

/// Bounded in-memory LRU cache of encoded preview JPEGs keyed by
/// `(asset_id, max_width, recipe_version_hash)` so repeated WebView/browser
/// requests serve in sub-millisecond time without re-decoding or re-encoding.
#[derive(Default)]
struct AssetJpegCache {
    entries: HashMap<JpegCacheKey, JpegCacheEntry>,
    total_bytes: usize,
    tick: u64,
}

impl AssetJpegCache {
    fn get(&mut self, key: JpegCacheKey) -> Option<Arc<Vec<u8>>> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = tick;
        Some(Arc::clone(&entry.bytes))
    }

    fn insert(&mut self, key: JpegCacheKey, bytes: Vec<u8>) -> Arc<Vec<u8>> {
        let len = bytes.len();
        let arc = Arc::new(bytes);
        if len > ASSET_JPEG_CACHE_MAX_BYTES {
            return arc;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
        }
        while self.total_bytes + len > ASSET_JPEG_CACHE_MAX_BYTES {
            let Some((&lru_key, _)) = self.entries.iter().min_by_key(|(_, e)| e.last_used) else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&lru_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes.len());
            }
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            key,
            JpegCacheEntry {
                bytes: Arc::clone(&arc),
                last_used: self.tick,
            },
        );
        self.total_bytes += len;
        arc
    }
}

/// Already-known asset data from the UI's in-memory caches so the preview
/// server can render accurate initial layout without blocking or re-probing
/// every file on disk.
#[derive(Default)]
pub struct PreviewInitialData {
    pub asset_paths: HashMap<i64, PathBuf>,
    pub asset_dimensions: HashMap<i64, (u32, u32)>,
    /// `Some(map)` when develop recipes were already loaded in memory; `None`
    /// when recipes haven't loaded yet so the preview server fetches them from
    /// SQLite asynchronously.
    pub recipes: Option<HashMap<PathBuf, RecipeEntry>>,
    pub map_cache_db: Option<PathBuf>,
}

/// Shared snapshot read by HTTP preview requests.
#[derive(Clone)]
pub struct PreviewSnapshot {
    pub rev: u64,
    pub site: SiteConfig,
    pub story: Story,
    pub asset_paths: HashMap<i64, PathBuf>,
    pub asset_dimensions: HashMap<i64, (u32, u32)>,
    /// Asset IDs whose header dimensions have been probed (or seeded), even if
    /// the file header yielded no dimensions, so edits don't repeatedly miss
    /// the zero-SQLite fast path.
    pub dimensions_probed_ids: HashSet<i64>,
    pub recipes: HashMap<PathBuf, RecipeEntry>,
    /// Asset IDs whose develop recipes have been loaded or seeded into `recipes`.
    pub recipes_loaded_ids: HashSet<i64>,
}

/// Callback invoked when the preview page triggers an interactive edit action.
pub type PreviewActionCallback = Arc<dyn Fn(PreviewAction) + Send + Sync>;

#[derive(Default)]
struct SseBroadcastState {
    clients: Vec<TcpStream>,
    broadcast_active: bool,
    broadcast_pending: bool,
}

type MapPreviewCache = HashMap<(String, u64), Arc<Vec<u8>>>;

/// Shared state for a running preview server instance.
pub struct PreviewServerState {
    pub library_root: PathBuf,
    pub port: u16,
    pub token: String,
    pub pipeline: RenderPipeline,
    pub snapshot: Mutex<Arc<PreviewSnapshot>>,
    sse_state: Mutex<SseBroadcastState>,
    pub on_action: PreviewActionCallback,
    pub shutdown: Arc<AtomicBool>,
    active_connections: AtomicUsize,
    render_slots: (Mutex<usize>, Condvar),
    map_cache_db: Option<PathBuf>,
    fallback_map_cache_dir: Mutex<Option<tempfile::TempDir>>,
    map_preview_cache: Mutex<MapPreviewCache>,
    asset_jpeg_cache: Mutex<AssetJpegCache>,
    update_seq: AtomicU64,
    snapshot_rev: AtomicU64,
}

struct RenderSlotGuard<'a> {
    slots: &'a (Mutex<usize>, Condvar),
}

impl<'a> RenderSlotGuard<'a> {
    fn acquire(state: &'a PreviewServerState) -> Option<Self> {
        let (lock, cv) = &state.render_slots;
        let mut active = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *active >= MAX_CONCURRENT_PREVIEW_RENDERS {
            if state.shutdown.load(Ordering::Acquire) {
                return None;
            }
            let (guard, _) = cv
                .wait_timeout(active, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner());
            active = guard;
        }
        if state.shutdown.load(Ordering::Acquire) {
            return None;
        }
        *active += 1;
        Some(Self {
            slots: &state.render_slots,
        })
    }
}

impl Drop for RenderSlotGuard<'_> {
    fn drop(&mut self) {
        let (lock, cv) = self.slots;
        let mut active = lock.lock().unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
        cv.notify_one();
    }
}

impl PreviewServerState {
    /// Creates a preview server state with a lightweight media snapshot
    /// (zero disk/SQLite I/O on the UI thread), optionally pre-seeded with
    /// already-known `asset_paths` so initial `/asset/{id}` requests never 404;
    /// call [`Self::update_story_async`] immediately to populate dimensions and
    /// recipes on a background worker.
    pub fn new_lightweight(
        library_root: PathBuf,
        port: u16,
        pipeline: RenderPipeline,
        site: SiteConfig,
        story: Story,
        initial: PreviewInitialData,
        on_action: PreviewActionCallback,
    ) -> Result<Arc<Self>> {
        let token = generate_csprng_token()?;
        let dimensions_probed_ids: HashSet<i64> =
            initial.asset_dimensions.keys().copied().collect();
        let (recipes, recipes_loaded_ids) = match initial.recipes {
            Some(map) => (map, initial.asset_paths.keys().copied().collect()),
            None => (HashMap::new(), HashSet::new()),
        };
        let snapshot = PreviewSnapshot {
            rev: 0,
            site,
            story,
            asset_paths: initial.asset_paths,
            asset_dimensions: initial.asset_dimensions,
            dimensions_probed_ids,
            recipes,
            recipes_loaded_ids,
        };
        Ok(Arc::new(Self {
            library_root,
            port,
            token,
            pipeline,
            snapshot: Mutex::new(Arc::new(snapshot)),
            sse_state: Mutex::new(SseBroadcastState::default()),
            on_action,
            shutdown: Arc::new(AtomicBool::new(false)),
            active_connections: AtomicUsize::new(0),
            render_slots: (Mutex::new(0), Condvar::new()),
            map_cache_db: initial.map_cache_db,
            fallback_map_cache_dir: Mutex::new(None),
            map_preview_cache: Mutex::new(HashMap::new()),
            asset_jpeg_cache: Mutex::new(AssetJpegCache::default()),
            update_seq: AtomicU64::new(0),
            snapshot_rev: AtomicU64::new(0),
        }))
    }

    pub fn new(
        library_root: PathBuf,
        port: u16,
        pipeline: RenderPipeline,
        site: SiteConfig,
        story: Story,
        on_action: PreviewActionCallback,
    ) -> Result<Arc<Self>> {
        let token = generate_csprng_token()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut snapshot =
            build_preview_snapshot(&library_root, &pipeline, &shutdown, site, story, None)?;
        snapshot.rev = 1;
        Ok(Arc::new(Self {
            library_root,
            port,
            token,
            pipeline,
            snapshot: Mutex::new(Arc::new(snapshot)),
            sse_state: Mutex::new(SseBroadcastState::default()),
            on_action,
            shutdown,
            active_connections: AtomicUsize::new(0),
            render_slots: (Mutex::new(0), Condvar::new()),
            map_cache_db: None,
            fallback_map_cache_dir: Mutex::new(None),
            map_preview_cache: Mutex::new(HashMap::new()),
            asset_jpeg_cache: Mutex::new(AssetJpegCache::default()),
            update_seq: AtomicU64::new(0),
            snapshot_rev: AtomicU64::new(1),
        }))
    }

    /// Replaces the active story/site snapshot synchronously and notifies all
    /// connected SSE preview clients to reload cleanly.
    pub fn update_story(&self, site: SiteConfig, story: Story) -> Result<()> {
        let seq = self.update_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let prev_dims = self
            .snapshot
            .lock()
            .ok()
            .map(|s| s.asset_dimensions.clone());
        let mut next = build_preview_snapshot(
            &self.library_root,
            &self.pipeline,
            &self.shutdown,
            site,
            story,
            prev_dims.as_ref(),
        )?;
        let swapped = if let Ok(mut guard) = self.snapshot.lock() {
            if self.update_seq.load(Ordering::Acquire) == seq {
                let next_rev = self.snapshot_rev.fetch_add(1, Ordering::AcqRel) + 1;
                next.rev = next_rev;
                *guard = Arc::new(next);
                true
            } else {
                false
            }
        } else {
            false
        };
        if swapped {
            self.broadcast_reload();
        }
        Ok(())
    }

    /// Seeds newly added asset paths, dimensions, and recipes into the current
    /// snapshot in memory so subsequent [`Self::update_story_async`] calls can
    /// stay on the instant zero-SQLite fast path.
    pub fn seed_assets(
        &self,
        asset_paths: &HashMap<i64, PathBuf>,
        asset_dimensions: &HashMap<i64, (u32, u32)>,
        recipes: Option<&HashMap<PathBuf, RecipeEntry>>,
    ) {
        if let Ok(mut guard) = self.snapshot.lock() {
            let snap = Arc::make_mut(&mut *guard);
            for (&id, path) in asset_paths {
                if let Some(prev_path) = snap.asset_paths.insert(id, path.clone())
                    && prev_path != *path
                {
                    snap.recipes.remove(&prev_path);
                    snap.recipes_loaded_ids.remove(&id);
                }
                if let Some(all_recipes) = recipes {
                    if let Some(entry) = all_recipes.get(path) {
                        snap.recipes.insert(path.clone(), entry.clone());
                    } else {
                        snap.recipes.remove(path);
                    }
                    snap.recipes_loaded_ids.insert(id);
                }
            }
            for (&id, &dims) in asset_dimensions {
                if dims.0 > 0 && dims.1 > 0 {
                    snap.asset_dimensions
                        .entry(id)
                        .and_modify(|prev| {
                            if dims.0.max(dims.1) > prev.0.max(prev.1) {
                                *prev = dims;
                            }
                        })
                        .or_insert(dims);
                    snap.dimensions_probed_ids.insert(id);
                }
            }
        }
    }

    /// Replaces the active story/site snapshot asynchronously on `compio`'s
    /// blocking pool so the UI thread never blocks on SQLite, EXIF header
    /// reads, or SSE TCP writes.
    ///
    /// Fast path: when every asset referenced by `story` already has its path,
    /// dimensions, and recipe state known in memory, swaps `site` and `story`
    /// immediately without querying SQLite or reading headers from disk.
    pub fn update_story_async(self: &Arc<Self>, site: SiteConfig, story: Story) {
        let seq = self.update_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let state = Arc::clone(self);
        compio::runtime::spawn(async move {
            let _ = compio::runtime::spawn_blocking(move || {
                if state.shutdown.load(Ordering::Acquire)
                    || state.update_seq.load(Ordering::Acquire) != seq
                {
                    return;
                }
                let referenced_ids: Vec<i64> = story
                    .referenced_asset_entries()
                    .into_iter()
                    .map(|(id, _, _)| id)
                    .collect();

                // Fast path: all referenced assets already have paths, dimensions,
                // and recipe coverage in memory.
                let fast_swapped = if let Ok(mut guard) = state.snapshot.lock() {
                    if !state.shutdown.load(Ordering::Acquire)
                        && state.update_seq.load(Ordering::Acquire) == seq
                        && referenced_ids.iter().all(|id| {
                            guard.asset_paths.contains_key(id)
                                && guard.dimensions_probed_ids.contains(id)
                                && guard.recipes_loaded_ids.contains(id)
                        })
                    {
                        let next_rev = state.snapshot_rev.fetch_add(1, Ordering::AcqRel) + 1;
                        let snap = Arc::make_mut(&mut *guard);
                        snap.rev = next_rev;
                        snap.site = site.clone();
                        snap.story = story.clone();
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if fast_swapped {
                    state.broadcast_reload();
                    return;
                }

                let prev_dims = state
                    .snapshot
                    .lock()
                    .ok()
                    .map(|s| s.asset_dimensions.clone());
                let Ok(mut next) = build_preview_snapshot(
                    &state.library_root,
                    &state.pipeline,
                    &state.shutdown,
                    site,
                    story,
                    prev_dims.as_ref(),
                ) else {
                    return;
                };
                let swapped = if let Ok(mut guard) = state.snapshot.lock() {
                    if !state.shutdown.load(Ordering::Acquire)
                        && state.update_seq.load(Ordering::Acquire) == seq
                    {
                        // Preserve any decoded dimensions or seeded entries written
                        // concurrently while `build_preview_snapshot` was running.
                        for (&id, &dims) in &guard.asset_dimensions {
                            next.asset_dimensions.entry(id).or_insert(dims);
                            next.dimensions_probed_ids.insert(id);
                        }
                        for (&id, path) in &guard.asset_paths {
                            if let std::collections::hash_map::Entry::Vacant(e) =
                                next.asset_paths.entry(id)
                            {
                                e.insert(path.clone());
                                if let Some(entry) = guard.recipes.get(path) {
                                    next.recipes.insert(path.clone(), entry.clone());
                                }
                                if guard.recipes_loaded_ids.contains(&id) {
                                    next.recipes_loaded_ids.insert(id);
                                }
                            }
                        }
                        let next_rev = state.snapshot_rev.fetch_add(1, Ordering::AcqRel) + 1;
                        next.rev = next_rev;
                        *guard = Arc::new(next);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if swapped {
                    state.broadcast_reload();
                }
            })
            .await;
        })
        .detach();
    }

    pub fn broadcast_reload(&self) {
        // Coalesce concurrent broadcasts so a reload triggered while another
        // thread is writing to SSE clients is never dropped.
        let mut clients = {
            let Ok(mut guard) = self.sse_state.lock() else {
                return;
            };
            if self.shutdown.load(Ordering::Acquire) {
                return;
            }
            if guard.broadcast_active {
                guard.broadcast_pending = true;
                return;
            }
            guard.broadcast_active = true;
            guard.broadcast_pending = false;
            std::mem::take(&mut guard.clients)
        };

        loop {
            clients.retain_mut(|stream| {
                !self.shutdown.load(Ordering::Acquire)
                    && stream.write_all(b"data: reload\n\n").is_ok()
                    && stream.flush().is_ok()
            });

            let Ok(mut guard) = self.sse_state.lock() else {
                for stream in clients {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                return;
            };
            if self.shutdown.load(Ordering::Acquire) {
                guard.broadcast_active = false;
                guard.broadcast_pending = false;
                for stream in clients {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                for stream in std::mem::take(&mut guard.clients) {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                return;
            }

            // Merge any newly connected SSE clients that arrived while flushing.
            let newly_added = std::mem::take(&mut guard.clients);
            clients.extend(newly_added);
            while clients.len() > 16 {
                let old = clients.remove(0);
                let _ = old.shutdown(std::net::Shutdown::Both);
            }

            if guard.broadcast_pending {
                guard.broadcast_pending = false;
                continue;
            }

            guard.clients = clients;
            guard.broadcast_active = false;
            return;
        }
    }

    pub fn close_all_sse(&self) {
        let clients = match self.sse_state.lock() {
            Ok(mut guard) => {
                guard.broadcast_pending = false;
                std::mem::take(&mut guard.clients)
            }
            Err(_) => return,
        };
        for stream in clients {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn generate_csprng_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("OS CSPRNG failed: {e}"))?;
    Ok(hex::encode(bytes))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn build_preview_snapshot(
    library_root: &Path,
    pipeline: &RenderPipeline,
    cancel: &AtomicBool,
    site: SiteConfig,
    story: Story,
    cached_dims: Option<&HashMap<i64, (u32, u32)>>,
) -> Result<PreviewSnapshot> {
    let broker = pipeline.broker();
    let _task = broker.track_task(
        TrackedTaskKind::StoryBuild,
        format!("Story preview snapshot: {}", story.title),
        TaskPriority::UserBatch,
        TrackedTaskStatus::Running,
        None,
    );

    let asset_ids: Vec<i64> = story
        .referenced_asset_entries()
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    let (asset_paths, recipes) = {
        let _io_permit = broker
            .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancel)
            .context("preview snapshot cancelled")?;
        let paths = catalog::stories::resolve_asset_paths(library_root, &asset_ids)?;
        let recipes =
            catalog::load_recipes_for_asset_ids(library_root, &asset_ids).unwrap_or_default();
        (paths, recipes)
    };

    let mut asset_dimensions = HashMap::with_capacity(asset_paths.len());
    let mut to_probe: Vec<(i64, &PathBuf)> = Vec::new();
    for (&id, path) in &asset_paths {
        if let Some(&dims) = cached_dims.and_then(|c| c.get(&id)) {
            asset_dimensions.insert(id, dims);
        } else {
            to_probe.push((id, path));
        }
    }
    for chunk in to_probe.chunks(8) {
        if cancel.load(Ordering::Acquire) {
            bail!("preview snapshot cancelled");
        }
        let _io_permit = broker
            .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, cancel)
            .context("preview snapshot cancelled")?;
        for &(id, path) in chunk {
            if cancel.load(Ordering::Acquire) {
                bail!("preview snapshot cancelled");
            }
            if let Some((w, h)) = read_header_dimensions(path) {
                asset_dimensions.insert(id, (w, h));
            }
        }
    }

    let dimensions_probed_ids: HashSet<i64> = asset_paths.keys().copied().collect();
    let recipes_loaded_ids: HashSet<i64> = asset_paths.keys().copied().collect();
    Ok(PreviewSnapshot {
        rev: 0,
        site,
        story,
        asset_paths,
        asset_dimensions,
        dimensions_probed_ids,
        recipes,
        recipes_loaded_ids,
    })
}

struct ConnectionGuard {
    state: Arc<PreviewServerState>,
}

impl ConnectionGuard {
    fn try_acquire(state: &Arc<PreviewServerState>) -> Option<Self> {
        let mut current = state.active_connections.load(Ordering::Acquire);
        loop {
            if current >= MAX_CONCURRENT_CONNECTIONS {
                return None;
            }
            match state.active_connections.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(Self {
                        state: Arc::clone(state),
                    });
                }
                Err(next) => current = next,
            }
        }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.state.active_connections.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Handle to a running localhost preview server.
pub struct PreviewServerHandle {
    pub addr: SocketAddr,
    pub state: Arc<PreviewServerState>,
}

impl PreviewServerHandle {
    /// Starts a localhost preview server on `127.0.0.1:0` using `compio`'s
    /// blocking pool (no ad-hoc `std::thread::spawn`). Each accepted socket is
    /// handled concurrently up to [`MAX_CONCURRENT_CONNECTIONS`] so slow RAW
    /// decodes or video streams never head-of-line block CSS, SSE, or actions.
    pub fn start_on_compio(
        library_root: PathBuf,
        pipeline: RenderPipeline,
        site: SiteConfig,
        story: Story,
        initial: PreviewInitialData,
        on_action: PreviewActionCallback,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .context("cannot bind localhost story preview server")?;
        let addr = listener.local_addr()?;
        let needs_hydration = story
            .referenced_asset_entries()
            .into_iter()
            .any(|(id, _, _)| {
                !initial.asset_paths.contains_key(&id)
                    || !initial.asset_dimensions.contains_key(&id)
                    || initial.recipes.is_none()
            });
        let state = PreviewServerState::new_lightweight(
            library_root,
            addr.port(),
            pipeline,
            site.clone(),
            story.clone(),
            initial,
            on_action,
        )?;
        // Trigger an asynchronous hydration pass if any referenced asset lacks
        // a path, cached dimensions, or loaded recipe state; otherwise the
        // pre-seeded snapshot is already complete and avoids an immediate reload.
        if needs_hydration {
            state.update_story_async(site, story);
        }

        let listener = Arc::new(listener);
        let accept_state = Arc::clone(&state);
        compio::runtime::spawn(async move {
            loop {
                if accept_state.shutdown.load(Ordering::Acquire) {
                    break;
                }
                let l = Arc::clone(&listener);
                let accepted = compio::runtime::spawn_blocking(move || l.accept()).await;
                if accept_state.shutdown.load(Ordering::Acquire) {
                    break;
                }
                let Ok(Ok((mut stream, _))) = accepted else {
                    compio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                if accept_state.shutdown.load(Ordering::Acquire) {
                    break;
                }
                let Some(guard) = ConnectionGuard::try_acquire(&accept_state) else {
                    // Best-effort non-blocking 503 so the compio UI event loop
                    // never stalls on a slow peer.
                    let _ = stream.set_nonblocking(true);
                    let _ = write_response(
                        &mut stream,
                        "503 Service Unavailable",
                        "text/plain",
                        b"Too Many Connections",
                    );
                    continue;
                };
                let conn_state = Arc::clone(&accept_state);
                compio::runtime::spawn(async move {
                    let _ = compio::runtime::spawn_blocking(move || {
                        let _guard = guard;
                        handle_connection(stream, &conn_state);
                    })
                    .await;
                })
                .detach();
            }
            accept_state.close_all_sse();
        })
        .detach();

        Ok(Self { addr, state })
    }

    /// Returns the URL to load in `winio::WebView` or an external browser.
    pub fn story_url(&self) -> String {
        let slug = self
            .state
            .snapshot
            .lock()
            .map(|s| s.story.slug.clone())
            .unwrap_or_else(|_| "story".to_owned());
        format!(
            "http://127.0.0.1:{}/{}/story/{slug}/",
            self.addr.port(),
            self.state.token
        )
    }

    /// Seeds newly added asset paths, dimensions, and recipes into the preview
    /// server's in-memory snapshot so `update_story_async` takes its fast path.
    pub fn seed_assets(
        &self,
        asset_paths: &HashMap<i64, PathBuf>,
        asset_dimensions: &HashMap<i64, (u32, u32)>,
        recipes: Option<&HashMap<PathBuf, RecipeEntry>>,
    ) {
        self.state
            .seed_assets(asset_paths, asset_dimensions, recipes);
    }

    /// Updates the story snapshot asynchronously without blocking the caller.
    pub fn update_story_async(&self, site: SiteConfig, story: Story) {
        self.state.update_story_async(site, story);
    }

    /// Stops the accept loop, cancels in-flight renders, and closes SSE streams.
    pub fn shutdown(&self) {
        self.state.shutdown.store(true, Ordering::Release);
        self.state.render_slots.1.notify_all();
        self.state.close_all_sse();
        // Wake blocking `accept()` immediately.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
    }
}

impl Drop for PreviewServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ParsedHttpRequest {
    method: String,
    target: String,
    host: Option<String>,
    origin: Option<String>,
    sec_fetch_site: Option<String>,
    content_type: Option<String>,
    range: Option<String>,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest> {
    let deadline = Instant::now() + REQUEST_READ_DEADLINE;
    let mut raw = Vec::with_capacity(1024);
    let mut buf = [0u8; 2048];
    let header_end;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("HTTP request read timed out");
        }
        stream.set_read_timeout(Some(remaining))?;
        let n = stream.read(&mut buf)?;
        if n == 0 {
            bail!("unexpected EOF while reading HTTP request");
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = find_double_crlf(&raw) {
            header_end = pos;
            break;
        }
        if raw.len() > MAX_HEADER_BYTES {
            bail!("HTTP header exceeds limit");
        }
    }

    let header_text =
        std::str::from_utf8(&raw[..header_end]).context("HTTP request headers must be UTF-8")?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().context("missing HTTP request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().context("missing HTTP method")?.to_owned();
    let target = parts.next().context("missing HTTP target")?.to_owned();

    let mut content_length: Option<usize> = None;
    let mut host: Option<String> = None;
    let mut origin: Option<String> = None;
    let mut sec_fetch_site: Option<String> = None;
    let mut content_type: Option<String> = None;
    let mut range: Option<String> = None;

    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let key = name.trim();
        let val = value.trim();
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                bail!("duplicate Content-Length header");
            }
            content_length = Some(val.parse::<usize>().context("invalid Content-Length")?);
        } else if key.eq_ignore_ascii_case("transfer-encoding") {
            bail!("Transfer-Encoding is not supported on local preview server");
        } else if key.eq_ignore_ascii_case("host") {
            if host.is_some() {
                bail!("duplicate Host header");
            }
            host = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("origin") {
            if origin.is_some() {
                bail!("duplicate Origin header");
            }
            origin = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("sec-fetch-site") {
            if sec_fetch_site.is_some() {
                bail!("duplicate Sec-Fetch-Site header");
            }
            sec_fetch_site = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("content-type") {
            if content_type.is_some() {
                bail!("duplicate Content-Type header");
            }
            content_type = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("range") {
            range = Some(val.to_owned());
        }
    }

    let content_length = content_length.unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        bail!("HTTP body exceeds limit");
    }

    let body_start = header_end + 4;
    let mut body = Vec::with_capacity(content_length);
    if raw.len() > body_start {
        let already = &raw[body_start..];
        let take = already.len().min(content_length);
        body.extend_from_slice(&already[..take]);
    }
    while body.len() < content_length {
        let remaining_time = deadline.saturating_duration_since(Instant::now());
        if remaining_time.is_zero() {
            bail!("HTTP body read timed out");
        }
        stream.set_read_timeout(Some(remaining_time))?;
        let remaining = content_length - body.len();
        let to_read = remaining.min(buf.len());
        let n = stream.read(&mut buf[..to_read])?;
        if n == 0 {
            bail!("unexpected EOF before Content-Length bytes received");
        }
        body.extend_from_slice(&buf[..n]);
    }

    Ok(ParsedHttpRequest {
        method,
        target,
        host,
        origin,
        sec_fetch_site,
        content_type,
        range,
        body,
    })
}

fn find_double_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|w| w == b"\r\n\r\n")
}

fn is_allowed_host(host: Option<&str>, port: u16) -> bool {
    let Some(host) = host else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}")
}

fn is_allowed_same_origin(origin: Option<&str>, sec_fetch_site: Option<&str>, port: u16) -> bool {
    if origin.is_none() && sec_fetch_site.is_none() {
        return false;
    }
    if let Some(origin) = origin {
        let o = origin.to_ascii_lowercase();
        let allowed =
            o == format!("http://127.0.0.1:{port}") || o == format!("http://localhost:{port}");
        if !allowed {
            return false;
        }
    }
    if let Some(sfs) = sec_fetch_site
        && !sfs.eq_ignore_ascii_case("same-origin")
    {
        return false;
    }
    true
}

/// Handles one localhost HTTP preview connection (exposed for unit tests).
pub fn handle_connection(mut stream: TcpStream, state: &Arc<PreviewServerState>) {
    let _ = stream.set_write_timeout(Some(RESPONSE_WRITE_TIMEOUT));

    let Ok(req) = read_http_request(&mut stream) else {
        let _ = write_response(&mut stream, "400 Bad Request", "text/plain", b"Bad Request");
        return;
    };

    // Guard against DNS rebinding: require Host == 127.0.0.1:<port> or localhost:<port>.
    if !is_allowed_host(req.host.as_deref(), state.port) {
        let _ = write_response(&mut stream, "403 Forbidden", "text/plain", b"Invalid Host");
        return;
    }

    let (path, query) = req
        .target
        .split_once('?')
        .unwrap_or((req.target.as_str(), ""));
    let Some(after_slash) = path.strip_prefix('/') else {
        let _ = write_response(&mut stream, "403 Forbidden", "text/plain", b"Forbidden");
        return;
    };
    let (token_seg, rest) = match after_slash.find('/') {
        Some(idx) => (&after_slash[..idx], &after_slash[idx..]),
        None => (after_slash, ""),
    };
    if !constant_time_eq(token_seg.as_bytes(), state.token.as_bytes()) {
        let _ = write_response(&mut stream, "403 Forbidden", "text/plain", b"Forbidden");
        return;
    }

    match (req.method.as_str(), rest) {
        ("GET", "/events") => {
            let client_rev = parse_query_u64(query, "rev");
            let header = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Cache-Control: no-cache\r\n",
                "Referrer-Policy: no-referrer\r\n",
                "X-Content-Type-Options: nosniff\r\n",
                "Cross-Origin-Resource-Policy: same-origin\r\n",
                "Connection: keep-alive\r\n\r\n",
                ": connected\n\n"
            );
            if stream.write_all(header.as_bytes()).is_ok() && stream.flush().is_ok() {
                let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
                let mut observed_rev = client_rev;
                loop {
                    let current_rev = {
                        let Ok(mut sse) = state.sse_state.lock() else {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                            return;
                        };
                        if state.shutdown.load(Ordering::Acquire) {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                            return;
                        }
                        let rev = state.snapshot_rev.load(Ordering::Acquire);
                        if observed_rev.is_none_or(|seen| seen == rev) {
                            if sse.clients.len() >= 16 {
                                let old = sse.clients.remove(0);
                                let _ = old.shutdown(std::net::Shutdown::Both);
                            }
                            sse.clients.push(stream);
                            return;
                        }
                        rev
                    };
                    if stream.write_all(b"data: reload\n\n").is_err() || stream.flush().is_err() {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        return;
                    }
                    observed_rev = Some(current_rev);
                }
            }
        }
        ("POST", "/action") => {
            if !is_allowed_same_origin(
                req.origin.as_deref(),
                req.sec_fetch_site.as_deref(),
                state.port,
            ) {
                let _ = write_response(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    b"{\"ok\":false}",
                );
                return;
            }
            let is_json = req.content_type.as_deref().is_some_and(|ct| {
                ct.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            });
            if !is_json {
                let _ = write_response(
                    &mut stream,
                    "415 Unsupported Media Type",
                    "application/json",
                    b"{\"ok\":false}",
                );
                return;
            }
            match serde_json::from_slice::<PreviewAction>(&req.body) {
                Ok(action) => {
                    (state.on_action)(action);
                    let _ =
                        write_response(&mut stream, "200 OK", "application/json", b"{\"ok\":true}");
                }
                Err(_) => {
                    let _ = write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        b"{\"ok\":false}",
                    );
                }
            }
        }
        ("GET", "/assets/style.css") => {
            let _ = write_response_with_cache(
                &mut stream,
                "200 OK",
                "text/css; charset=utf-8",
                CACHE_CONTROL_IMMUTABLE,
                STORY_CSS.as_bytes(),
            );
        }
        ("GET", "/assets/lightbox.js") => {
            let _ = write_response_with_cache(
                &mut stream,
                "200 OK",
                "application/javascript; charset=utf-8",
                CACHE_CONTROL_IMMUTABLE,
                LIGHTBOX_JS.as_bytes(),
            );
        }
        ("GET", "/assets/story-client.js") => {
            let _ = write_response_with_cache(
                &mut stream,
                "200 OK",
                "application/javascript; charset=utf-8",
                CACHE_CONTROL_IMMUTABLE,
                STORY_CLIENT_JS.as_bytes(),
            );
        }
        ("GET", p) if p.starts_with("/story/") || p == "/index.html" => {
            let html = render_preview_html(state);
            let _ = write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
            );
        }
        ("GET", p) if p.starts_with("/asset/") => {
            let id_str = &p["/asset/".len()..];
            let Ok(asset_id) = id_str.parse::<i64>() else {
                let _ = write_response(&mut stream, "400 Bad Request", "text/plain", b"Bad ID");
                return;
            };
            let max_w = parse_query_u32(query, "w").unwrap_or(960).clamp(200, 2400);
            let req_ver = parse_query_str(query, "v");
            match render_preview_asset_jpeg(state, asset_id, max_w) {
                Ok((bytes, ver)) => {
                    let cache_ctrl = if req_ver.is_some_and(|v| v == format!("{ver:x}")) {
                        CACHE_CONTROL_IMMUTABLE
                    } else {
                        CACHE_CONTROL_NO_STORE
                    };
                    let _ = write_response_with_cache(
                        &mut stream,
                        "200 OK",
                        "image/jpeg",
                        cache_ctrl,
                        &bytes,
                    );
                }
                Err(_) => {
                    let _ =
                        write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found");
                }
            }
        }
        ("GET", p) if p.starts_with("/map-preview/") => {
            let tail = &p["/map-preview/".len()..];
            let req_ver = parse_query_u64(query, "v");
            if let Some(block_id) = tail.strip_suffix(".jpg") {
                match render_preview_map_jpeg(state, block_id) {
                    Ok((bytes, hash)) => {
                        let cache_ctrl = if req_ver == Some(hash) {
                            CACHE_CONTROL_IMMUTABLE
                        } else {
                            CACHE_CONTROL_NO_STORE
                        };
                        let _ = write_response_with_cache(
                            &mut stream,
                            "200 OK",
                            "image/jpeg",
                            cache_ctrl,
                            &bytes,
                        );
                    }
                    Err(_) => {
                        let _ = write_response(
                            &mut stream,
                            "404 Not Found",
                            "text/plain",
                            b"Not Found",
                        );
                    }
                }
            } else if let Some(block_id) = tail.strip_suffix(".geojson") {
                match render_preview_map_geojson(state, block_id) {
                    Ok((json, hash)) => {
                        let cache_ctrl = if req_ver == Some(hash) {
                            CACHE_CONTROL_IMMUTABLE
                        } else {
                            CACHE_CONTROL_NO_STORE
                        };
                        let _ = write_response_with_cache(
                            &mut stream,
                            "200 OK",
                            "application/json; charset=utf-8",
                            cache_ctrl,
                            json.as_bytes(),
                        );
                    }
                    Err(_) => {
                        let _ = write_response(
                            &mut stream,
                            "404 Not Found",
                            "text/plain",
                            b"Not Found",
                        );
                    }
                }
            } else {
                let _ = write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found");
            }
        }
        ("GET", p) if p.starts_with("/story-file/") => {
            let rel = &p["/story-file/".len()..];
            serve_story_attachment(&mut stream, state, rel, req.range.as_deref());
        }
        _ => {
            let _ = write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found");
        }
    }
}

fn parse_query_str<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn parse_query_u64(query: &str, key: &str) -> Option<u64> {
    parse_query_str(query, key)?.parse::<u64>().ok()
}

fn parse_query_u32(query: &str, key: &str) -> Option<u32> {
    parse_query_str(query, key)?.parse::<u32>().ok()
}

fn render_preview_html(state: &PreviewServerState) -> String {
    let snap = match state.snapshot.lock() {
        Ok(guard) => Arc::clone(&*guard),
        Err(_) => return "<html><body>Preview unavailable</body></html>".to_owned(),
    };
    let prefix = format!("/{}", state.token);
    let mut media = ResolvedStoryMedia::default();

    let asset_recipe_ver = |asset_id: i64| -> u64 {
        let recipe = snap
            .asset_paths
            .get(&asset_id)
            .and_then(|p| snap.recipes.get(p))
            .map(|e| &e.recipe);
        recipe_version_hash(recipe)
    };

    let make_photo = |asset_id: i64, is_cover: bool| -> ResolvedPhoto {
        let known_dims = snap
            .asset_dimensions
            .get(&asset_id)
            .copied()
            .filter(|&(w, h)| w > 0 && h > 0);
        let (w, h) = known_dims.unwrap_or((1500, 1000));
        let ver = asset_recipe_ver(asset_id);
        let target_boxes: &[u32] = if is_cover {
            &[1200, 2400]
        } else {
            &[960, 1800]
        };
        let mut entries: Vec<(u32, u32)> = Vec::new();
        for &req_box in target_boxes {
            // `render_preview_asset_jpeg` fits within `(req_box, req_box)` without
            // upscaling, so advertise the true rendered width for portrait/small images
            // and collapse duplicate tiers when the source is smaller than `req_box`.
            let (actual_w, clamped_box) = if let Some((sw, sh)) = known_dims {
                let long_edge = sw.max(sh);
                let eff_box = req_box.min(long_edge).clamp(200, 2400);
                let rw = if sw >= sh {
                    sw.min(eff_box)
                } else {
                    ((u64::from(sw) * u64::from(sh.min(eff_box))) / u64::from(sh)).max(1) as u32
                };
                (rw, eff_box)
            } else {
                (req_box, req_box)
            };
            if entries.last().is_none_or(|&(prev_w, _)| actual_w > prev_w) {
                entries.push((actual_w, clamped_box));
            }
        }
        let jpeg_srcset = entries
            .iter()
            .map(|&(actual_w, req_box)| {
                format!("{prefix}/asset/{asset_id}?w={req_box}&v={ver:x} {actual_w}w")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let fallback_box = if is_cover {
            entries.last().map(|&(_, b)| b).unwrap_or(2400)
        } else {
            known_dims
                .map(|(sw, sh)| 1400u32.min(sw.max(sh)).clamp(200, 2400))
                .unwrap_or(1400)
        };
        let lightbox_box = known_dims
            .map(|(sw, sh)| 2400u32.min(sw.max(sh)).clamp(200, 2400))
            .unwrap_or(2400);
        ResolvedPhoto {
            width: w,
            height: h,
            fallback_src: format!("{prefix}/asset/{asset_id}?w={fallback_box}&v={ver:x}"),
            jpeg_srcset,
            avif_srcset: None,
            lightbox_href: format!("{prefix}/asset/{asset_id}?w={lightbox_box}&v={ver:x}"),
        }
    };

    let mut full_bleed_assets: HashSet<i64> = HashSet::new();
    for block in &snap.story.blocks {
        if let StoryBlock::PhotoGroup {
            layout: super::PhotoGroupLayout::FullBleed,
            items,
            ..
        } = block
        {
            for item in items {
                if let StoryMediaRef::LibraryAsset { asset_id } = item.media {
                    full_bleed_assets.insert(asset_id);
                }
            }
        }
    }

    if let Some(cover_id) = snap.story.cover_asset_id {
        media.cover = Some(make_photo(cover_id, true));
    }
    for block in &snap.story.blocks {
        match block {
            StoryBlock::PhotoGroup { items, .. } => {
                for item in items {
                    if let StoryMediaRef::LibraryAsset { asset_id } = item.media {
                        let is_hi_res = full_bleed_assets.contains(&asset_id);
                        media
                            .photos
                            .entry(item.media.clone())
                            .or_insert_with(|| make_photo(asset_id, is_hi_res));
                    } else if let StoryMediaRef::StoryFile { relative_path } = &item.media {
                        let enc_rel = encode_url_path(relative_path);
                        media
                            .photos
                            .entry(item.media.clone())
                            .or_insert_with(|| ResolvedPhoto {
                                width: 1500,
                                height: 1000,
                                fallback_src: format!("{prefix}/story-file/{enc_rel}"),
                                jpeg_srcset: String::new(),
                                avif_srcset: None,
                                lightbox_href: format!("{prefix}/story-file/{enc_rel}"),
                            });
                    }
                }
            }
            StoryBlock::Map {
                id,
                mode,
                cached_route,
                ..
            } => {
                let story_theme = snap.story.effective_theme(&snap.site);
                let mut resolved_map = ResolvedMap {
                    snapshot_src: None,
                    route_geojson_url: None,
                };
                if let Some(route) = cached_route {
                    let mut h = DefaultHasher::new();
                    route.computed_at.hash(&mut h);
                    route.geojson_relative_path.hash(&mut h);
                    let route_ver = h.finish();
                    let enc_geo = encode_url_path(&route.geojson_relative_path);
                    resolved_map.route_geojson_url =
                        Some(format!("{prefix}/story-file/{enc_geo}?v={route_ver:x}"));
                    let cached_theme = route.snapshot_theme.unwrap_or(super::StoryTheme::Dark);
                    if cached_theme == story_theme
                        && let Ok(dir) =
                            story_attachments_dir(&state.library_root, &snap.story.uuid)
                        && resolve_safe_story_attachment(&dir, &format!("maps/{id}.jpg")).is_ok()
                    {
                        resolved_map.snapshot_src =
                            Some(format!("{prefix}/story-file/maps/{id}.jpg?v={route_ver:x}"));
                    }
                }
                if resolved_map.snapshot_src.is_none() {
                    let (pts, stops) = extract_map_preview_geometry(mode, cached_route.as_ref());
                    if !pts.is_empty() || !stops.is_empty() || cached_route.is_some() {
                        let hash = map_geometry_hash(
                            &pts,
                            &stops,
                            story_theme,
                            cached_route.as_ref().map(|r| r.computed_at.as_str()),
                        );
                        resolved_map.snapshot_src =
                            Some(format!("{prefix}/map-preview/{id}.jpg?v={hash}"));
                        if resolved_map.route_geojson_url.is_none() {
                            resolved_map.route_geojson_url =
                                Some(format!("{prefix}/map-preview/{id}.geojson?v={hash}"));
                        }
                    }
                }
                media.maps.insert(id.clone(), resolved_map);
            }
            StoryBlock::Video {
                id, source, poster, ..
            } => {
                let poster_src = poster.as_ref().map(|p| match p {
                    StoryMediaRef::LibraryAsset { asset_id } => {
                        let ver = asset_recipe_ver(*asset_id);
                        format!("{prefix}/asset/{asset_id}?w=1200&v={ver:x}")
                    }
                    StoryMediaRef::StoryFile { relative_path } => {
                        let enc_rel = encode_url_path(relative_path);
                        format!("{prefix}/story-file/{enc_rel}")
                    }
                });
                if let VideoSource::Local {
                    media: StoryMediaRef::StoryFile { relative_path },
                    ..
                } = source
                {
                    let enc_rel = encode_url_path(relative_path);
                    media.videos.insert(
                        id.clone(),
                        ResolvedVideo {
                            src: format!("{prefix}/story-file/{enc_rel}"),
                            mime_type: video_mime_type(Path::new(relative_path)).to_owned(),
                            poster_src,
                            aspect_ratio: None,
                        },
                    );
                } else if let Some(poster_src) = poster_src {
                    media.videos.insert(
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
            StoryBlock::Heading { .. } | StoryBlock::Text { .. } => {}
        }
    }

    render_story_html(
        &snap.site,
        &snap.story,
        &[],
        &media,
        &RenderTarget::Preview {
            base_prefix: prefix,
            rev: snap.rev,
        },
    )
}

fn recipe_version_hash(recipe: Option<&catalog::DevelopRecipe>) -> u64 {
    let Ok(identity) = render_identity_for_recipe(recipe) else {
        return 0;
    };
    let mut h = DefaultHasher::new();
    identity.hash(&mut h);
    h.finish()
}

fn render_preview_asset_jpeg(
    state: &PreviewServerState,
    asset_id: i64,
    max_width: u32,
) -> Result<(Arc<Vec<u8>>, u64)> {
    if state.shutdown.load(Ordering::Acquire) {
        bail!("preview server shutting down");
    }
    let (path, recipe) = {
        let snap = state
            .snapshot
            .lock()
            .map_err(|_| anyhow::anyhow!("preview lock poisoned"))?;
        let path = snap
            .asset_paths
            .get(&asset_id)
            .cloned()
            .context("asset not in preview story")?;
        let recipe = snap.recipes.get(&path).map(|e| e.recipe.clone());
        (path, recipe)
    };

    let identity = render_identity_for_recipe(recipe.as_ref())?;
    let mut hasher = DefaultHasher::new();
    identity.hash(&mut hasher);
    let recipe_ver = hasher.finish();
    let cache_key = (asset_id, max_width, recipe_ver);

    // Fast path: serve already-encoded preview JPEG bytes directly from RAM
    // without acquiring a render slot or re-encoding on CPU.
    if let Ok(mut cache) = state.asset_jpeg_cache.lock()
        && let Some(hit) = cache.get(cache_key)
    {
        return Ok((hit, recipe_ver));
    }

    let Some(_render_slot) = RenderSlotGuard::acquire(state) else {
        bail!("preview server shutting down");
    };
    // Re-check cache after waiting for a render slot in case a parallel
    // request for the exact same asset just populated it.
    if let Ok(mut cache) = state.asset_jpeg_cache.lock()
        && let Some(hit) = cache.get(cache_key)
    {
        return Ok((hit, recipe_ver));
    }

    let broker = state.pipeline.broker();
    let _task = broker.track_task(
        TrackedTaskKind::StoryBuild,
        format!("Story preview asset {asset_id}"),
        TaskPriority::NearViewport,
        TrackedTaskStatus::Running,
        None,
    );

    let rendered = state
        .pipeline
        .render_with_recipe(
            RenderInvocation {
                path,
                variant: RenderVariant::Preview {
                    max_width,
                    max_height: max_width,
                },
                render_identity: identity,
                recipe: recipe.as_ref(),
                priority: TaskPriority::NearViewport,
                durable_cache_write: true,
            },
            &state.shutdown,
        )
        .map_err(|e| anyhow::anyhow!("preview render failed: {e}"))?;

    let full_dims = rendered.metadata.effective_full_dimensions();
    let (dec_w, dec_h, bytes) = {
        let _cpu_permit = broker
            .acquire(
                ResourceKind::Cpu,
                TaskPriority::NearViewport,
                &state.shutdown,
            )
            .context("preview JPEG encode cancelled")?;
        let rgb = rendered.image.to_rgb8();
        let (dec_w, dec_h) = (rgb.width(), rgb.height());
        let mut bytes = Vec::with_capacity(64 * 1024);
        {
            let mut writer = BufWriter::new(&mut bytes);
            let mut enc = JpegEncoder::new_with_quality(&mut writer, 84);
            enc.encode(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )?;
            writer.flush()?;
        }
        (dec_w, dec_h, bytes)
    };
    let dims_updated = if dec_w > 0
        && dec_h > 0
        && let Ok(mut guard) = state.snapshot.lock()
    {
        let prev = guard.asset_dimensions.get(&asset_id).copied();
        // Prefer the true full-resolution effective dimensions from render
        // metadata so a small preview tier (or previously seeded thumbnail
        // dimensions) can never cap `srcset` / hero cover resolution.
        let (stored_w, stored_h) = if full_dims.0 > 0 && full_dims.1 > 0 {
            full_dims
        } else if dec_w.max(dec_h) >= max_width {
            let prev_long = prev.map_or(2400, |(pw, ph)| pw.max(ph).max(2400));
            let dec_long = dec_w.max(dec_h);
            if dec_long < prev_long {
                let scale = prev_long as f64 / dec_long as f64;
                (
                    ((dec_w as f64 * scale).round() as u32).max(1),
                    ((dec_h as f64 * scale).round() as u32).max(1),
                )
            } else {
                (dec_w, dec_h)
            }
        } else {
            (dec_w, dec_h)
        };
        let needs_update = match prev {
            None => true,
            Some((prev_w, prev_h)) if prev_w > 0 && prev_h > 0 => {
                let prev_ar = prev_w as f64 / prev_h as f64;
                let stored_ar = stored_w as f64 / stored_h as f64;
                let ar_changed = ((stored_ar - prev_ar).abs() / prev_ar) > 0.01;
                let res_upgraded = stored_w.max(stored_h) > prev_w.max(prev_h);
                ar_changed || res_upgraded
            }
            Some(_) => true,
        };
        if needs_update {
            let next_rev = state.snapshot_rev.fetch_add(1, Ordering::AcqRel) + 1;
            let snap = Arc::make_mut(&mut *guard);
            snap.rev = next_rev;
            snap.asset_dimensions.insert(asset_id, (stored_w, stored_h));
            snap.dimensions_probed_ids.insert(asset_id);
            true
        } else {
            false
        }
    } else {
        false
    };
    let bytes = if let Ok(mut cache) = state.asset_jpeg_cache.lock() {
        cache.insert(cache_key, bytes)
    } else {
        Arc::new(bytes)
    };
    if dims_updated {
        state.broadcast_reload();
    }
    Ok((bytes, recipe_ver))
}

fn map_geometry_hash(
    points: &[(f64, f64)],
    stops: &[super::MapStop],
    theme: super::StoryTheme,
    route_tag: Option<&str>,
) -> u64 {
    let mut h = DefaultHasher::new();
    theme.as_str().hash(&mut h);
    route_tag.hash(&mut h);
    for &(lat, lon) in points {
        lat.to_bits().hash(&mut h);
        lon.to_bits().hash(&mut h);
    }
    for s in stops {
        s.label.hash(&mut h);
        s.lat.map(f64::to_bits).hash(&mut h);
        s.lon.map(f64::to_bits).hash(&mut h);
    }
    h.finish()
}

struct MapPreviewGeometry {
    points: Vec<(f64, f64)>,
    stops: Vec<super::MapStop>,
    theme: super::StoryTheme,
    route_tag: Option<String>,
}

fn lookup_preview_map_geometry(
    state: &PreviewServerState,
    block_id: &str,
) -> Result<MapPreviewGeometry> {
    let (story_uuid, story_theme, mode, cached_route) = {
        let snap = state
            .snapshot
            .lock()
            .map_err(|_| anyhow::anyhow!("preview lock poisoned"))?;
        let story_theme = snap.story.effective_theme(&snap.site);
        let found = snap.story.blocks.iter().find_map(|block| {
            if let StoryBlock::Map {
                id,
                mode,
                cached_route,
                ..
            } = block
                && id == block_id
            {
                Some((mode.clone(), cached_route.clone()))
            } else {
                None
            }
        });
        let Some((mode, cached_route)) = found else {
            bail!("map block not found in story");
        };
        (snap.story.uuid.clone(), story_theme, mode, cached_route)
    };

    let (mut pts, mut stops) = extract_map_preview_geometry(&mode, cached_route.as_ref());
    let mut route_tag = None;
    if let Some(route) = &cached_route {
        route_tag = Some(route.computed_at.clone());
        if !route.resolved_stops.is_empty() {
            stops = route.resolved_stops.clone();
        }
        if let Ok(dir) = story_attachments_dir(&state.library_root, &story_uuid)
            && let Ok(geo_path) = resolve_safe_story_attachment(&dir, &route.geojson_relative_path)
            && let Some(snapped_pts) = load_route_points_from_geojson(&geo_path)
        {
            pts = snapped_pts;
        }
    }
    if pts.is_empty() && stops.is_empty() {
        bail!("map block has no geocoded coordinates yet");
    }
    Ok(MapPreviewGeometry {
        points: pts,
        stops,
        theme: story_theme,
        route_tag,
    })
}

fn render_preview_map_geojson(state: &PreviewServerState, block_id: &str) -> Result<(String, u64)> {
    let geom = lookup_preview_map_geometry(state, block_id)?;
    let hash = map_geometry_hash(
        &geom.points,
        &geom.stops,
        geom.theme,
        geom.route_tag.as_deref(),
    );
    Ok((build_route_geojson(&geom.points, &geom.stops), hash))
}

fn render_preview_map_jpeg(
    state: &PreviewServerState,
    block_id: &str,
) -> Result<(Arc<Vec<u8>>, u64)> {
    if state.shutdown.load(Ordering::Acquire) {
        bail!("preview server shutting down");
    }
    let geom = lookup_preview_map_geometry(state, block_id)?;
    let hash = map_geometry_hash(
        &geom.points,
        &geom.stops,
        geom.theme,
        geom.route_tag.as_deref(),
    );
    let key = (block_id.to_owned(), hash);
    if let Ok(cache) = state.map_preview_cache.lock()
        && let Some(cached) = cache.get(&key)
    {
        return Ok((Arc::clone(cached), hash));
    }
    let Some(_render_slot) = RenderSlotGuard::acquire(state) else {
        bail!("preview server shutting down");
    };
    if let Ok(cache) = state.map_preview_cache.lock()
        && let Some(cached) = cache.get(&key)
    {
        return Ok((Arc::clone(cached), hash));
    }
    let broker = state.pipeline.broker();
    let _task = broker.track_task(
        TrackedTaskKind::StoryBuild,
        format!("Story preview map {block_id}"),
        TaskPriority::NearViewport,
        TrackedTaskStatus::Running,
        None,
    );
    let cache_db = if let Some(db) = &state.map_cache_db {
        db.clone()
    } else {
        let mut guard = state
            .fallback_map_cache_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = tempfile::Builder::new()
                .prefix("rekesz-map-preview-")
                .tempdir()
                .ok();
        }
        guard
            .as_ref()
            .map(|d| d.path().join("ambient.sqlite3"))
            .context("cannot allocate temporary map cache directory")?
    };
    let bytes = Arc::new(render_story_map_snapshot_jpeg_bytes(
        &geom.points,
        &geom.stops,
        &cache_db,
        64 * 1024 * 1024,
        crate::map::MapTheme::from(geom.theme),
        None,
        broker,
        &state.shutdown,
    )?);
    if let Ok(mut cache) = state.map_preview_cache.lock() {
        if cache.len() >= 16 {
            cache.clear();
        }
        cache.insert(key, Arc::clone(&bytes));
    }
    Ok((bytes, hash))
}

fn encode_url_path(rel_path: &str) -> String {
    let mut out = String::with_capacity(rel_path.len() + 8);
    for (idx, seg) in rel_path.split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        for b in seg.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn decode_url_rel_path(encoded: &str) -> Result<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                bail!("truncated percent-encoding");
            }
            let hex_str = std::str::from_utf8(&bytes[i + 1..i + 3])
                .context("invalid UTF-8 in percent-encoding")?;
            if !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("invalid hex in percent-encoding");
            }
            let val = u8::from_str_radix(hex_str, 16).context("invalid hex in percent-encoding")?;
            // Reject encoded NUL or path separators to prevent traversal tricks.
            if matches!(val, 0 | b'/' | b'\\') {
                bail!("disallowed percent-encoded byte in story path");
            }
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).context("story path is not valid UTF-8")
}

fn parse_byte_range(header: &str, total_len: u64) -> Option<(u64, u64)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_str, end_str) = first.split_once('-')?;
    if total_len == 0 {
        return None;
    }
    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        Some((start, total_len - 1))
    } else {
        let start: u64 = start_str.parse().ok()?;
        if start >= total_len {
            return None;
        }
        let end = if end_str.is_empty() {
            total_len - 1
        } else {
            end_str.parse::<u64>().ok()?.min(total_len - 1)
        };
        if end < start {
            return None;
        }
        Some((start, end))
    }
}

fn serve_story_attachment(
    stream: &mut TcpStream,
    state: &PreviewServerState,
    raw_relative_path: &str,
    range_header: Option<&str>,
) {
    let Ok(decoded_path) = decode_url_rel_path(raw_relative_path) else {
        let _ = write_response(stream, "403 Forbidden", "text/plain", b"Forbidden");
        return;
    };
    let relative_path = decoded_path.as_str();
    if validate_story_relative_path(relative_path).is_err() {
        let _ = write_response(stream, "403 Forbidden", "text/plain", b"Forbidden");
        return;
    }
    let uuid = match state.snapshot.lock() {
        Ok(snap) => snap.story.uuid.clone(),
        Err(_) => {
            let _ = write_response(stream, "500 Internal Server Error", "text/plain", b"Error");
            return;
        }
    };
    let Ok(dir) = story_attachments_dir(&state.library_root, &uuid) else {
        let _ = write_response(stream, "404 Not Found", "text/plain", b"Not Found");
        return;
    };

    let canon_target = match resolve_safe_story_attachment(&dir, relative_path) {
        Ok(target) => target,
        Err(err) => {
            let msg = format!("{err:#}");
            if msg.contains("symlink") || msg.contains("escapes") {
                let _ = write_response(stream, "403 Forbidden", "text/plain", b"Forbidden");
            } else {
                let _ = write_response(stream, "404 Not Found", "text/plain", b"Not Found");
            }
            return;
        }
    };

    let Ok(mut file) = fs::File::open(&canon_target) else {
        let _ = write_response(stream, "404 Not Found", "text/plain", b"Not Found");
        return;
    };
    let Ok(meta) = file.metadata() else {
        let _ = write_response(stream, "404 Not Found", "text/plain", b"Not Found");
        return;
    };
    if !meta.is_file() {
        let _ = write_response(stream, "404 Not Found", "text/plain", b"Not Found");
        return;
    }
    let total_len = meta.len();

    let content_type = match canon_target
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("geojson" | "json") => "application/json; charset=utf-8",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("ogv") => "video/ogg",
        _ => "application/octet-stream",
    };

    if let Some(range) = range_header {
        let Some((start, end)) = parse_byte_range(range, total_len) else {
            let header = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_len}\r\nContent-Length: 0\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.flush();
            return;
        };
        if file.seek(SeekFrom::Start(start)).is_err() {
            let _ = write_response(stream, "500 Internal Server Error", "text/plain", b"Error");
            return;
        }
        let len = end - start + 1;
        let header = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total_len}\r\nContent-Length: {len}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nConnection: close\r\n\r\n"
        );
        if stream.write_all(header.as_bytes()).is_err() {
            return;
        }
        let mut limited = file.take(len);
        let _ = copy_cancellable(&mut limited, stream, &state.shutdown);
        let _ = stream.flush();
        return;
    }

    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Length: {total_len}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(header.as_bytes()).is_err() {
        return;
    }
    let _ = copy_cancellable(&mut file, stream, &state.shutdown);
    let _ = stream.flush();
}

fn copy_cancellable<R: std::io::Read, W: std::io::Write>(
    reader: &mut R,
    writer: &mut W,
    cancel: &AtomicBool,
) -> std::io::Result<u64> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(total);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(total);
        }
        writer.write_all(&buf[..n])?;
        total += n as u64;
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    write_response_with_cache(stream, status, content_type, CACHE_CONTROL_NO_STORE, body)
}

fn write_response_with_cache(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    cache_control: &str,
    body: &[u8],
) -> std::io::Result<()> {
    // HTML preview pages use `strict-origin-when-cross-origin` so embedded
    // YouTube/Vimeo iframes receive only the origin (`http://127.0.0.1:<port>/`,
    // never the `/<token>/...` path) and avoid YouTube Error 153. Non-HTML
    // responses stay `no-referrer`.
    let referrer_policy = if content_type.starts_with("text/html") {
        "strict-origin-when-cross-origin"
    } else {
        "no-referrer"
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: {cache_control}\r\nReferrer-Policy: {referrer_policy}\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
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

    fn http_exchange(addr: SocketAddr, req: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).unwrap();
        String::from_utf8_lossy(&resp).into_owned()
    }

    fn test_accept_loop(listener: TcpListener, state: Arc<PreviewServerState>) {
        for incoming in listener.incoming() {
            if state.shutdown.load(Ordering::Acquire) {
                break;
            }
            if let Ok(stream) = incoming {
                if state.shutdown.load(Ordering::Acquire) {
                    break;
                }
                handle_connection(stream, &state);
            }
        }
        state.close_all_sse();
    }

    #[test]
    fn preview_server_enforces_token_host_csrf_range_and_renders_media() {
        let lib_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let lib = lib_dir.path();
        initialize_test_catalog(lib).unwrap();

        let p1 = lib.join("trip/p1.jpg");
        fs::create_dir_all(p1.parent().unwrap()).unwrap();
        image::RgbImage::from_pixel(320, 200, image::Rgb([30, 60, 90]))
            .save(&p1)
            .unwrap();
        let id1 = cat_stories::ensure_asset_ids(lib, std::slice::from_ref(&p1)).unwrap()[&p1];

        let mut story = Story::new_draft("Alpok");
        let group = StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            vec![PhotoGroupItem {
                media: StoryMediaRef::LibraryAsset { asset_id: id1 },
                full_row: false,
                caption: None,
                alt: None,
            }],
        );
        let group_id = group.id().to_owned();
        story.cover_asset_id = Some(id1);
        story.blocks.push(group);

        // Attach a sample GeoJSON file to test Range serving.
        let attach_dir = story_attachments_dir(lib, &story.uuid).unwrap();
        fs::create_dir_all(attach_dir.join("routes")).unwrap();
        fs::write(attach_dir.join("routes/demo.geojson"), b"0123456789ABCDEF").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();
        let host = format!("127.0.0.1:{port}");

        let received = Arc::new(Mutex::new(Vec::new()));
        let received_cb = Arc::clone(&received);
        let pipeline = RenderPipeline::with_broker(
            cache_dir.path().to_path_buf(),
            ResourceBroker::new(2, 1, 2),
            4,
        );
        let state = PreviewServerState::new(
            lib.to_path_buf(),
            port,
            pipeline,
            SiteConfig::default(),
            story,
            Arc::new(move |act| {
                received_cb.lock().unwrap().push(act);
            }),
        )
        .unwrap();
        assert_eq!(state.token.len(), 64);

        let srv_state = Arc::clone(&state);
        let handle = std::thread::spawn(move || test_accept_loop(listener, srv_state));
        let tok = &state.token;

        // 1. Wrong Host header (DNS rebinding) is rejected with 403.
        let bad_host = http_exchange(
            addr,
            &format!("GET /{tok}/story/alpok/ HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        );
        assert!(bad_host.starts_with("HTTP/1.1 403 Forbidden"));

        // 2. Wrong token is rejected with 403.
        let forbidden = http_exchange(
            addr,
            &format!("GET /wrongtoken/story/alpok/ HTTP/1.1\r\nHost: {host}\r\n\r\n"),
        );
        assert!(forbidden.starts_with("HTTP/1.1 403 Forbidden"));

        // 3. Valid story HTML loads with preview attributes & security headers.
        let page = http_exchange(
            addr,
            &format!("GET /{tok}/story/alpok/ HTTP/1.1\r\nHost: {host}\r\n\r\n"),
        );
        assert!(page.starts_with("HTTP/1.1 200 OK"));
        assert!(page.contains("Referrer-Policy: strict-origin-when-cross-origin"));
        assert!(forbidden.contains("Referrer-Policy: no-referrer"));
        assert!(page.contains("X-Content-Type-Options: nosniff"));
        // Verify video facade JS sets referrerPolicy before src (prevents YouTube Error 153).
        let rp_pos = crate::stories::assets::STORY_CLIENT_JS
            .find("iframe.referrerPolicy = 'strict-origin-when-cross-origin'")
            .expect("STORY_CLIENT_JS must set iframe.referrerPolicy");
        let src_pos = crate::stories::assets::STORY_CLIENT_JS
            .find("iframe.src = btn.dataset.embedSrc")
            .expect("STORY_CLIENT_JS must assign iframe.src");
        assert!(rp_pos < src_pos);
        assert!(page.contains("data-preview-mode=\"1\""));
        assert!(page.contains("data-preview-rev=\"1\""));
        assert!(page.contains(&format!("/{tok}/asset/{id1}?w=320&amp;v=")));
        assert!(!page.contains("1800w"));
        assert!(page.contains("Cache-Control: no-store"));

        // 3b. SSE endpoint immediately pushes `data: reload` when client rev lags snapshot_rev.
        {
            let mut sse = TcpStream::connect(addr).unwrap();
            sse.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            sse.write_all(
                format!("GET /{tok}/events?rev=0 HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes(),
            )
            .unwrap();
            let mut buf = [0u8; 512];
            let mut seen = String::new();
            while !seen.contains("data: reload") {
                let n = sse.read(&mut buf).unwrap();
                assert!(n > 0, "SSE closed before reload catch-up: {seen}");
                seen.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            assert!(seen.contains(": connected"));
            assert!(seen.contains("data: reload"));
        }

        // 4. On-the-fly JPEG asset endpoint returns valid image/jpeg bytes.
        //    Without a matching `?v=` hash, it emits `no-store` to prevent cache poisoning.
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(
            format!("GET /{tok}/asset/{id1}?w=400 HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes(),
        )
        .unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let split = find_double_crlf(&raw).unwrap();
        let headers = std::str::from_utf8(&raw[..split]).unwrap();
        assert!(headers.contains("image/jpeg"));
        assert!(headers.contains("Cache-Control: no-store"));
        assert_eq!(&raw[split + 4..split + 6], &[0xFF, 0xD8]); // JPEG SOI

        // 4b. Matching versioned request hits the in-memory JPEG cache and gets `immutable`.
        let ver = recipe_version_hash(None);
        let mut s2 = TcpStream::connect(addr).unwrap();
        s2.write_all(
            format!("GET /{tok}/asset/{id1}?w=400&v={ver:x} HTTP/1.1\r\nHost: {host}\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
        let mut raw2 = Vec::new();
        s2.read_to_end(&mut raw2).unwrap();
        let split2 = find_double_crlf(&raw2).unwrap();
        let headers2 = std::str::from_utf8(&raw2[..split2]).unwrap();
        assert!(headers2.contains("Cache-Control: private, max-age=3600, immutable"));
        assert_eq!(&raw[split + 4..], &raw2[split2 + 4..]);
        assert!(state.asset_jpeg_cache.lock().unwrap().total_bytes > 0);

        // 5. HTTP Range request returns 206 Partial Content with exact slice.
        let partial = http_exchange(
            addr,
            &format!(
                "GET /{tok}/story-file/routes/demo.geojson HTTP/1.1\r\nHost: {host}\r\nRange: bytes=4-9\r\n\r\n"
            ),
        );
        assert!(partial.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(partial.contains("Content-Range: bytes 4-9/16"));
        assert!(partial.ends_with("456789"));

        // 6. Cross-origin or non-JSON POST /action is rejected (CSRF protection).
        let payload = format!(
            "{{\"action\":\"toggle_full_row\",\"block_id\":\"{group_id}\",\"item_index\":0}}"
        );
        let csrf = http_exchange(
            addr,
            &format!(
                "POST /{tok}/action HTTP/1.1\r\nHost: {host}\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            ),
        );
        assert!(csrf.starts_with("HTTP/1.1 403 Forbidden"));

        let bad_ct = http_exchange(
            addr,
            &format!(
                "POST /{tok}/action HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            ),
        );
        assert!(bad_ct.starts_with("HTTP/1.1 415 Unsupported Media Type"));

        // 7. Same-origin JSON POST /action dispatches interactive PreviewAction.
        let act_resp = http_exchange(
            addr,
            &format!(
                "POST /{tok}/action HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            ),
        );
        assert!(act_resp.starts_with("HTTP/1.1 200 OK"));
        let acts = received.lock().unwrap();
        assert_eq!(
            acts.as_slice(),
            &[PreviewAction::ToggleFullRow {
                block_id: group_id,
                item_index: 0,
            }]
        );

        state.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(addr);
        handle.join().unwrap();
    }

    #[test]
    fn preview_server_renders_live_map_snapshot_and_geojson_for_uncached_stops() {
        let lib_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let lib = lib_dir.path();
        initialize_test_catalog(lib).unwrap();

        let mut story = Story::new_draft("Map Preview");
        let map_block = StoryBlock::new_road_map(
            vec![
                crate::stories::MapStop {
                    label: "Innsbruck".to_owned(),
                    lat: Some(47.2692),
                    lon: Some(11.4041),
                },
                crate::stories::MapStop {
                    label: "Cortina".to_owned(),
                    lat: Some(46.5405),
                    lon: Some(12.1357),
                },
            ],
            crate::stories::RouteProfile::Driving,
        );
        let map_id = map_block.id().to_owned();
        story.blocks.push(map_block);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();
        let host = format!("127.0.0.1:{port}");

        let pipeline = RenderPipeline::with_broker(
            cache_dir.path().to_path_buf(),
            ResourceBroker::new(2, 1, 2),
            4,
        );
        let state = PreviewServerState::new(
            lib.to_path_buf(),
            port,
            pipeline,
            SiteConfig::default(),
            story,
            Arc::new(|_| {}),
        )
        .unwrap();
        let srv_state = Arc::clone(&state);
        let handle = std::thread::spawn(move || test_accept_loop(listener, srv_state));
        let tok = &state.token;

        // HTML must reference live `/map-preview/<id>.jpg` and `.geojson`, never an empty grey frame.
        let page = http_exchange(
            addr,
            &format!("GET /{tok}/story/map-preview/ HTTP/1.1\r\nHost: {host}\r\n\r\n"),
        );
        assert!(page.contains(&format!("/{tok}/map-preview/{map_id}.jpg")));
        assert!(page.contains(&format!("/{tok}/map-preview/{map_id}.geojson")));

        // Map snapshot JPEG endpoint returns a real JPEG image.
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(
            format!("GET /{tok}/map-preview/{map_id}.jpg HTTP/1.1\r\nHost: {host}\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let split = find_double_crlf(&raw).unwrap();
        let headers = std::str::from_utf8(&raw[..split]).unwrap();
        assert!(headers.contains("image/jpeg"));
        assert_eq!(&raw[split + 4..split + 6], &[0xFF, 0xD8]);

        // GeoJSON endpoint returns valid FeatureCollection.
        let gj = http_exchange(
            addr,
            &format!("GET /{tok}/map-preview/{map_id}.geojson HTTP/1.1\r\nHost: {host}\r\n\r\n"),
        );
        assert!(gj.contains("\"FeatureCollection\""));
        assert!(gj.contains("Innsbruck"));

        state.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(addr);
        handle.join().unwrap();
    }

    #[test]
    fn seed_assets_updates_moved_paths_removes_deleted_recipes_and_decoder_rejects_bad_hex() {
        assert!(decode_url_rel_path("routes/%+5.geojson").is_err());
        assert!(decode_url_rel_path("routes/%2Fsecret.txt").is_err());
        assert!(decode_url_rel_path("routes/%00.txt").is_err());
        assert_eq!(
            decode_url_rel_path("videos/alps%20clip.mp4").unwrap(),
            "videos/alps clip.mp4"
        );

        let lib_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let broker = ResourceBroker::new(2, 1, 2);
        let pipeline = RenderPipeline::with_broker(cache_dir.path().to_path_buf(), broker, 4);
        let p_old = lib_dir.path().join("Old/a.jpg");
        let p_new = lib_dir.path().join("New/a.jpg");
        let recipe = crate::catalog::DevelopRecipe {
            exposure_ev: Some(1.0),
            ..Default::default()
        };
        let entry = RecipeEntry {
            digest: recipe.digest().unwrap(),
            recipe,
        };

        let mut init_paths = HashMap::new();
        init_paths.insert(1, p_old.clone());
        let mut init_recipes = HashMap::new();
        init_recipes.insert(p_old.clone(), entry);
        let state = PreviewServerState::new_lightweight(
            lib_dir.path().to_path_buf(),
            0,
            pipeline,
            SiteConfig::default(),
            Story::new_draft("Seed Test"),
            PreviewInitialData {
                asset_paths: init_paths,
                asset_dimensions: HashMap::new(),
                recipes: Some(init_recipes),
                map_cache_db: None,
            },
            Arc::new(|_| {}),
        )
        .unwrap();

        // Removing a recipe via `seed_assets(..., Some(&empty))` clears the old recipe.
        let empty_recipes = HashMap::new();
        let mut same_paths = HashMap::new();
        same_paths.insert(1, p_old.clone());
        state.seed_assets(&same_paths, &HashMap::new(), Some(&empty_recipes));
        {
            let snap = state.snapshot.lock().unwrap();
            assert!(!snap.recipes.contains_key(&p_old));
            assert!(snap.recipes_loaded_ids.contains(&1));
        }

        // Relocating an asset path with `recipes = None` clears `recipes_loaded_ids`
        // so the server re-hydrates recipes for the new path.
        let mut moved_paths = HashMap::new();
        moved_paths.insert(1, p_new.clone());
        state.seed_assets(&moved_paths, &HashMap::new(), None);
        {
            let snap = state.snapshot.lock().unwrap();
            assert_eq!(snap.asset_paths.get(&1), Some(&p_new));
            assert!(!snap.recipes_loaded_ids.contains(&1));
        }
    }

    #[test]
    fn preview_html_serves_high_resolution_cover_and_wide_body_srcset() {
        let lib_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let broker = ResourceBroker::new(2, 1, 2);
        let pipeline = RenderPipeline::with_broker(cache_dir.path().to_path_buf(), broker, 4);

        let mut story = Story::new_draft("Hi-Res Cover Test");
        story.cover_asset_id = Some(10);
        story.blocks.push(StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            vec![PhotoGroupItem {
                media: StoryMediaRef::LibraryAsset { asset_id: 20 },
                full_row: false,
                caption: None,
                alt: None,
            }],
        ));

        let mut paths = HashMap::new();
        paths.insert(10, lib_dir.path().join("cover.jpg"));
        paths.insert(20, lib_dir.path().join("body.jpg"));
        let mut dims = HashMap::new();
        dims.insert(10, (6000, 4000));
        dims.insert(20, (4000, 3000));

        let state = PreviewServerState::new_lightweight(
            lib_dir.path().to_path_buf(),
            0,
            pipeline,
            SiteConfig::default(),
            story,
            PreviewInitialData {
                asset_paths: paths,
                asset_dimensions: dims,
                recipes: Some(HashMap::new()),
                map_cache_db: None,
            },
            Arc::new(|_| {}),
        )
        .unwrap();

        let html = render_preview_html(&state);
        assert!(
            html.contains("/asset/10?w=2400") && html.contains("2400w"),
            "hero cover must request 2400w high-resolution preview"
        );
        assert!(
            html.contains("/asset/20?w=1800") && html.contains("1800w"),
            "body photo must include 1800w srcset entry for wide layouts"
        );
    }

    #[test]
    fn preview_asset_decode_at_small_tier_does_not_downgrade_high_res_srcset() {
        let lib_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let img_path = lib_dir.path().join("wide.jpg");
        let img = image::RgbImage::from_fn(2400, 1200, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(&img_path).unwrap();

        let broker = ResourceBroker::new(2, 1, 2);
        let pipeline = RenderPipeline::with_broker(cache_dir.path().to_path_buf(), broker, 4);

        let mut story = Story::new_draft("No Downgrade Test");
        story.cover_asset_id = Some(1);
        story.blocks.push(StoryBlock::new_photo_group(
            PhotoGroupLayout::Justified,
            vec![PhotoGroupItem {
                media: StoryMediaRef::LibraryAsset { asset_id: 1 },
                full_row: false,
                caption: None,
                alt: None,
            }],
        ));

        let mut paths = HashMap::new();
        paths.insert(1, img_path);
        // Seed with tiny grid-thumbnail dimensions (320x160): decoding at w=320
        // must STILL upgrade asset_dimensions to the true 2400x1200 source size
        // so the hero cover never stays stuck at 320px.
        let mut stale_thumb_dims = HashMap::new();
        stale_thumb_dims.insert(1, (320, 160));
        let state = PreviewServerState::new_lightweight(
            lib_dir.path().to_path_buf(),
            0,
            pipeline,
            SiteConfig::default(),
            story,
            PreviewInitialData {
                asset_paths: paths,
                asset_dimensions: stale_thumb_dims,
                recipes: Some(HashMap::new()),
                map_cache_db: None,
            },
            Arc::new(|_| {}),
        )
        .unwrap();

        let (_bytes, _ver) = render_preview_asset_jpeg(&state, 1, 320).unwrap();
        let dims = state
            .snapshot
            .lock()
            .unwrap()
            .asset_dimensions
            .get(&1)
            .copied()
            .unwrap();
        assert_eq!(dims, (2400, 1200));

        let html = render_preview_html(&state);
        assert!(html.contains("/asset/1?w=2400") && html.contains("2400w"));
        assert!(html.contains("/asset/1?w=1800") && html.contains("1800w"));
    }
}
