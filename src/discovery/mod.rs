use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crate::{
    metadata::{GeoCoordinate, ImageOrderingMetadata},
    rendering::{RenderMetadata, RenderVariant},
    scheduler::{PromotionCell, ResourceBroker, ResourceKind, TaskPriority},
};

pub type RequestId = u64;

type PendingScans = HashMap<PathBuf, Vec<(u64, PromotionCell)>>;

/// Coordinates directory filesystem scans on the shared [`ResourceBroker`]
/// `DiskIo` pool while supporting in-queue promotion when a queued background
/// directory is selected by the user.
#[derive(Clone)]
pub struct DirectoryScanner {
    broker: ResourceBroker,
    pending: Arc<Mutex<PendingScans>>,
    next_id: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DirectoryScanPriority {
    Background,
    Interactive,
}

impl DirectoryScanPriority {
    pub const fn as_task_priority(self) -> TaskPriority {
        match self {
            Self::Interactive => TaskPriority::Interactive,
            Self::Background => TaskPriority::Speculative,
        }
    }
}

/// A directory scan registered for in-flight priority promotion before being
/// dispatched onto a background worker thread.
pub struct PreparedScan {
    broker: ResourceBroker,
    pending: Arc<Mutex<PendingScans>>,
    path: PathBuf,
    id: u64,
    cell: PromotionCell,
}

impl Drop for PreparedScan {
    fn drop(&mut self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entries) = pending.get_mut(&self.path) {
            entries.retain(|(entry_id, _)| *entry_id != self.id);
            if entries.is_empty() {
                pending.remove(&self.path);
            }
        }
    }
}

impl PreparedScan {
    /// Executes the prepared scan on the shared `DiskIo` pool and returns both
    /// the listing and the highest effective priority observed before or during
    /// the scan (so promotions that arrive while `scan_directory` is running
    /// propagate to subsequent metadata loading and foreground gating).
    pub fn run(
        self,
        pair_preference: RawJpegPreference,
    ) -> Result<(DirectoryScan, DirectoryScanPriority), io::Error> {
        let cancellation = AtomicBool::new(false);
        self.run_cancellable(pair_preference, &cancellation, |_| {})
    }

    /// Executes the prepared scan on the shared `DiskIo` pool, aborting with
    /// [`io::ErrorKind::Interrupted`] if `cancelled` becomes true while waiting
    /// for a permit, and invoking `on_admitted` once the permit is granted.
    pub fn run_cancellable(
        self,
        pair_preference: RawJpegPreference,
        cancelled: &AtomicBool,
        on_admitted: impl FnOnce(DirectoryScanPriority),
    ) -> Result<(DirectoryScan, DirectoryScanPriority), io::Error> {
        let Some((_permit, acquired_priority)) =
            self.broker
                .acquire_promotable(ResourceKind::DiskIo, self.cell.clone(), cancelled)
        else {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "directory scan cancelled",
            ));
        };
        let admitted_priority = if acquired_priority.max(self.cell.get()).is_foreground() {
            DirectoryScanPriority::Interactive
        } else {
            DirectoryScanPriority::Background
        };
        on_admitted(admitted_priority);
        let scan = scan_directory(&self.path, pair_preference)?;
        let effective_task_priority = acquired_priority.max(self.cell.get());
        let effective = if effective_task_priority.is_foreground() {
            DirectoryScanPriority::Interactive
        } else {
            DirectoryScanPriority::Background
        };
        Ok((scan, effective))
    }
}

impl DirectoryScanner {
    pub fn new(broker: ResourceBroker) -> Self {
        Self {
            broker,
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Synchronously registers a scan so [`Self::promote`] calls arriving
    /// before the background worker starts (or while the filesystem read is in
    /// progress) are never lost.
    pub fn prepare_scan(&self, path: PathBuf, priority: DirectoryScanPriority) -> PreparedScan {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let cell = PromotionCell::new(priority.as_task_priority());
        {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending
                .entry(path.clone())
                .or_default()
                .push((id, cell.clone()));
        }
        PreparedScan {
            broker: self.broker.clone(),
            pending: Arc::clone(&self.pending),
            path,
            id,
            cell,
        }
    }

    pub fn promote(&self, path: &Path, priority: DirectoryScanPriority) {
        let target = priority.as_task_priority();
        let promoted = {
            let pending = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.get(path).is_some_and(|entries| {
                let mut changed = false;
                for (_, cell) in entries {
                    changed |= cell.promote(target);
                }
                changed
            })
        };
        if promoted {
            self.broker.notify_pool(ResourceKind::DiskIo);
        }
    }

    pub fn scan(
        &self,
        path: &Path,
        pair_preference: RawJpegPreference,
        priority: DirectoryScanPriority,
    ) -> Result<DirectoryScan, io::Error> {
        self.scan_with_priority(path, pair_preference, priority)
            .map(|(scan, _)| scan)
    }

    pub fn scan_cancellable(
        &self,
        path: &Path,
        pair_preference: RawJpegPreference,
        priority: DirectoryScanPriority,
        cancelled: &AtomicBool,
    ) -> Result<DirectoryScan, io::Error> {
        self.prepare_scan(path.to_path_buf(), priority)
            .run_cancellable(pair_preference, cancelled, |_| {})
            .map(|(scan, _)| scan)
    }

    /// Scans `path` and returns the effective priority at which the scan was
    /// admitted or promoted (reflecting any [`Self::promote`] that occurred
    /// before or during execution).
    pub fn scan_with_priority(
        &self,
        path: &Path,
        pair_preference: RawJpegPreference,
        priority: DirectoryScanPriority,
    ) -> Result<(DirectoryScan, DirectoryScanPriority), io::Error> {
        self.prepare_scan(path.to_path_buf(), priority)
            .run(pair_preference)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NodeId(pub usize);

pub struct DirectoryModel {
    nodes: Vec<DirectoryNode>,
    by_path: HashMap<Arc<Path>, NodeId>,
    root: NodeId,
    next_request: RequestId,
    image_metadata: HashMap<PathBuf, ImageMetadata>,
}

#[derive(Default)]
pub struct ImageMetadata {
    /// Applied recipes are retained independently from decoded-pixel cache
    /// entries, including after the corresponding image is evicted.
    pub renders: HashMap<RenderVariant, RenderMetadata>,
}

pub struct DirectoryNode {
    pub path: Arc<Path>,
    pub name: Arc<str>,
    pub contents: DirectoryContents,
}

pub enum DirectoryContents {
    Unloaded,
    Loading(RequestId),
    Loaded(LoadedDirectory),
    Error(Arc<str>),
}

pub struct LoadedDirectory {
    pub children: Vec<NodeId>,
    pub images: Vec<PathBuf>,
    pub metadata_status: DirectoryMetadataStatus,
    metadata_pending: Vec<PathBuf>,
    ordering_metadata: HashMap<PathBuf, OrderingMetadata>,
    /// Set when the capture-time ordering differs from the on-disk order and
    /// the header's "order by capture time" offer is live. `pub(crate)` so
    /// UI tests can seed it deterministically.
    pub pending_capture_order: Option<Vec<PathBuf>>,
}

#[derive(Clone, Copy, Default)]
struct OrderingMetadata {
    capture_time: Option<std::time::SystemTime>,
    fallback_time: Option<std::time::SystemTime>,
    coordinate: Option<GeoCoordinate>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryMetadataStatus {
    Pending,
    Loading(RequestId),
    Complete,
}

/// The output of the only filesystem operation used to discover a directory.
/// Per-entry metadata can be added later without changing view code.
pub struct DirectoryScan {
    pub directories: Vec<PathBuf>,
    pub images: Vec<PathBuf>,
    /// CR3 → JPEG companion for every pair collapsed by the listing's
    /// RAW/JPEG preference. Empty when the preference retains JPEGs (the
    /// listing already shows them) or when the directory has no pairs.
    /// Learned by the same scan that produced the listing, so pairs are
    /// re-learned automatically whenever a directory is displayed.
    pub companions: HashMap<PathBuf, PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RawJpegPreference {
    #[default]
    Raw,
    Jpeg,
}

impl DirectoryModel {
    pub fn new(root: PathBuf) -> Self {
        let root_path: Arc<Path> = Arc::from(root);
        let root_node = DirectoryNode {
            name: root_path.to_string_lossy().into_owned().into(),
            path: root_path.clone(),
            contents: DirectoryContents::Unloaded,
        };
        Self {
            nodes: vec![root_node],
            by_path: HashMap::from([(root_path, NodeId(0))]),
            root: NodeId(0),
            next_request: 0,
            image_metadata: HashMap::new(),
        }
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn node(&self, id: NodeId) -> &DirectoryNode {
        &self.nodes[id.0]
    }

    pub fn node_id(&self, path: &Path) -> Option<NodeId> {
        self.by_path.get(path).copied()
    }

    pub fn ensure_node(&mut self, path: PathBuf) -> NodeId {
        self.insert_node(path)
    }

    pub fn loaded(&self, id: NodeId) -> Option<&LoadedDirectory> {
        match &self.node(id).contents {
            DirectoryContents::Loaded(contents) => Some(contents),
            _ => None,
        }
    }

    /// Discard a node's contents so the next load re-reads the filesystem.
    /// The only way a changed directory becomes visible again: loads of
    /// already-listed nodes are refused by [`Self::begin_load`]. An in-flight
    /// load is discarded with the state; its completion finds no matching
    /// request in [`Self::finish_load`] and the node stays unloaded until
    /// something reloads it.
    pub fn invalidate(&mut self, id: NodeId) {
        self.nodes[id.0].contents = DirectoryContents::Unloaded;
    }

    /// Move a folder and everything the model knows below it to a new path,
    /// keeping node ids: the selection, the expanded set and every other
    /// holder of a node goes on referring to the same folders. Listings
    /// below the folder have their paths rewritten rather than rescanned,
    /// so an open album keeps its place, and the render metadata kept by
    /// path moves with it. Returns the nodes that moved, so the caller can
    /// restart any whose listing was still being read from the old path.
    pub fn relocate_subtree(&mut self, from: &Path, to: &Path) -> Vec<NodeId> {
        let mut moved: Vec<(NodeId, PathBuf)> = self
            .by_path
            .iter()
            .filter_map(|(path, id)| relocated_path(path, from, to).map(|path| (*id, path)))
            .collect();
        // In node order, the album before what lies below it, whatever
        // order the map yields.
        moved.sort_by_key(|(id, _)| id.0);
        for (id, path) in &moved {
            let name: Arc<str> = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned()
                .into();
            let node = &mut self.nodes[id.0];
            let previous = std::mem::replace(&mut node.path, Arc::from(path.as_path()));
            node.name = name;
            if let DirectoryContents::Loaded(contents) = &mut node.contents {
                contents
                    .images
                    .iter_mut()
                    .for_each(|image| relocate_in_place(image, from, to));
                contents
                    .metadata_pending
                    .iter_mut()
                    .for_each(|image| relocate_in_place(image, from, to));
                contents
                    .pending_capture_order
                    .iter_mut()
                    .flatten()
                    .for_each(|image| relocate_in_place(image, from, to));
                contents.ordering_metadata = std::mem::take(&mut contents.ordering_metadata)
                    .into_iter()
                    .map(|(image, metadata)| {
                        (relocated_path(&image, from, to).unwrap_or(image), metadata)
                    })
                    .collect();
                // Cancel any in-flight metadata load that was scanning the old
                // paths so its stale completion is ignored and callers can
                // restart enrichment against the new paths.
                if matches!(
                    contents.metadata_status,
                    DirectoryMetadataStatus::Loading(_)
                ) {
                    contents.metadata_status = DirectoryMetadataStatus::Pending;
                }
            }
            self.by_path.remove(previous.as_ref());
            self.by_path.insert(node.path.clone(), *id);
        }
        // Render metadata is kept by path: it moves with the album too.
        self.image_metadata = std::mem::take(&mut self.image_metadata)
            .into_iter()
            .map(|(image, metadata)| (relocated_path(&image, from, to).unwrap_or(image), metadata))
            .collect();
        moved.into_iter().map(|(id, _)| id).collect()
    }

    /// Update already-loaded source and destination parent listings after
    /// [`Self::relocate_subtree`] so the moved folder disappears from its old
    /// parent and appears in sorted order under its new parent immediately,
    /// without discarding loaded state or collapsing the tree.
    pub fn apply_moved_in_loaded_parents(&mut self, from: &Path, to: &Path) {
        let Some(moved_node) = self.node_id(to) else {
            return;
        };
        let old_parent = from.parent().and_then(|p| self.node_id(p));
        let new_parent = to.parent().and_then(|p| self.node_id(p));
        if old_parent != new_parent
            && let Some(op) = old_parent
            && let DirectoryContents::Loaded(loaded) = &mut self.nodes[op.0].contents
        {
            loaded.children.retain(|&child| child != moved_node);
        }
        if let Some(np) = new_parent
            && let DirectoryContents::Loaded(loaded) = &self.nodes[np.0].contents
        {
            let mut children = loaded.children.clone();
            // Drop any stale zombie node whose path collided with `to` (e.g.
            // externally deleted before the move) so we never show duplicates.
            children.retain(|&id| id == moved_node || self.nodes[id.0].path.as_ref() != to);
            if !children.contains(&moved_node) {
                children.push(moved_node);
            }
            children.sort_by_cached_key(|&id| sort_key(&self.nodes[id.0].path));
            if let DirectoryContents::Loaded(loaded) = &mut self.nodes[np.0].contents {
                loaded.children = children;
            }
        }
    }

    /// Insert a newly created empty subfolder into an already-loaded parent
    /// listing in sorted order, without discarding loaded state or collapsing
    /// the tree. Returns `Some(node)` when the parent was already loaded.
    pub fn apply_created_in_loaded_parent(&mut self, created_path: &Path) -> Option<NodeId> {
        let parent = created_path.parent().and_then(|p| self.node_id(p))?;
        if !matches!(self.nodes[parent.0].contents, DirectoryContents::Loaded(_)) {
            return None;
        }
        let child = self.insert_node(created_path.to_path_buf());
        if matches!(self.nodes[child.0].contents, DirectoryContents::Unloaded) {
            self.nodes[child.0].contents = DirectoryContents::Loaded(LoadedDirectory {
                children: Vec::new(),
                images: Vec::new(),
                metadata_status: DirectoryMetadataStatus::Complete,
                metadata_pending: Vec::new(),
                ordering_metadata: HashMap::new(),
                pending_capture_order: None,
            });
        }
        if let DirectoryContents::Loaded(loaded) = &self.nodes[parent.0].contents {
            let mut children = loaded.children.clone();
            children.retain(|&id| id == child || self.nodes[id.0].path.as_ref() != created_path);
            if !children.contains(&child) {
                children.push(child);
            }
            children.sort_by_cached_key(|&id| sort_key(&self.nodes[id.0].path));
            if let DirectoryContents::Loaded(loaded) = &mut self.nodes[parent.0].contents {
                loaded.children = children;
            }
        }
        Some(child)
    }

    pub fn begin_load(&mut self, id: NodeId) -> Option<(RequestId, Arc<Path>)> {
        if !matches!(self.node(id).contents, DirectoryContents::Unloaded) {
            return None;
        }
        self.next_request += 1;
        let request = self.next_request;
        let path = self.node(id).path.clone();
        self.nodes[id.0].contents = DirectoryContents::Loading(request);
        Some((request, path))
    }

    pub fn record_render_metadata(&mut self, path: PathBuf, metadata: RenderMetadata) {
        self.image_metadata
            .entry(path)
            .or_default()
            .renders
            .insert(metadata.variant, metadata);
    }

    pub fn image_metadata(&self, path: &Path) -> Option<&ImageMetadata> {
        self.image_metadata.get(path)
    }

    /// Best known capture instant for an image: the EXIF capture time, or the
    /// file fallback time when no embedded time exists.
    pub fn capture_time(&self, id: NodeId, path: &Path) -> Option<std::time::SystemTime> {
        self.loaded(id)?
            .ordering_metadata
            .get(path)
            .and_then(|metadata| metadata.capture_time.or(metadata.fallback_time))
    }

    pub fn finish_load(
        &mut self,
        id: NodeId,
        request: RequestId,
        result: Result<DirectoryScan, io::Error>,
    ) -> bool {
        if !matches!(self.node(id).contents, DirectoryContents::Loading(active) if active == request)
        {
            return false;
        }
        match result {
            Ok(scan) => {
                let children = scan
                    .directories
                    .into_iter()
                    .map(|path| self.insert_node(path))
                    .collect();
                self.nodes[id.0].contents = DirectoryContents::Loaded(LoadedDirectory {
                    children,
                    metadata_pending: scan.images.clone(),
                    images: scan.images,
                    metadata_status: DirectoryMetadataStatus::Pending,
                    ordering_metadata: HashMap::new(),
                    pending_capture_order: None,
                });
            }
            Err(error) => {
                self.nodes[id.0].contents = DirectoryContents::Error(error.to_string().into())
            }
        }
        true
    }

    pub fn begin_metadata_load(&mut self, id: NodeId) -> Option<(RequestId, Vec<PathBuf>)> {
        let DirectoryContents::Loaded(contents) = &self.nodes[id.0].contents else {
            return None;
        };
        if contents.metadata_status != DirectoryMetadataStatus::Pending {
            return None;
        }
        self.next_request += 1;
        let request = self.next_request;
        let DirectoryContents::Loaded(contents) = &mut self.nodes[id.0].contents else {
            unreachable!();
        };
        contents.metadata_status = DirectoryMetadataStatus::Loading(request);
        Some((request, contents.metadata_pending.clone()))
    }

    pub fn apply_cached_metadata(
        &mut self,
        id: NodeId,
        mut metadata: Vec<ImageOrderingMetadata>,
        missing: Vec<PathBuf>,
    ) -> bool {
        let DirectoryContents::Loaded(contents) = &mut self.nodes[id.0].contents else {
            return false;
        };
        for entry in &metadata {
            contents.ordering_metadata.insert(
                entry.path.clone(),
                OrderingMetadata {
                    capture_time: entry.capture_time,
                    fallback_time: entry.fallback_time,
                    coordinate: entry.coordinate,
                },
            );
        }
        sort_metadata(&mut metadata);
        contents.images = metadata.into_iter().map(|entry| entry.path).collect();
        contents.metadata_pending = missing;
        contents.metadata_status = if contents.metadata_pending.is_empty() {
            DirectoryMetadataStatus::Complete
        } else {
            DirectoryMetadataStatus::Pending
        };
        true
    }

    pub fn cancel_metadata_load(&mut self, id: NodeId, request: RequestId) {
        if let DirectoryContents::Loaded(contents) = &mut self.nodes[id.0].contents
            && contents.metadata_status == DirectoryMetadataStatus::Loading(request)
        {
            contents.metadata_status = DirectoryMetadataStatus::Pending;
        }
    }

    pub fn finish_metadata_load(
        &mut self,
        id: NodeId,
        request: RequestId,
        metadata: Vec<ImageOrderingMetadata>,
    ) -> bool {
        let DirectoryContents::Loaded(contents) = &mut self.nodes[id.0].contents else {
            return false;
        };
        if contents.metadata_status != DirectoryMetadataStatus::Loading(request) {
            return false;
        }
        for entry in metadata {
            contents.ordering_metadata.insert(
                entry.path,
                OrderingMetadata {
                    capture_time: entry.capture_time,
                    fallback_time: entry.fallback_time,
                    coordinate: entry.coordinate,
                },
            );
        }
        let mut proposed = contents
            .images
            .iter()
            .map(|path| {
                let metadata = contents
                    .ordering_metadata
                    .get(path)
                    .copied()
                    .unwrap_or_default();
                ImageOrderingMetadata {
                    path: path.clone(),
                    capture_time: metadata.capture_time,
                    fallback_time: metadata.fallback_time,
                    coordinate: metadata.coordinate,
                }
            })
            .collect::<Vec<_>>();
        sort_metadata(&mut proposed);
        let proposed = proposed
            .into_iter()
            .map(|entry| entry.path)
            .collect::<Vec<_>>();
        contents.pending_capture_order = (proposed != contents.images).then_some(proposed);
        contents.metadata_pending.clear();
        contents.metadata_status = DirectoryMetadataStatus::Complete;
        true
    }

    pub fn has_pending_capture_order(&self, id: NodeId) -> bool {
        self.loaded(id)
            .is_some_and(|contents| contents.pending_capture_order.is_some())
    }

    pub fn coordinate(&self, id: NodeId, path: &Path) -> Option<GeoCoordinate> {
        self.loaded(id)?
            .ordering_metadata
            .get(path)
            .and_then(|metadata| metadata.coordinate)
    }

    pub fn apply_pending_capture_order(&mut self, id: NodeId) -> bool {
        let Some(contents) = self.loaded_mut(id) else {
            return false;
        };
        let Some(order) = contents.pending_capture_order.take() else {
            return false;
        };
        contents.images = order;
        true
    }

    pub fn loaded_mut(&mut self, id: NodeId) -> Option<&mut LoadedDirectory> {
        match &mut self.nodes[id.0].contents {
            DirectoryContents::Loaded(contents) => Some(contents),
            _ => None,
        }
    }

    fn insert_node(&mut self, path: PathBuf) -> NodeId {
        if let Some(id) = self.by_path.get(path.as_path()) {
            return *id;
        }
        let path: Arc<Path> = Arc::from(path);
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned()
            .into();
        let id = NodeId(self.nodes.len());
        self.nodes.push(DirectoryNode {
            path: path.clone(),
            name,
            contents: DirectoryContents::Unloaded,
        });
        self.by_path.insert(path, id);
        id
    }
}

/// Blocking filesystem I/O. Call only from a background executor.
pub fn scan_directory(
    path: &Path,
    pair_preference: RawJpegPreference,
) -> Result<DirectoryScan, io::Error> {
    let mut directories = Vec::new();
    let mut image_paths = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            if entry.file_name() != crate::catalog::CATALOG_DIR {
                directories.push(path);
            }
        } else if file_type.is_file() && is_supported_image(&path) {
            let modified = entry
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            image_paths.push((modified, path));
        }
    }
    let modified_by_path = image_paths
        .iter()
        .map(|(modified, path)| (path.clone(), *modified))
        .collect::<HashMap<_, _>>();
    let (retained, companions) = deduplicate_cr3_jpeg_pairs(
        image_paths.into_iter().map(|(_, path)| path).collect(),
        pair_preference,
    );
    let mut images = retained
        .into_iter()
        .map(|path| (modified_by_path.get(&path).copied().flatten(), path))
        .collect::<Vec<_>>();
    directories.sort_by_cached_key(|path| sort_key(path));
    images.sort_by_cached_key(|(time, path)| (time.is_none(), *time, sort_key(path)));
    Ok(DirectoryScan {
        directories,
        images: images.into_iter().map(|(_, path)| path).collect(),
        companions,
    })
}

/// Builds the complete face-analysis inventory using the same eligibility and
/// RAW/JPEG pairing rules as the browser. Intended for a background job.
#[cfg(test)]
pub fn scan_library_inventory(
    root: &Path,
    hidden_subtrees: &std::collections::HashSet<PathBuf>,
    pair_preference: RawJpegPreference,
    cancelled: &AtomicBool,
) -> Result<Vec<PathBuf>, io::Error> {
    scan_library_inventory_with_progress(
        root,
        hidden_subtrees,
        pair_preference,
        cancelled,
        |_, _, _, _| {},
    )
}

pub fn scan_library_inventory_with_progress(
    root: &Path,
    hidden_subtrees: &std::collections::HashSet<PathBuf>,
    pair_preference: RawJpegPreference,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(usize, usize, usize, &Path),
) -> Result<Vec<PathBuf>, io::Error> {
    let mut pending = vec![root.to_path_buf()];
    let mut images = Vec::new();
    let mut directories_scanned = 0;
    while let Some(directory) = pending.pop() {
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "library inventory scan cancelled",
            ));
        }
        if directory != root
            && hidden_subtrees
                .iter()
                .any(|hidden| directory.starts_with(hidden))
        {
            continue;
        }
        let scan = match scan_directory(&directory, pair_preference) {
            Ok(scan) => scan,
            Err(error)
                if directory != root
                    && matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                    ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        images.extend(scan.images);
        pending.extend(scan.directories.into_iter().filter(|child| {
            !hidden_subtrees
                .iter()
                .any(|hidden| child.starts_with(hidden))
        }));
        directories_scanned += 1;
        progress(directories_scanned, pending.len(), images.len(), &directory);
    }
    images.sort();
    Ok(images)
}

fn deduplicate_cr3_jpeg_pairs(
    paths: Vec<PathBuf>,
    preference: RawJpegPreference,
) -> (Vec<PathBuf>, HashMap<PathBuf, PathBuf>) {
    let mut by_stem: HashMap<Vec<u8>, Vec<PathBuf>> = HashMap::new();
    for path in paths {
        let stem_os = path.file_stem().unwrap_or(path.as_os_str());
        let stem = match stem_os.to_str() {
            Some(valid) => valid.to_lowercase().into_bytes(),
            None => stem_os
                .as_encoded_bytes()
                .iter()
                .map(|byte| byte.to_ascii_lowercase())
                .collect(),
        };
        by_stem.entry(stem).or_default().push(path);
    }

    let mut companions = HashMap::new();
    let retained = by_stem
        .into_values()
        .flat_map(|group| {
            let cr3 = group
                .iter()
                .find(|path| has_extension(path, &["cr3"]))
                .cloned();
            let jpeg = group
                .iter()
                .find(|path| has_extension(path, &["jpg", "jpeg"]))
                .cloned();
            match (cr3, jpeg) {
                (Some(raw), Some(jpeg)) => {
                    // The non-preferred half leaves the listing but is
                    // remembered as the thumbnail companion (raw listings
                    // only; JPEG-preferred listings already show it).
                    if preference == RawJpegPreference::Raw {
                        companions.insert(raw.clone(), jpeg.clone());
                    }
                    let mut retained = group
                        .into_iter()
                        .filter(|path| !has_extension(path, &["cr3", "jpg", "jpeg"]))
                        .collect::<Vec<_>>();
                    retained.push(match preference {
                        RawJpegPreference::Raw => raw,
                        RawJpegPreference::Jpeg => jpeg,
                    });
                    retained
                }
                _ => group,
            }
        })
        .collect::<Vec<_>>();
    (retained, companions)
}

/// `path` with everything below `from` moved below `to`; `None` when the
/// path is not inside `from`. `from` itself maps onto `to` exactly — a
/// join with an empty rest would append a separator and split the folder
/// into two nodes.
fn relocated_path(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

fn relocate_in_place(path: &mut PathBuf, from: &Path, to: &Path) {
    if let Some(next) = relocated_path(path, from, to) {
        *path = next;
    }
}

fn has_extension(path: &Path, expected: &[&str]) -> bool {
    path.extension().is_some_and(|actual| {
        expected
            .iter()
            .any(|expected| actual.eq_ignore_ascii_case(expected))
    })
}

pub fn is_supported_image(path: &Path) -> bool {
    image::ImageFormat::from_path(path).is_ok()
        || crate::formats::is_raw(path)
        || crate::formats::is_heif(path)
}

fn sort_key(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .to_lowercase()
}

pub fn sort_metadata(metadata: &mut [ImageOrderingMetadata]) {
    metadata.sort_by_cached_key(|entry| {
        (
            entry.capture_time.or(entry.fallback_time).is_none(),
            entry.capture_time.or(entry.fallback_time),
            sort_key(&entry.path),
        )
    });
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
