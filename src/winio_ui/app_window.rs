//! Root `winio` application window: native `MenuBar`, quit guard, full-width
//! header bar, horizontal `Splitter`, native album `TreeView` with 3-OS DnD,
//! virtualized thumbnail grid, persistent selections bar/popover/CRUD, rich
//! hover tooltip popover, and workspace surfaces.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    accessibility::{PeopleAccessibilityAction, PeopleAccessibilitySnapshot},
    album_move::{self, MoveOutcome, MoveProblem},
    catalog::{
        self,
        people::{
            self as catalog_people, AssetFaceOverlay, DecisionAction, DecisionBatch,
            DecisionCommand, FaceReviewPage, PeopleSort, PersonPage,
        },
        selections::AlbumSelection,
    },
    config::{self, AppSettings, Config, OnlineMapPermission},
    controller::{
        self, BatchVerificationOutcome, CacheCapacityAssessment, DEFAULT_THUMBNAIL_WIDTH,
        DirectoryViewMode, ENSURE_THUMBNAILS_BATCH_SIZE, ENSURE_THUMBNAILS_SCOPE,
        EnsureThumbnailTarget, EnsureThumbnailsPlan, GRID_SCOPE, GridSelectionMode, HIDDEN_NODE,
        HOLD_PREVIEW_DELAY, IDLE_PREFETCH_SCOPE, IMAGE_PREFETCH_SCOPE, IMAGE_SCOPE, IMPORT_SCOPE,
        ImageSelection, ImageViewState, ImportListing, MainView, NEAR_GRID_SCOPE, PEOPLE_SCOPE,
        PeopleDecision, PeopleFaceKey, PreviewAction, PreviewViewport, QUICK_PREVIEW_SCOPE,
        RecursiveImages, STORY_PICKER_SCOPE, STORY_STRIP_SCOPE, SelectionMembersResolution,
        StoriesIndexState, StoryStudioState, StudioViewMode, ThumbnailTooltipData,
        TriageQueueSource, WorkProgress, ZoomLevel, auto_selection_name, format_bytes,
        format_tooltip_capture_time, format_tooltip_format, format_tooltip_resolution,
        has_develop_recipe, path_display_name, photo_count_label, quick_preview_variant,
        remap_image_selection_to_paths, resolve_selection_members_metadata,
        selection_has_subdirectory_members, selection_viewer_images, thumbnail_count_label,
        thumbnail_display_path_for, zoom_map_camera,
    },
    discovery::{
        DirectoryContents, DirectoryModel, DirectoryScan, DirectoryScanPriority, DirectoryScanner,
        NodeId, RequestId,
    },
    export::{self, ExportJobItem, ExportJobState, ExportSettings},
    import::{
        self, ImportPlan, ImportProgress, ImportReport, ImportStatus, ScannedFile, ScannedPhoto,
        destination::ALL_PRESETS,
    },
    map::{self, Camera, OnlineMapAccess, renderer::RenderedMap},
    metadata::{GeoCoordinate, ImageOrderingMetadata, MetadataLoader},
    preview::{DecodedImage, PreviewCache, PreviewRenderer, PreviewState},
    rendering::{RenderIdentity, RenderVariant},
    scheduler::{
        ForegroundActivity, JobCompletion, JobDemand, JobKey, JobPriority, MaintenanceAdmission,
        RenderScheduler, ResourceBroker, ResourceKind, Subscription, TaskGuard, TaskPriority,
        TrackedTaskKind, TrackedTaskStatus,
    },
    sources::{
        PathSource, SourceBacking, SourceEntry, SourceKind, SourceRegistry,
        scanner::{self as scanner_src, escl},
    },
    stories::{
        self, SiteConfig, Story, StoryBlock, StorySummary, StoryTheme,
        generator::{SiteBuildReport, build_static_site, export_single_story_html},
        preview_server::{PreviewInitialData, PreviewServerHandle},
        raw_export::{RawExportReport, export_story_raw_bundle},
    },
    ui::{self, ThemePalette},
};

use super::{
    activity_drawer::{ActivitySnapshot, paint_activity_drawer},
    async_bridge::{UiAsyncBridge, spawn_blocking_msg, spawn_delayed_msg},
    canvas_cache::CanvasImageCache,
    develop_inspector::paint_develop_inspector,
    dialogs::{
        album_move::{
            AlbumMoveConfirmDialog, AlbumMoveConfirmInit, AlbumMovePickerDialog,
            AlbumMovePickerInit, AlbumMovePickerResult, AlbumRenameDialog, AlbumRenameInit,
            AlbumRenameResult, ConfirmResult, format_move_problem,
        },
        cache_stats::{CacheStatsDialog, CacheStatsInit},
        export::{ExportDialog, ExportDialogInit, ExportDialogResult},
        import_dialogs::{
            ImportDestInit, ImportDestResult, ImportDestinationDialog, ImportReportDialog,
            ImportReportInit,
        },
        lightroom::{LightroomDialogInit, LightroomDialogResult, LightroomImportDialog},
        people_ops::{
            PeopleNameDialog, PeopleNameInit, PeopleNameMode, PeopleNameResult, PeopleTargetDialog,
            PeopleTargetInit, PeopleTargetMode, PeopleTargetResult,
        },
        selection_crud::{
            SelectionCrudDialog, SelectionCrudInit, SelectionCrudMode, SelectionCrudResult,
        },
        settings::{SettingsDialog, SettingsDialogInit, SettingsDialogResult},
        story_dialogs::{
            SiteSettingsDialog, SiteSettingsDialogInit, SiteSettingsDialogResult, StoryDraftDialog,
            StoryDraftDialogInit, StoryDraftDialogResult, StoryMetaDialog, StoryMetaDialogInit,
            StoryMetaDialogResult, StoryPickDialog, StoryPickDialogInit, StoryPickDialogResult,
            StoryRawExportDialog, StoryRawExportDialogInit, StoryRawExportDialogResult,
        },
    },
    image_viewer::{ViewerPaintParams, paint_image_viewer},
    import_view::{ImportSourceItem, ImportViewState, paint_import_canvas},
    map_view::{
        MapOverlayButton, MapViewState, OnlineMapConsentDialog, OnlineMapConsentInit,
        OnlineMapConsentResult, paint_map_card_gallery, paint_map_view,
    },
    menu_bar::{RekeszMenuBar, RekeszMenuEvent, RekeszMenuMessage},
    people_view::{PeopleHitTarget, PeopleSubView, PeopleViewState, paint_people_view},
    stories_view::{
        STORY_LAYOUT_POPOVER_SIZE, StoriesCanvasState, StoriesDragKind, StoriesDragState,
        StoriesIndexHit, StoryLayoutPopoverState, StoryPickerCanvasState, StoryPickerHit,
        StudioBlockHit, open_localhost_url_in_browser, paint_stories_index,
        paint_story_editor_canvas, paint_story_layout_popover, paint_story_picker_canvas,
    },
    thumbnail_grid::{
        GridHoldPreview, GridMetrics, GridPaintContext, paint_thumbnail_grid,
        render_identity_for_path,
    },
};

const HOVER_TOOLTIP_DELAY: Duration = Duration::from_millis(450);
const SCROLL_WHEEL_STEP: f64 = 56.0;
const GRID_WHEEL_PIXEL_SCALE: f64 = 5.0;
const VIEWER_WHEEL_THRESHOLD_PX: f64 = 14.0;
const VISIBLE_SELECTION_CHIPS: usize = 3;
const DEVELOP_INSPECTOR_WIDTH: f64 = 280.0;
const IMPORT_INSPECTOR_WIDTH: f64 = 264.0;
const ACTIVITY_POPUP_WIDTH: f64 = 456.0;
const ACTIVITY_POPUP_HEIGHT: f64 = 304.0;

/// Renders a crisp 32×32 (2× HiDPI) "Collapse All" icon: two overlapping
/// squares with a centered minus bar in the foreground `color`, matching
/// standard tree-toolbar conventions across Windows, Linux, and macOS.
fn collapse_all_icon(color: Color) -> Option<winio::ui::Image> {
    let mut img = image::RgbaImage::new(32, 32);
    let fg = image::Rgba([color.r, color.g, color.b, color.a]);
    let mut fill_rect = |x0: u32, y0: u32, x1: u32, y1: u32| {
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, fg);
            }
        }
    };
    // Back overlapping square (offset up-right): visible L-frame
    fill_rect(10, 5, 27, 7); // top edge
    fill_rect(25, 5, 27, 22); // right edge
    fill_rect(10, 5, 12, 10); // left stub down to front square
    fill_rect(22, 20, 27, 22); // bottom stub left to front square

    // Front square (5..22, 10..27) with 2px stroke
    fill_rect(5, 10, 22, 12); // top
    fill_rect(5, 25, 22, 27); // bottom
    fill_rect(5, 10, 7, 27); // left
    fill_rect(20, 10, 22, 27); // right

    // Minus bar centered inside front square
    fill_rect(9, 18, 18, 20);

    winio::ui::Image::try_from(&image::DynamicImage::ImageRgba8(img)).ok()
}

/// Renders a crisp 32×32 (2× HiDPI) "Scroll to selected" crosshair/target icon.
fn scroll_to_icon(color: Color) -> Option<winio::ui::Image> {
    let mut img = image::RgbaImage::new(32, 32);
    let fg = image::Rgba([color.r, color.g, color.b, color.a]);
    let mut fill_rect = |x0: u32, y0: u32, x1: u32, y1: u32| {
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, fg);
            }
        }
    };
    // Outer ring (8..24, 2px stroke)
    fill_rect(10, 8, 22, 10); // top
    fill_rect(10, 22, 22, 24); // bottom
    fill_rect(8, 10, 10, 22); // left
    fill_rect(22, 10, 24, 22); // right
    // Corner bevel pixels for a smooth circular feel at 16px
    fill_rect(9, 9, 11, 11);
    fill_rect(21, 9, 23, 11);
    fill_rect(9, 21, 11, 23);
    fill_rect(21, 21, 23, 23);
    // Four cardinal crosshair ticks
    fill_rect(15, 4, 17, 9); // north
    fill_rect(15, 23, 17, 28); // south
    fill_rect(4, 15, 9, 17); // west
    fill_rect(23, 15, 28, 17); // east
    // Center target dot
    fill_rect(14, 14, 18, 18);

    winio::ui::Image::try_from(&image::DynamicImage::ImageRgba8(img)).ok()
}

/// Renders a crisp 32×32 (2× HiDPI) "Import" tray-with-down-arrow icon.
fn import_icon(color: Color) -> Option<winio::ui::Image> {
    let mut img = image::RgbaImage::new(32, 32);
    let fg = image::Rgba([color.r, color.g, color.b, color.a]);
    let mut fill_rect = |x0: u32, y0: u32, x1: u32, y1: u32| {
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, fg);
            }
        }
    };
    // Downward arrow shaft
    fill_rect(15, 5, 17, 19);
    // Downward arrow head (symmetric stepped chevron)
    fill_rect(10, 14, 13, 16);
    fill_rect(19, 14, 22, 16);
    fill_rect(12, 16, 15, 18);
    fill_rect(17, 16, 20, 18);
    fill_rect(14, 18, 18, 20);
    // Open tray along the bottom
    fill_rect(6, 19, 8, 26); // left wall
    fill_rect(24, 19, 26, 26); // right wall
    fill_rect(6, 24, 26, 26); // bottom floor

    winio::ui::Image::try_from(&image::DynamicImage::ImageRgba8(img)).ok()
}

/// Walks subdirectories under `root` (skipping `.rekesz`), returning sorted
/// directory paths for instant tree filtering.
fn collect_subdirectories(root: &Path, cancelled: &AtomicBool) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0_usize;
    while let Some(dir) = stack.pop() {
        visited += 1;
        if visited.is_multiple_of(32) && cancelled.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            if entry.file_name() == rekesz::catalog::CATALOG_DIR {
                continue;
            }
            let path = entry.path();
            dirs.push(path.clone());
            stack.push(path);
        }
    }
    dirs.sort();
    dirs
}

/// Shared lookup table read synchronously by `TreeView`'s `can_drag` / `can_drop`
/// callbacks on Win32, AppKit, and Qt 6.
#[derive(Default)]
struct TreeLookup {
    root: PathBuf,
    tree_to_node: HashMap<TreeNodeId, NodeId>,
    node_to_tree: HashMap<NodeId, TreeNodeId>,
    tree_to_path: HashMap<TreeNodeId, PathBuf>,
    tree_parent: HashMap<TreeNodeId, Option<TreeNodeId>>,
    tree_children: HashMap<Option<TreeNodeId>, Vec<TreeNodeId>>,
    tree_expandable: HashMap<TreeNodeId, bool>,
    hidden_container: Option<TreeNodeId>,
    hidden_subtrees: HashSet<PathBuf>,
    move_in_flight: bool,
    filter_active: bool,
}

impl TreeLookup {
    fn register_node(
        &mut self,
        parent: Option<TreeNodeId>,
        index: usize,
        tree_id: TreeNodeId,
        node: NodeId,
        path: Option<PathBuf>,
        expandable: bool,
    ) {
        self.tree_to_node.insert(tree_id, node);
        if node != HIDDEN_NODE {
            self.node_to_tree.insert(node, tree_id);
        }
        if let Some(path) = path {
            self.tree_to_path.insert(tree_id, path);
        }
        self.tree_parent.insert(tree_id, parent);
        self.tree_expandable.insert(tree_id, expandable);
        let siblings = self.tree_children.entry(parent).or_default();
        let idx = index.min(siblings.len());
        siblings.insert(idx, tree_id);
    }

    fn remove_subtree_entries(&mut self, tree_id: TreeNodeId) {
        if let Some(children) = self.tree_children.remove(&Some(tree_id)) {
            for child in children {
                self.remove_subtree_entries(child);
            }
        }
        if let Some(node) = self.tree_to_node.remove(&tree_id)
            && self.node_to_tree.get(&node) == Some(&tree_id)
        {
            self.node_to_tree.remove(&node);
        }
        self.tree_to_path.remove(&tree_id);
        self.tree_expandable.remove(&tree_id);
        if let Some(parent) = self.tree_parent.remove(&tree_id)
            && let Some(siblings) = self.tree_children.get_mut(&parent)
        {
            siblings.retain(|&id| id != tree_id);
        }
    }

    fn is_hidden_path(&self, path: &Path) -> bool {
        self.hidden_subtrees
            .iter()
            .any(|hidden| path.starts_with(hidden))
    }

    fn can_drag(&self, id: TreeNodeId) -> bool {
        if self.move_in_flight || self.filter_active || self.hidden_container == Some(id) {
            return false;
        }
        let Some(path) = self.tree_to_path.get(&id) else {
            return false;
        };
        path != &self.root && !self.is_hidden_path(path)
    }

    fn can_drop(&self, proposal: TreeDropProposal) -> bool {
        if self.move_in_flight || self.filter_active {
            return false;
        }
        let Some(source_path) = self.tree_to_path.get(&proposal.source) else {
            return false;
        };
        let Some(target_id) = proposal.target else {
            return false;
        };
        if self.hidden_container == Some(target_id) {
            return false;
        }
        let Some(target_path) = self.tree_lookup_path(target_id) else {
            return false;
        };
        if self.is_hidden_path(target_path) {
            return false;
        }
        let new_parent = match proposal.position {
            DropPosition::Into => target_path,
            DropPosition::Before | DropPosition::After => {
                let Some(parent) = target_path.parent() else {
                    return false;
                };
                if !parent.starts_with(&self.root) {
                    return false;
                }
                parent
            }
        };
        album_move::check(&self.root, source_path, new_parent).is_ok()
    }

    fn tree_lookup_path(&self, id: TreeNodeId) -> Option<&Path> {
        self.tree_to_path.get(&id).map(PathBuf::as_path)
    }
}

#[derive(Clone, Debug)]
struct PendingTreeTarget {
    path: PathBuf,
    /// Select the resolved node in `album_tree`.
    select: bool,
    /// Also switch `main_view` to `MainView::Dir(path, ...)` and load its contents.
    /// `false` for reveal-only actions ("Scroll to selected") so Image Viewer
    /// and Grid photo selection stay intact.
    open_dir: bool,
}

struct EnsureThumbnailsScanState {
    root_dir: PathBuf,
    folder_name: String,
    cancelled: Arc<AtomicBool>,
    task_guard: TaskGuard,
    work_id: u64,
}

impl Drop for EnsureThumbnailsScanState {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

struct EnsureThumbnailsJobState {
    seq: u64,
    root_dir: PathBuf,
    folder_name: String,
    variant: RenderVariant,
    total_images: usize,
    total_missing: usize,
    completed_missing: usize,
    failed_count: usize,
    measured_count: usize,
    measured_bytes: u64,
    initial_evictions: u64,
    initial_clears: u64,
    next_rank: i32,
    verified_targets: Vec<EnsureThumbnailTarget>,
    pending_targets: VecDeque<EnsureThumbnailTarget>,
    in_flight_keys: HashSet<JobKey>,
    unverified_succeeded: Vec<EnsureThumbnailTarget>,
    verification_in_flight: bool,
    final_verified: bool,
    retried_keys: HashSet<(PathBuf, RenderVariant, RenderIdentity)>,
    cancelled: Arc<AtomicBool>,
    task_guard: TaskGuard,
    work_id: u64,
}

impl Drop for EnsureThumbnailsJobState {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct GridBannerState {
    text: String,
    capture_order_available: bool,
    action_label: Option<&'static str>,
}

struct GridHoldPress {
    index: usize,
    path: PathBuf,
    selection_name: String,
    generation: u64,
    preview_open: bool,
}

pub struct AppWindow {
    // Domain & async state
    settings: AppSettings,
    settings_path: PathBuf,
    model: DirectoryModel,
    selected: NodeId,
    expanded: HashSet<NodeId>,
    hidden_subtrees: HashSet<PathBuf>,
    directory_view_mode: DirectoryViewMode,
    main_view: MainView,
    developed: bool,
    show_job_queue: bool,
    show_develop_inspector: bool,
    sidebar_width: f64,
    scale_factor: f64,
    palette: ThemePalette,
    work: WorkProgress,
    tree_lookup: Rc<RefCell<TreeLookup>>,
    context_target_node: Option<NodeId>,
    album_move_in_flight: bool,
    pending_expand_paths: HashSet<PathBuf>,
    pending_target: Option<PendingTreeTarget>,
    tree_filter_query: String,
    tree_dir_index: Option<Vec<PathBuf>>,
    tree_dir_index_loading: bool,
    tree_dir_index_gen: u64,
    tree_dir_index_cancel: Arc<AtomicBool>,

    // Grid, metadata, recipes & persistent selections state
    recipes: Option<HashMap<PathBuf, catalog::RecipeEntry>>,
    companions: HashMap<PathBuf, PathBuf>,
    capture_times: HashMap<PathBuf, SystemTime>,
    photo_coordinates: HashMap<PathBuf, GeoCoordinate>,
    selections_by_dir: BTreeMap<PathBuf, Vec<AlbumSelection>>,
    selections_load_seq: u64,
    selections_loaded: bool,
    selection_mode: GridSelectionMode,
    person_filter: Option<(String, HashSet<PathBuf>)>,
    grid_scroll_y: f64,
    grid_last_metrics: Option<GridMetrics>,
    grid_last_viewport: Size,
    hovered_tile_index: Option<usize>,
    hover_tooltip_gen: u64,
    active_grid_tooltip: Option<(Rect, Vec<String>)>,
    grid_hold_press: Option<GridHoldPress>,
    grid_hold_gen: u64,
    last_banner_state: Option<GridBannerState>,
    last_banner_layout: Option<(u64, u64, u64, bool, Option<&'static str>)>,
    grid_context_target: Option<PathBuf>,
    grid_empty_action_rect: Option<Rect>,
    recursive_images: Option<RecursiveImages>,
    recursive_gen: u64,
    recursive_cancel: Option<Arc<AtomicBool>>,
    recursive_in_flight: bool,
    selection_viewer_order: Option<(PathBuf, String, Vec<PathBuf>)>,
    selection_viewer_missing: HashSet<PathBuf>,
    selection_members_gen: u64,
    selection_members_cancel: Option<Arc<AtomicBool>>,
    canvas_image_cache: CanvasImageCache,

    // Single-image viewer, face overlay & activity drawer state
    show_face_overlays: bool,
    viewer_faces: Vec<AssetFaceOverlay>,
    viewer_rendered_rect: Option<Rect>,
    viewer_pan_drag: Option<(Point, (f32, f32), bool)>,
    viewer_wheel_delta_y: f64,
    viewer_draw_face_start: Option<[f32; 2]>,
    viewer_draw_face_rect: Option<[f32; 4]>,
    maintenance_pause_guard: Option<ForegroundActivity>,
    active_export_status: Option<String>,
    ensure_thumbnails_seq: u64,
    ensure_thumbnails_scan: Option<EnsureThumbnailsScanState>,
    ensure_thumbnails_job: Option<EnsureThumbnailsJobState>,
    map_state: MapViewState,
    people_state: PeopleViewState,
    people_a11y_enabled: bool,
    people_a11y_snapshot: Option<PeopleAccessibilitySnapshot>,
    people_batch_seq: u64,
    import_state: ImportViewState,
    stories_index: StoriesIndexState,
    story_studio: Option<StoryStudioState>,
    stories_canvas: StoriesCanvasState,
    story_layout_popover_state: StoryLayoutPopoverState,
    story_picker: StoryPickerCanvasState,
    story_picker_dirs: Vec<PathBuf>,
    story_picker_sel_names: Vec<Option<(PathBuf, String, String)>>,
    story_picker_load_seq: u64,
    story_picker_cancel: Option<Arc<AtomicBool>>,
    story_usage_by_path: HashMap<PathBuf, Vec<String>>,
    story_usage_seq: u64,
    story_usage_cancel: Option<Arc<AtomicBool>>,
    story_draft_seq: u64,
    story_preview_server: Option<PreviewServerHandle>,
    story_preview_session: u64,
    story_index_load_seq: u64,
    story_open_seq: u64,
    story_save_seq: u64,
    in_flight_story_save: Option<PendingStorySave>,
    pending_story_save_queue: VecDeque<PendingStorySave>,
    pending_after_story_saves: Vec<AppMessage>,
    story_cover_op_seq: u64,
    story_create_in_flight: bool,
    story_create_seq: u64,
    story_meta_seq: u64,
    story_pin_seq: u64,
    story_grid_add_seq: u64,
    story_site_config_seq: u64,
    story_build_cancel: Option<Arc<AtomicBool>>,
    story_build_seq: u64,
    story_raw_export_cancel: Option<Arc<AtomicBool>>,
    story_raw_export_seq: u64,
    story_draft_cancel: Option<Arc<AtomicBool>>,
    story_map_job_cancel: Option<Arc<AtomicBool>>,
    story_map_job_seq: u64,
    story_video_job_cancel: Option<Arc<AtomicBool>>,
    story_video_job_seq: u64,
    ffmpeg_available: bool,
    last_story_card_click: Option<(i64, Instant)>,
    #[cfg(feature = "screenshot-tour")]
    tour_runner: Option<super::screenshot_tour::TourRunner>,

    // Core services
    broker: ResourceBroker,
    directory_scanner: DirectoryScanner,
    metadata_loader: MetadataLoader,
    render_pipeline: PreviewRenderer,
    scheduler: RenderScheduler,
    maintenance_admission: MaintenanceAdmission,
    previews: PreviewCache,
    #[allow(dead_code)]
    raw_previews: PreviewCache,
    thumbnails: PreviewCache,
    async_bridge: UiAsyncBridge<AppMessage>,

    // Native child widgets (all declared BEFORE their parents for Qt 6 drop order!)
    menu_bar: Child<RekeszMenuBar>,

    // Header bar controls
    tree_filter_edit: Child<Edit>,
    tree_scroll_to_btn: Child<Button>,
    tree_collapse_all_btn: Child<Button>,
    tree_import_btn: Child<Button>,
    viewer_back_btn: Child<Button>,
    viewer_faces_btn: Child<ToggleButton>,
    viewer_zoom_btn: Child<Button>,
    breadcrumbs_label: Child<Label>,
    count_label: Child<Label>,
    sel_count_label: Child<Label>,
    mode_switcher: Child<RadioGroup<ToggleButton>>,
    sel_new_btn: Child<Button>,
    sel_quick_btn: Child<Button>,
    developed_btn: Child<ToggleButton>,

    // Tree context PopupMenu + items
    ctx_copy_path: Child<MenuItem>,
    #[allow(dead_code)]
    ctx_sep_1: Child<SeparatorMenuItem>,
    ctx_rename: Child<MenuItem>,
    ctx_move_to: Child<MenuItem>,
    ctx_toggle_hide: Child<MenuItem>,
    #[allow(dead_code)]
    ctx_sep_2: Child<SeparatorMenuItem>,
    ctx_ensure_thumbnails: Child<MenuItem>,
    ctx_export: Child<MenuItem>,
    ctx_draft_story: Child<MenuItem>,
    tree_context_menu: Child<PopupMenu>,

    // Grid thumbnail context PopupMenu + items
    grid_ctx_open: Child<MenuItem>,
    grid_ctx_copy_path: Child<MenuItem>,
    grid_ctx_toggle_sel: Child<MenuItem>,
    #[allow(dead_code)]
    grid_ctx_sep: Child<SeparatorMenuItem>,
    grid_ctx_export: Child<MenuItem>,
    grid_ctx_add_to_story: Child<MenuItem>,
    grid_ctx_draft_story: Child<MenuItem>,
    grid_context_menu: Child<PopupMenu>,

    // Rich hover tooltip Popover (child label before popover!)
    tooltip_label: Child<Label>,
    tooltip_popover: Child<Popover>,

    // Selections overflow Popover (children before popover!)
    sel_popover_list: Child<ListBox>,
    sel_popover_filter_btn: Child<Button>,
    sel_popover_edit_btn: Child<Button>,
    sel_popover_rename_btn: Child<Button>,
    sel_popover_delete_btn: Child<Button>,
    sel_popover: Child<Popover>,

    // Map pin photo-gallery Popover (children before popover!)
    map_pop_title: Child<Label>,
    map_pop_canvas: Child<Canvas>,
    map_pop_prev_btn: Child<Button>,
    map_pop_next_btn: Child<Button>,
    map_pop_close_btn: Child<Button>,
    map_pop_zoom_btn: Child<Button>,
    map_popover: Child<Popover>,

    // Story PhotoGroup visual layout selector Popover (child before popover!)
    story_layout_pop_canvas: Child<Canvas>,
    story_layout_popover: Child<Popover>,

    // Workspace splitter + panes (children inside splitter before `splitter`!)
    album_tree: Child<TreeView>,
    import_back_btn: Child<Button>,
    import_sources_heading: Child<Label>,
    import_refresh_btn: Child<Button>,
    import_sources_list: Child<ListBox>,
    import_browse_btn: Child<Button>,
    grid_banner_label: Child<Label>,
    grid_banner_capture_order_btn: Child<Button>,
    grid_banner_action_btn: Child<Button>,
    sel_all_btn: Child<ToggleButton>,
    sel_chip_0: Child<ToggleButton>,
    sel_chip_1: Child<ToggleButton>,
    sel_chip_2: Child<ToggleButton>,
    sel_more_btn: Child<Button>,
    sel_edit_btn: Child<ToggleButton>,
    people_back_btn: Child<Button>,
    people_search_edit: Child<Edit>,
    people_sort_combo: Child<ComboBox>,
    people_whole_lib_check: Child<CheckBox>,
    people_triage_btn: Child<Button>,
    people_rename_btn: Child<Button>,
    people_merge_btn: Child<Button>,
    people_delete_btn: Child<Button>,
    import_source_title: Child<Label>,
    import_sel_all_btn: Child<Button>,
    import_sel_new_btn: Child<Button>,
    import_sel_none_btn: Child<Button>,
    import_dest_heading: Child<Label>,
    import_dest_status: Child<Label>,
    import_dest_btn: Child<Button>,
    import_layout_heading: Child<Label>,
    import_preset_combo: Child<ComboBox>,
    import_dups_check: Child<CheckBox>,
    import_index_label: Child<Label>,
    import_ready_label: Child<Label>,
    import_run_btn: Child<Button>,
    import_progress: Child<Progress>,
    scan_status_label: Child<Label>,
    scan_region_label: Child<Label>,
    scan_full_btn: Child<Button>,
    scan_dpi_combo: Child<ComboBox>,
    scan_color_combo: Child<ComboBox>,
    scan_preview_btn: Child<Button>,
    scan_run_btn: Child<Button>,
    scan_batch_label: Child<Label>,
    // Stories Index & Studio controls (children of splitter, declared BEFORE splitter!)
    stories_new_btn: Child<Button>,
    stories_draft_btn: Child<Button>,
    stories_open_btn: Child<Button>,
    stories_delete_btn: Child<Button>,
    stories_site_settings_btn: Child<Button>,
    stories_build_btn: Child<Button>,
    story_progress: Child<Progress>,
    // Story Studio multi-directory Picker Drawer (children of splitter.first())
    story_picker_heading: Child<Label>,
    story_picker_source_combo: Child<ComboBox>,
    story_picker_pin_btn: Child<Button>,
    story_picker_unpin_btn: Child<Button>,
    story_picker_sel_combo: Child<ComboBox>,
    story_picker_unused_check: Child<CheckBox>,
    story_picker_add_btn: Child<Button>,
    story_picker_cover_btn: Child<Button>,
    story_picker_canvas: Child<Canvas>,
    story_back_btn: Child<Button>,
    story_meta_btn: Child<Button>,
    story_view_combo: Child<ComboBox>,
    story_theme_combo: Child<ComboBox>,
    story_viewport_btn: Child<ToggleButton>,
    story_browser_btn: Child<Button>,
    story_raw_export_btn: Child<Button>,
    story_add_heading_btn: Child<Button>,
    story_add_text_btn: Child<Button>,
    story_add_photos_btn: Child<Button>,
    story_add_map_btn: Child<Button>,
    story_add_video_btn: Child<Button>,
    story_block_up_btn: Child<Button>,
    story_block_down_btn: Child<Button>,
    story_block_delete_btn: Child<Button>,
    story_group_layout_btn: Child<Button>,
    story_group_balance_btn: Child<Button>,
    story_map_profile_combo: Child<ComboBox>,
    story_map_compute_btn: Child<Button>,
    story_map_gpx_btn: Child<Button>,
    story_map_seed_btn: Child<Button>,
    story_map_area_btn: Child<Button>,
    story_video_local_btn: Child<Button>,
    story_video_external_btn: Child<Button>,
    story_video_transcode_check: Child<CheckBox>,
    story_block_textbox: Child<TextBox>,
    story_block_apply_btn: Child<Button>,
    story_webview: Child<WebView>,
    workspace_canvas: Child<Canvas>,
    grid_scrollbar: Child<ScrollBar>,
    develop_inspector_canvas: Child<Canvas>,
    splitter: Child<Splitter>,

    // Collapsible in-flow Activity Drawer (strictly above footer)
    activity_title_label: Child<Label>,
    activity_pause_btn: Child<ToggleButton>,
    activity_cancel_btn: Child<Button>,
    activity_canvas: Child<Canvas>,

    // Bottom status dock
    status_label: Child<Label>,
    job_queue_btn: Child<ToggleButton>,

    // Parent window MUST stay the LAST field for Qt 6 destructor safety.
    window: Child<Window>,
}

#[derive(Clone, Debug)]
pub struct StoryMapRoutePayload {
    pub stops: Vec<stories::MapStop>,
    pub area_view: Option<(f64, f64, f64)>,
    pub route: stories::CachedRoute,
    pub bounds: Option<stories::MapBounds>,
}

#[derive(Clone, Debug)]
pub struct StoryMapGpxPayload {
    pub relative_path: String,
    pub label: Option<String>,
    pub route: stories::CachedRoute,
    pub bounds: Option<stories::MapBounds>,
}

pub struct DraftStoryFinishedPayload {
    story: Story,
    asset_paths: HashMap<i64, PathBuf>,
    summaries: Vec<StorySummary>,
    site_cfg: Option<SiteConfig>,
}

pub type LoadedStoryPayload = (Box<Story>, HashMap<i64, PathBuf>);

struct PendingStorySave {
    root: PathBuf,
    story: Story,
    revision: u64,
    session_id: u64,
    reload_index: bool,
}

pub enum AppMessage {
    Redraw,
    CloseRequested,
    QuitRequested,
    ThemeChanged,
    ScaleFactorChanged(f64),
    MenuEvent(RekeszMenuEvent),

    // Header / toolbar actions
    ViewerBack,
    ViewerToggleFaces,
    ViewerToggleZoom,
    RecursiveLoaded {
        generation: u64,
        node: NodeId,
        work_id: u64,
        cancelled: bool,
        result: Result<(RecursiveImages, Vec<PathBuf>), String>,
    },
    RecursiveMetadataLoaded {
        generation: u64,
        node: NodeId,
        work_id: u64,
        cancelled: bool,
        metadata: Vec<ImageOrderingMetadata>,
    },
    SelectionMembersLoaded {
        generation: u64,
        node: NodeId,
        dir: PathBuf,
        selection_name: String,
        cancelled: bool,
        resolution: Option<SelectionMembersResolution>,
    },
    ModeSelected(Option<usize>),
    ToggleDeveloped,
    QuickAddSelection,
    ToggleJobQueue,

    // Splitter & tree events
    SplitterMoved(f64),
    TreeFilterChanged,
    TreeDirIndexLoaded {
        generation: u64,
        dirs: Vec<PathBuf>,
        cancelled: bool,
    },
    TreeScrollToSelected,
    TreeCollapseAll,
    TreeImportClicked,
    TreeSelect(Option<TreeNodeId>),
    TreeExpand(TreeNodeId),
    TreeCollapse(TreeNodeId),
    TreeContextMenu(Option<TreeNodeId>, Point),
    TreeDrop(TreeDropProposal),
    TreeKeyDown(KeyEvent),

    // Tree context menu actions
    CtxCopyPath,
    CtxRename,
    CtxMoveTo,
    CtxToggleHide,
    CtxEnsureThumbnails,
    CtxExport,
    CtxDraftStory,
    EnsureThumbnailsProgress {
        seq: u64,
        label: String,
    },
    EnsureThumbnailsPlanned {
        seq: u64,
        result: Result<EnsureThumbnailsPlan, String>,
    },
    EnsureThumbnailItemFinished {
        seq: u64,
        key: JobKey,
        target: EnsureThumbnailTarget,
        succeeded: bool,
        cancelled: bool,
    },
    EnsureThumbnailsBatchVerified {
        seq: u64,
        batch_targets: Vec<EnsureThumbnailTarget>,
        is_final: bool,
        outcome: BatchVerificationOutcome,
    },

    // Grid banner & selections bar actions
    GridBannerAction,
    GridApplyCaptureOrder,
    SelAllClicked,
    SelChipClicked(usize),
    SelMoreClicked,
    SelEditToggled,
    SelNewClicked,
    SelPopoverFilter,
    SelPopoverEdit,
    SelPopoverRename,
    SelPopoverDelete,
    GridScrollBarChanged,

    // Grid & viewer canvas input & context menu
    CanvasMouseDown(MouseEvent),
    CanvasMouseMove(MouseMoveEvent),
    CanvasMouseUp(MouseEvent),
    CanvasMouseLeave,
    CanvasFocusOut,
    CanvasMouseWheel(MouseWheelEvent),
    CanvasKeyDown(KeyEvent),
    CanvasContextMenu(Point),
    ActivityPauseToggled,
    ActivityCancelTasks,
    GridCtxOpen,
    GridCtxCopyPath,
    GridCtxToggleSelection,
    GridCtxExport,
    GridCtxAddToStory,
    GridCtxDraftStory,
    ShowHoverTooltip {
        generation: u64,
        index: usize,
        anchor: Rect,
    },
    OpenGridHoldPreview {
        generation: u64,
    },

    // Background completions
    DirectoryLoaded {
        node: NodeId,
        request: RequestId,
        work_id: u64,
        result: Result<DirectoryScan, String>,
    },
    MetadataLoaded {
        node: NodeId,
        request: RequestId,
        metadata: Vec<ImageOrderingMetadata>,
    },
    RecipesLoaded(HashMap<PathBuf, catalog::RecipeEntry>),
    SelectionsLoaded {
        root: PathBuf,
        seq: u64,
        selections: BTreeMap<PathBuf, Vec<AlbumSelection>>,
    },
    HiddenSubtreesLoaded(HashSet<PathBuf>),
    ThumbnailRendered {
        path: PathBuf,
        identity: RenderIdentity,
        variant: RenderVariant,
        request: RequestId,
        completion: JobCompletion,
    },
    PreviewRendered {
        path: PathBuf,
        identity: RenderIdentity,
        variant: RenderVariant,
        request: RequestId,
        completion: JobCompletion,
    },
    AssetFacesLoaded {
        path: PathBuf,
        faces: Vec<AssetFaceOverlay>,
    },
    ExportProgress(String),
    ExportFinished(String),
    MapPopPrev,
    MapPopNext,
    MapPopClose,
    MapPopZoom,
    MapPopCanvasClick(Point),
    MapPopCanvasHover(Option<Point>),
    MapRendered {
        epoch: u64,
        camera: Camera,
        result: Box<Result<RenderedMap, String>>,
    },
    // People workspace, rapid triage & 3-OS accesskit actions
    PeopleBack,
    PeopleSearchChanged,
    PeopleSortChanged,
    PeopleWholeLibToggled,
    PeopleStartTriage,
    PeopleRename,
    PeopleMerge,
    PeopleDelete,
    CanvasA11yAction(accesskit::ActionRequest),
    PeopleOverviewLoaded(Result<PersonPage, String>),
    PeopleFacesLoaded {
        subview_tag: u8,
        person_id: Option<i64>,
        person_name: Option<String>,
        enter_triage: bool,
        result: Result<FaceReviewPage, String>,
    },
    PeopleMutationDone(Result<String, String>),

    // Full-window Import & Scanner Platen actions
    ImportBack,
    ImportRefreshSources,
    ImportSourcesPollTick,
    ImportSourcesRefreshed(Vec<SourceEntry>),
    ImportLibraryIndexCount(usize),
    ScannerPushPollTick,
    ImportSourceSelected,
    ImportBrowseFolder,
    ImportSelectAll,
    ImportSelectNew,
    ImportSelectNone,
    ImportPickDestination,
    ImportPresetChanged,
    ImportDupsToggled,
    ImportRunOrCancel,
    ImportScanFinished(Result<Vec<ScannedPhoto>, String>),
    ImportRunFinished {
        report: ImportReport,
        cancelled: bool,
    },
    ScannerCapsLoaded {
        key: String,
        endpoint: Option<String>,
        result: Result<Arc<escl::ScannerCapabilities>, String>,
    },
    ScanFullArea,
    ScanDpiChanged,
    ScanColorChanged,
    ScanPreview,
    ScanRun,
    ScanPreviewFinished(Result<Arc<DecodedImage>, String>),
    ScanPageFinished(Result<PathBuf, String>),
    #[cfg(feature = "screenshot-tour")]
    TourAdvance,
    #[cfg(feature = "screenshot-tour")]
    TourCapture(&'static str),
    #[cfg(feature = "screenshot-tour")]
    TourFinished,
    AlbumMoveCompleted {
        work_id: u64,
        album_name: String,
        new_parent: PathBuf,
        recovered: Vec<(PathBuf, PathBuf)>,
        result: Result<MoveOutcome, MoveProblem>,
    },
    AlbumRenameCompleted {
        work_id: u64,
        album_name: String,
        new_name: String,
        recovered: Vec<(PathBuf, PathBuf)>,
        result: Result<MoveOutcome, MoveProblem>,
    },
    // Photo Stories Index & Story Studio
    StoriesNew,
    StoriesOpenSelected,
    StoriesDeleteSelected,
    StoriesSiteSettings,
    StoriesBuildSite,
    StoriesBuildFinished {
        work_id: u64,
        seq: u64,
        root: PathBuf,
        result: Result<SiteBuildReport, String>,
    },
    StoryStudioBack,
    StoryStudioMeta,
    StoryStudioViewModeChanged,
    StoryStudioThemeChanged,
    StoryStudioViewportToggled,
    StoryStudioOpenBrowser,
    StoryStudioRawExport,
    StoryStudioRawExportFinished {
        work_id: u64,
        seq: u64,
        root: PathBuf,
        result: Result<RawExportReport, String>,
    },
    StoryAddHeading,
    StoryAddText,
    StoryAddPhotoGroup,
    StoryAddMap,
    StoryAddVideo,
    StoryBlockMoveUp,
    StoryBlockMoveDown,
    StoryBlockDelete,
    StoryGroupLayoutToggle,
    StoryLayoutPopHover(Option<Point>),
    StoryLayoutPopClick(Point),
    StoryLayoutPopKeyDown(KeyEvent),
    StoryGroupBalance,
    StoryBlockApplyEdit,
    StoryPreviewActionReceived {
        session_id: u64,
        action: PreviewAction,
    },
    StoriesBuildProgress {
        seq: u64,
        root: PathBuf,
        label: String,
        completed: usize,
        total: usize,
    },
    StoriesAutoDraft,
    StoriesDraftProgress {
        seq: u64,
        root: PathBuf,
        label: String,
        completed: usize,
        total: usize,
    },
    StoriesDraftFinished {
        work_id: u64,
        seq: u64,
        root: PathBuf,
        result: std::result::Result<Box<DraftStoryFinishedPayload>, String>,
    },
    GridAddToStoryFinished {
        work_id: u64,
        root: PathBuf,
        result: std::result::Result<(i64, usize, String), String>,
    },
    StoryUsageLoaded {
        seq: u64,
        root: PathBuf,
        usage: HashMap<PathBuf, Vec<String>>,
    },
    StoryPickerSourceChanged,
    StoryPickerPinFolder,
    StoryPickerUnpinFolder,
    StoryPickerSelectionChanged,
    StoryPickerUnusedToggled,
    StoryPickerAddSelected,
    StoryPickerSetCover,
    StoryPickerRedraw,
    StoryPickerMouseDown(MouseEvent),
    StoryPickerMouseWheel(MouseWheelEvent),
    StoryPickerDirLoaded {
        seq: u64,
        root: PathBuf,
        dir: PathBuf,
        cancelled: bool,
        result: Result<(Vec<PathBuf>, HashMap<PathBuf, PathBuf>), String>,
    },
    StoriesIndexLoaded {
        seq: u64,
        root: PathBuf,
        site_config: Option<stories::SiteConfig>,
        summaries: Option<Vec<stories::StorySummary>>,
        cover_paths: HashMap<i64, PathBuf>,
    },
    StoryOpenLoaded {
        seq: u64,
        root: PathBuf,
        result: std::result::Result<Option<LoadedStoryPayload>, String>,
    },
    StoryPersistFinished {
        seq: u64,
        session_id: u64,
        saved_revision: u64,
        root: PathBuf,
        reload_index: bool,
        result: std::result::Result<(Box<Story>, HashMap<i64, PathBuf>), String>,
    },
    StoryCreated {
        seq: u64,
        root: PathBuf,
        result: std::result::Result<Box<Story>, String>,
    },
    StoryDeleted {
        root: PathBuf,
        deleted_id: i64,
        result: std::result::Result<(), String>,
    },
    StorySiteConfigSaved {
        seq: u64,
        root: PathBuf,
        result: std::result::Result<Box<stories::SiteConfig>, String>,
    },
    StoryMetaSlugsLoaded {
        seq: u64,
        session_id: u64,
        root: PathBuf,
        taken_slugs: Vec<String>,
    },
    StoriesOpenDeferred {
        seq: u64,
        root: PathBuf,
        story_id: i64,
    },
    StoryDeleteDeferred {
        root: PathBuf,
        id: i64,
        title: String,
    },
    GridAddToStoryDeferred {
        root: PathBuf,
        story_id_opt: Option<i64>,
        fallback_title: String,
        paths: Vec<PathBuf>,
    },
    GridAddToStorySummariesLoaded {
        seq: u64,
        root: PathBuf,
        paths: Vec<PathBuf>,
        fallback_title: String,
        summaries: Vec<stories::StorySummary>,
    },
    StoryAddPathsResolved {
        session_id: u64,
        root: PathBuf,
        paths: Vec<PathBuf>,
        clear_picker_selection: bool,
        result: std::result::Result<HashMap<PathBuf, i64>, String>,
    },
    StorySetCoverResolved {
        seq: u64,
        session_id: u64,
        root: PathBuf,
        path: PathBuf,
        result: std::result::Result<HashMap<PathBuf, i64>, String>,
    },
    StoryPickerPinResolved {
        seq: u64,
        session_id: u64,
        root: PathBuf,
        result: std::result::Result<PathBuf, String>,
    },
    FfmpegAvailabilityProbed(bool),
    StoryMapProfileChanged,
    StoryMapToggleAreaMode,
    StoryMapComputeRoute,
    StoryMapImportGpx,
    StoryMapSeedFromPhotos,
    StoryMapRouteFinished {
        work_id: u64,
        seq: u64,
        session_id: u64,
        block_id: String,
        expected_labels: Vec<String>,
        expect_area: bool,
        result: std::result::Result<Box<StoryMapRoutePayload>, String>,
    },
    StoryMapGpxFinished {
        work_id: u64,
        seq: u64,
        session_id: u64,
        block_id: String,
        result: std::result::Result<Box<StoryMapGpxPayload>, String>,
    },
    StoryMapSeedFinished {
        work_id: u64,
        seq: u64,
        session_id: u64,
        block_id: String,
        result: std::result::Result<Vec<stories::MapStop>, String>,
    },
    StoryVideoPickLocal,
    StoryVideoUseExternal,
    StoryVideoAttachFinished {
        work_id: u64,
        seq: u64,
        session_id: u64,
        root: PathBuf,
        story_uuid: String,
        block_id: String,
        result: std::result::Result<(String, Option<f32>), String>,
    },
    StoryVideoTranscodeToggled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AppEvent {
    Closed,
}

impl AppWindow {
    fn can_quit(&self) -> bool {
        !self.album_move_in_flight
    }

    fn is_grid_dir_view(&self) -> bool {
        self.directory_view_mode == DirectoryViewMode::Grid
            && matches!(self.main_view, MainView::Dir(_, _))
    }

    fn selected_dir_path(&self) -> PathBuf {
        self.model.node(self.selected).path.to_path_buf()
    }

    fn status_text(&self) -> String {
        if let Some(activity) = self.work.current_activity() {
            activity.to_owned()
        } else if self.album_move_in_flight {
            "Moving album and updating catalog…".to_owned()
        } else {
            let stats = self.scheduler.stats();
            if stats.running > 0 || stats.queued > 0 {
                format!(
                    "Rendering {} active · {} queued",
                    stats.running, stats.queued
                )
            } else {
                "No background tasks".to_owned()
            }
        }
    }

    /// Returns the images visible in the current Grid directory after applying
    /// active person filter and active selection filter (when in `Filter` mode).
    fn visible_grid_images(&self) -> Vec<PathBuf> {
        let mut images = if let Some(rec) = &self.recursive_images {
            let mut imgs = rec.paths.clone();
            if let GridSelectionMode::Viewer { name: ref sel_name } = self.selection_mode {
                let dir = self.selected_dir_path();
                if let Some(sel) = self
                    .selections_by_dir
                    .get(&dir)
                    .and_then(|list| list.iter().find(|s| &s.name == sel_name))
                {
                    let members: HashSet<&PathBuf> = sel.members.iter().collect();
                    imgs.retain(|p| members.contains(p));
                }
            }
            imgs
        } else if let GridSelectionMode::Viewer { name: ref sel_name } = self.selection_mode {
            let dir = self.selected_dir_path();
            let direct_images: &[PathBuf] = self
                .model
                .loaded(self.selected)
                .map(|c| c.images.as_slice())
                .unwrap_or(&[]);
            let Some(sel) = self
                .selections_by_dir
                .get(&dir)
                .and_then(|list| list.iter().find(|s| &s.name == sel_name))
            else {
                return Vec::new();
            };
            let resolved_order = self
                .selection_viewer_order
                .as_ref()
                .filter(|(d, n, _)| d == &dir && n == sel_name)
                .map(|(_, _, order)| order.as_slice());
            selection_viewer_images(
                &dir,
                direct_images,
                &sel.members,
                &self.hidden_subtrees,
                &self.selection_viewer_missing,
                resolved_order,
            )
        } else {
            let Some(contents) = self.model.loaded(self.selected) else {
                return Vec::new();
            };
            contents.images.clone()
        };
        if let Some((_, allowed)) = &self.person_filter {
            images.retain(|p| allowed.contains(p));
        }
        images
    }

    fn clear_selection_members_state(&mut self) {
        self.selection_members_gen = self.selection_members_gen.wrapping_add(1);
        if let Some(prev) = self.selection_members_cancel.take() {
            prev.store(true, Ordering::Release);
            self.broker.notify_pool(ResourceKind::DiskIo);
        }
        self.selection_viewer_order = None;
        self.selection_viewer_missing.clear();
    }

    fn maybe_request_selection_members(&mut self) {
        if self.recursive_images.is_some() {
            self.clear_selection_members_state();
            return;
        }
        let GridSelectionMode::Viewer { name } = self.selection_mode.clone() else {
            self.clear_selection_members_state();
            return;
        };
        let dir = self.selected_dir_path();
        let Some(members) = self
            .selections_by_dir
            .get(&dir)
            .and_then(|list| list.iter().find(|s| s.name == name))
            .map(|sel| sel.members.clone())
        else {
            self.clear_selection_members_state();
            return;
        };
        if !selection_has_subdirectory_members(&dir, &members, &self.hidden_subtrees) {
            self.clear_selection_members_state();
            return;
        }

        self.clear_selection_members_state();
        let generation = self.selection_members_gen;
        let node = self.selected;
        let broker = self.broker.clone();
        let metadata_loader = self.metadata_loader.clone();
        let hidden = self.hidden_subtrees.clone();
        let pref = self.settings.pair_preference.into();
        let cancel = Arc::new(AtomicBool::new(false));
        self.selection_members_cancel = Some(Arc::clone(&cancel));
        let sel_label = name.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let _task = broker.track_task(
                TrackedTaskKind::Metadata,
                format!("Selection “{sel_label}”"),
                TaskPriority::Interactive,
                TrackedTaskStatus::Running,
                Some(Arc::clone(&cancel)),
            );
            let resolution = resolve_selection_members_metadata(
                &broker,
                &metadata_loader,
                &dir,
                &members,
                &hidden,
                pref,
                Arc::clone(&cancel),
            );
            let cancelled = cancel.load(Ordering::Acquire);
            AppMessage::SelectionMembersLoaded {
                generation,
                node,
                dir,
                selection_name: name,
                cancelled,
                resolution,
            }
        });
    }

    fn selected_dir_has_subfolders(&self) -> bool {
        let Some(contents) = self.model.loaded(self.selected) else {
            return false;
        };
        contents.children.iter().any(|sub| {
            let p = self.model.node(*sub).path.as_ref();
            !self
                .hidden_subtrees
                .iter()
                .any(|hidden| p.starts_with(hidden))
        })
    }

    fn clear_recursive_grid(&mut self) {
        self.recursive_gen = self.recursive_gen.wrapping_add(1);
        if let Some(prev) = self.recursive_cancel.take() {
            prev.store(true, Ordering::Release);
            self.broker.notify_pool(ResourceKind::DiskIo);
        }
        self.recursive_in_flight = false;
        self.recursive_images = None;
    }

    fn start_recursive_grid(&mut self) {
        self.recursive_gen = self.recursive_gen.wrapping_add(1);
        let generation = self.recursive_gen;
        if let Some(prev) = self.recursive_cancel.take() {
            prev.store(true, Ordering::Release);
            self.broker.notify_pool(ResourceKind::DiskIo);
        }
        let node = self.selected;
        let dir = self.selected_dir_path();
        let dir_label = path_display_name(&dir);
        let scanner = self.directory_scanner.clone();
        let metadata_loader = self.metadata_loader.clone();
        let broker = self.broker.clone();
        let pref = self.settings.pair_preference.into();
        let hidden = self.hidden_subtrees.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.recursive_cancel = Some(Arc::clone(&cancel));
        self.recursive_in_flight = true;
        let work_id = self.work.start("Collecting photos in subfolders…");
        let status = self.status_text();
        let _ = self.status_label.set_text(status);
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let _task = broker.track_task(
                TrackedTaskKind::RecursiveGrid,
                format!("Subfolders of {dir_label}"),
                TaskPriority::Interactive,
                TrackedTaskStatus::Running,
                Some(Arc::clone(&cancel)),
            );
            let outcome = controller::collect_recursive_images_cached(
                &scanner,
                &metadata_loader,
                dir,
                pref,
                &hidden,
                Arc::clone(&cancel),
            );
            let cancelled = cancel.load(Ordering::Acquire)
                || outcome
                    .as_ref()
                    .err()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::Interrupted);
            AppMessage::RecursiveLoaded {
                generation,
                node,
                work_id,
                cancelled,
                result: outcome.map_err(|e| e.to_string()),
            }
        });
    }

    fn has_pending_capture_order(&self) -> bool {
        if let Some(rec) = &self.recursive_images {
            rec.pending_capture_order.is_some()
        } else {
            self.model.has_pending_capture_order(self.selected)
        }
    }

    fn apply_pending_capture_order(&mut self) -> bool {
        let old_visible = self.visible_grid_images();
        let applied = if let Some(rec) = &mut self.recursive_images {
            controller::apply_recursive_capture_order(rec)
        } else {
            self.model.apply_pending_capture_order(self.selected)
        };
        if !applied {
            return false;
        }
        let new_visible = self.visible_grid_images();
        if let MainView::Dir(_, sel) = &mut self.main_view {
            *sel = remap_image_selection_to_paths(sel, &old_visible, &new_visible);
        }
        true
    }

    fn update_grid_hover(&mut self, hit: Option<usize>, metrics: GridMetrics) {
        self.hovered_tile_index = hit;
        self.hover_tooltip_gen = self.hover_tooltip_gen.wrapping_add(1);
        self.active_grid_tooltip = None;
        let _ = self.tooltip_popover.hide();
        if let Some(index) = hit {
            let anchor = metrics.tile_rect(index, self.grid_scroll_y);
            spawn_delayed_msg(
                self.async_bridge.sender(),
                HOVER_TOOLTIP_DELAY,
                AppMessage::ShowHoverTooltip {
                    generation: self.hover_tooltip_gen,
                    index,
                    anchor,
                },
            );
        }
    }

    fn sync_mode_switcher(&mut self) -> Result<()> {
        let active = match self.directory_view_mode {
            DirectoryViewMode::Grid => Some(0),
            DirectoryViewMode::Map => Some(1),
            DirectoryViewMode::People => Some(2),
            DirectoryViewMode::Stories => Some(3),
            DirectoryViewMode::Import => None,
        };
        if let Some(idx) = active {
            self.mode_switcher.set_selection(idx)?;
        } else {
            for btn in &mut self.mode_switcher[..] {
                btn.set_checked(false)?;
            }
        }
        Ok(())
    }

    fn sync_tree_selection(&mut self) {
        let tree_id = self
            .tree_lookup
            .borrow()
            .node_to_tree
            .get(&self.selected)
            .copied();
        if let Some(id) = tree_id {
            let _ = self.album_tree.select(Some(id));
        }
    }

    fn current_dir_selections(&self) -> &[AlbumSelection] {
        let dir = self.model.node(self.selected).path.as_ref();
        self.selections_by_dir
            .get(dir)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn active_selection_members(&self) -> HashSet<PathBuf> {
        let active_name = match &self.selection_mode {
            GridSelectionMode::Viewer { name } | GridSelectionMode::Editor { name } => Some(name),
            GridSelectionMode::Default => None,
        };
        let Some(name) = active_name else {
            return HashSet::new();
        };
        self.current_dir_selections()
            .iter()
            .find(|s| &s.name == name)
            .map(|s| s.members.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn grid_banner_state(&self) -> Option<GridBannerState> {
        // C3 invariant: grid-only banners NEVER appear outside Grid directory view.
        if !self.is_grid_dir_view() {
            return None;
        }
        let capture_order_available = self.has_pending_capture_order();

        if let GridSelectionMode::Editor { name } = &self.selection_mode {
            let count = self.active_selection_members().len();
            let scope_suffix = if self.recursive_images.is_some() {
                " · subdirectories"
            } else {
                ""
            };
            return Some(GridBannerState {
                text: format!(
                    "Editing selection “{name}” ({}{scope_suffix}) — click or Space to toggle · hold click to preview",
                    photo_count_label(count)
                ),
                capture_order_available,
                action_label: Some("Done"),
            });
        }
        if let Some((person_name, _)) = &self.person_filter {
            return Some(GridBannerState {
                text: format!("Filtered by person: {person_name}"),
                capture_order_available,
                action_label: Some("Clear filter"),
            });
        }
        if let Some(rec) = &self.recursive_images {
            let suffix = if capture_order_available {
                " · Capture-time order differs"
            } else {
                ""
            };
            let text = if let GridSelectionMode::Viewer { name } = &self.selection_mode {
                let visible_count = self.visible_grid_images().len();
                format!(
                    "Showing {} in “{name}” across subdirectories{suffix}",
                    photo_count_label(visible_count)
                )
            } else {
                format!(
                    "Showing {} across subdirectories{suffix}",
                    photo_count_label(rec.paths.len())
                )
            };
            return Some(GridBannerState {
                text,
                capture_order_available,
                action_label: Some("Exit recursive view"),
            });
        }
        if capture_order_available {
            return Some(GridBannerState {
                text: "Capture-time order differs from filename order.".to_owned(),
                capture_order_available: true,
                action_label: None,
            });
        }
        None
    }

    fn update_header(&mut self) -> Result<()> {
        let selected_path = self.selected_dir_path();
        let in_viewer = self.directory_view_mode == DirectoryViewMode::Grid
            && matches!(self.main_view, MainView::Image(_));
        let in_import = self.directory_view_mode == DirectoryViewMode::Import;

        if let MainView::Image(state) = &self.main_view
            && in_viewer
        {
            self.breadcrumbs_label
                .set_text(path_display_name(&state.path))?;
            self.viewer_back_btn.set_visible(true)?;
            self.viewer_faces_btn.set_visible(true)?;
            self.viewer_faces_btn.set_checked(self.show_face_overlays)?;
            self.viewer_zoom_btn.set_visible(true)?;
            self.viewer_zoom_btn.set_text(match state.zoom {
                ZoomLevel::FitWindow => "Zoom 1:1",
                ZoomLevel::ActualSize => "Zoom Fit",
            })?;
            self.count_label.set_visible(false)?;
            self.sel_count_label.set_visible(false)?;
            for btn in &mut self.mode_switcher[..] {
                btn.set_visible(false)?;
            }
            self.sel_new_btn.set_visible(false)?;
            self.sel_quick_btn.set_visible(false)?;
            self.developed_btn.set_visible(true)?;
            self.developed_btn.set_text(if self.developed {
                "Developed"
            } else {
                "Baseline"
            })?;
        } else {
            let in_stories = self.directory_view_mode == DirectoryViewMode::Stories;
            let breadcrumb = if in_import {
                if let Some(src) = self
                    .import_state
                    .active_source
                    .and_then(|idx| self.import_state.sources.get(idx))
                {
                    format!("Import  ›  {}", src.label())
                } else {
                    "Import".to_owned()
                }
            } else if in_stories {
                if let Some(studio) = &self.story_studio {
                    format!("Stories  ›  {}", studio.story.title)
                } else {
                    "Stories".to_owned()
                }
            } else {
                selected_path
                    .strip_prefix(&self.settings.root)
                    .ok()
                    .filter(|rel| !rel.as_os_str().is_empty())
                    .map(|rel| {
                        let root_name = path_display_name(&self.settings.root);
                        let parts: Vec<String> = rel
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect();
                        format!("{root_name}  ›  {}", parts.join("  ›  "))
                    })
                    .unwrap_or_else(|| path_display_name(&self.settings.root))
            };
            self.breadcrumbs_label.set_text(&breadcrumb)?;

            let count = self.visible_grid_images().len();
            let sel_count = match &self.main_view {
                MainView::Dir(_, sel) => sel.indices.len(),
                MainView::Image(_) => 0,
            };
            self.count_label.set_text(if in_stories {
                if let Some(studio) = &self.story_studio {
                    photo_count_label(studio.story.photo_count())
                } else {
                    let n = self.stories_index.summaries.len();
                    format!("{n} {}", if n == 1 { "story" } else { "stories" })
                }
            } else {
                photo_count_label(count)
            })?;
            self.count_label.set_visible(!in_import)?;
            let show_sel_count =
                !in_import && !in_stories && sel_count > 0 && self.is_grid_dir_view();
            self.sel_count_label
                .set_text(format!("{sel_count} selected"))?;
            self.sel_count_label.set_visible(show_sel_count)?;

            self.viewer_back_btn.set_visible(false)?;
            self.viewer_faces_btn.set_visible(false)?;
            self.viewer_zoom_btn.set_visible(false)?;
            for btn in &mut self.mode_switcher[..] {
                btn.set_visible(true)?;
            }
            let show_sel_actions =
                self.is_grid_dir_view() && !self.visible_grid_images().is_empty();
            self.sel_new_btn.set_visible(show_sel_actions)?;
            self.sel_quick_btn.set_visible(show_sel_actions)?;
            self.developed_btn.set_visible(!in_import && !in_stories)?;
            self.developed_btn.set_text(if self.developed {
                "Developed"
            } else {
                "Baseline"
            })?;
            self.sync_mode_switcher()?;
        }

        let title = match (&self.directory_view_mode, &self.main_view) {
            (DirectoryViewMode::Import, _) => "Rekesz — Import".to_owned(),
            (DirectoryViewMode::Map, _) => "Rekesz — Map".to_owned(),
            (DirectoryViewMode::People, _) => "Rekesz — People".to_owned(),
            (DirectoryViewMode::Stories, _) => {
                if let Some(studio) = &self.story_studio {
                    format!("Rekesz — Story: {}", studio.story.title)
                } else {
                    "Rekesz — Stories".to_owned()
                }
            }
            (DirectoryViewMode::Grid, MainView::Image(state)) => {
                format!("Rekesz — {}", path_display_name(&state.path))
            }
            (DirectoryViewMode::Grid, MainView::Dir(_, _)) => {
                format!("Rekesz — {}", path_display_name(&selected_path))
            }
        };
        self.window.set_text(title)?;
        let status = self.status_text();
        self.status_label.set_text(status)?;
        self.sync_tree_selection();
        self.sync_grid_chrome()?;
        Ok(())
    }

    fn show_grid_selections_bar(&self) -> bool {
        if !self.is_grid_dir_view() {
            return false;
        }
        !self.current_dir_selections().is_empty()
            || !matches!(self.selection_mode, GridSelectionMode::Default)
    }

    fn sync_grid_chrome(&mut self) -> Result<()> {
        let show_grid_chrome = self.show_grid_selections_bar();
        let next_banner = self.grid_banner_state();
        if next_banner != self.last_banner_state {
            if let Some(banner) = &next_banner {
                self.grid_banner_label.set_text(&banner.text)?;
                self.grid_banner_label.set_visible(true)?;
                self.grid_banner_capture_order_btn
                    .set_visible(banner.capture_order_available)?;
                if let Some(action_label) = banner.action_label {
                    self.grid_banner_action_btn.set_text(action_label)?;
                    self.grid_banner_action_btn.set_visible(true)?;
                } else {
                    self.grid_banner_action_btn.set_visible(false)?;
                }
            } else {
                self.grid_banner_label.set_visible(false)?;
                self.grid_banner_capture_order_btn.set_visible(false)?;
                self.grid_banner_action_btn.set_visible(false)?;
            }
            self.last_banner_state = next_banner;
            self.last_banner_layout = None;
        }

        let selections: Vec<AlbumSelection> = self.current_dir_selections().to_vec();
        self.sel_all_btn.set_visible(show_grid_chrome)?;
        self.sel_all_btn
            .set_checked(matches!(self.selection_mode, GridSelectionMode::Default))?;

        let chips = [
            &mut self.sel_chip_0,
            &mut self.sel_chip_1,
            &mut self.sel_chip_2,
        ];
        for (idx, chip) in chips.into_iter().enumerate() {
            if show_grid_chrome && let Some(sel) = selections.get(idx) {
                chip.set_text(format!("{} ({})", sel.name, sel.members.len()))?;
                let active = matches!(
                    &self.selection_mode,
                    GridSelectionMode::Viewer { name: n } | GridSelectionMode::Editor { name: n } if n == &sel.name
                );
                chip.set_checked(active)?;
                chip.set_visible(true)?;
            } else {
                chip.set_visible(false)?;
            }
        }

        let has_any = !selections.is_empty();
        self.sel_more_btn.set_visible(show_grid_chrome && has_any)?;
        if has_any {
            let overflow = selections.len().saturating_sub(VISIBLE_SELECTION_CHIPS);
            let label = if overflow > 0 {
                format!("+{overflow} More ▾")
            } else {
                "Manage ▾".to_owned()
            };
            self.sel_more_btn.set_text(label)?;
        }

        let can_edit = matches!(
            self.selection_mode,
            GridSelectionMode::Viewer { .. } | GridSelectionMode::Editor { .. }
        );
        self.sel_edit_btn
            .set_visible(show_grid_chrome && can_edit)?;
        self.sel_edit_btn.set_checked(matches!(
            self.selection_mode,
            GridSelectionMode::Editor { .. }
        ))?;
        Ok(())
    }

    fn persist_current_dir_selections(&self) {
        let root = self.settings.root.clone();
        let dir = self.selected_dir_path();
        let selections = self.current_dir_selections().to_vec();
        let tx = self.async_bridge.sender();
        spawn_blocking_msg(tx, move || {
            let _ = catalog::selections::save_album_selections(&root, &dir, &selections);
            AppMessage::Redraw
        });
    }

    fn request_directory_load(&mut self, node: NodeId) {
        let Some((request, path)) = self.model.begin_load(node) else {
            return;
        };
        let work_id = self
            .work
            .start(format!("Scanning {}…", path_display_name(&path)));
        let scanner = self.directory_scanner.clone();
        let pair_preference = self.settings.pair_preference.into();
        let tx = self.async_bridge.sender();
        spawn_blocking_msg(tx, move || {
            let cancel = AtomicBool::new(false);
            let result = scanner
                .scan_cancellable(
                    &path,
                    pair_preference,
                    DirectoryScanPriority::Interactive,
                    &cancel,
                )
                .map_err(|err| err.to_string());
            AppMessage::DirectoryLoaded {
                node,
                request,
                work_id,
                result,
            }
        });
    }

    fn request_metadata_load(&mut self, node: NodeId) {
        let Some((request, paths)) = self.model.begin_metadata_load(node) else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let loader = self.metadata_loader.clone();
        let tx = self.async_bridge.sender();
        spawn_blocking_msg(tx, move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let metadata = loader.load_directory(paths, cancel);
            AppMessage::MetadataLoaded {
                node,
                request,
                metadata,
            }
        });
    }

    fn drain_evicted_textures(&mut self) {
        let mut evicted = self.thumbnails.take_evicted_ids();
        evicted.extend(self.previews.take_evicted_ids());
        if !evicted.is_empty() {
            self.canvas_image_cache.evict_ids(&evicted);
        }
    }

    fn dispatch_preview_subscriptions(
        &self,
        subscriptions: Vec<Subscription>,
        requests: &HashMap<(PathBuf, RenderIdentity, RenderVariant), RequestId>,
    ) {
        let tx = self.async_bridge.sender();
        for sub in subscriptions {
            let cache_key = (
                sub.key.path.clone(),
                sub.key.render_identity,
                sub.key.variant,
            );
            let Some(&request) = requests.get(&cache_key) else {
                continue;
            };
            let tx_item = tx.clone();
            let path = sub.key.path;
            let identity = sub.key.render_identity;
            let variant = sub.key.variant;
            compio::runtime::spawn(async move {
                if let Ok(completion) = sub.receiver.await {
                    let _ = tx_item.unbounded_send(AppMessage::PreviewRendered {
                        path,
                        identity,
                        variant,
                        request,
                        completion,
                    });
                }
            })
            .detach();
        }
    }

    fn sync_viewer_demand(&mut self, current: &Path) {
        let variant = RenderVariant::Full;
        let mut requests = HashMap::new();

        let make_demand =
            |path: &Path,
             priority: JobPriority,
             previews: &mut PreviewCache,
             requests: &mut HashMap<(PathBuf, RenderIdentity, RenderVariant), RequestId>,
             developed: bool,
             recipes: Option<&HashMap<PathBuf, catalog::RecipeEntry>>|
             -> Option<JobDemand> {
                let identity = render_identity_for_path(path, developed, recipes);
                if !previews.needs_work_for(path, variant, identity) {
                    return None;
                }
                let subscribe = if let Some(req) = previews.begin_for(path, variant, identity) {
                    requests.insert((path.to_path_buf(), identity, variant), req);
                    true
                } else {
                    false
                };
                let recipe = if developed {
                    recipes
                        .and_then(|map| map.get(path))
                        .map(|entry| Arc::new(entry.recipe.clone()))
                } else {
                    None
                };
                Some(JobDemand {
                    key: JobKey {
                        path: path.to_path_buf(),
                        variant,
                        render_identity: identity,
                        recipe,
                    },
                    priority,
                    subscribe,
                })
            };

        let primary = make_demand(
            current,
            JobPriority::INTERACTIVE,
            &mut self.previews,
            &mut requests,
            self.developed,
            self.recipes.as_ref(),
        )
        .into_iter()
        .collect::<Vec<_>>();

        let images = self.visible_grid_images();
        let mut prefetch = Vec::new();
        if let Some(idx) = images.iter().position(|p| p == current) {
            if let Some(next) = images.get(idx + 1)
                && let Some(d) = make_demand(
                    next,
                    JobPriority::near_viewport(0),
                    &mut self.previews,
                    &mut requests,
                    self.developed,
                    self.recipes.as_ref(),
                )
            {
                prefetch.push(d);
            }
            if idx > 0
                && let Some(prev) = images.get(idx - 1)
                && let Some(d) = make_demand(
                    prev,
                    JobPriority::near_viewport(-1),
                    &mut self.previews,
                    &mut requests,
                    self.developed,
                    self.recipes.as_ref(),
                )
            {
                prefetch.push(d);
            }
        }

        let subs_primary = self.scheduler.replace_scope(IMAGE_SCOPE, primary);
        let subs_prefetch = self.scheduler.replace_scope(IMAGE_PREFETCH_SCOPE, prefetch);
        self.drain_evicted_textures();
        self.dispatch_preview_subscriptions(subs_primary, &requests);
        self.dispatch_preview_subscriptions(subs_prefetch, &requests);
    }

    fn active_grid_hold_preview(&self) -> Option<&GridHoldPress> {
        self.grid_hold_press.as_ref().filter(|p| p.preview_open)
    }

    fn cancel_grid_hold_preview(&mut self) -> bool {
        self.grid_hold_gen = self.grid_hold_gen.wrapping_add(1);
        let had = self.grid_hold_press.take();
        if had.is_some() {
            let _ = self.workspace_canvas.set_mouse_capture(false);
        }
        self.scheduler.clear_scope(QUICK_PREVIEW_SCOPE);
        self.previews.clear_pinned_scope(QUICK_PREVIEW_SCOPE.0);
        had.is_some_and(|p| p.preview_open)
    }

    fn sync_quick_preview_demand(&mut self, path: &Path, viewport: Size) {
        let display_path = thumbnail_display_path_for(
            path,
            self.developed,
            self.recipes.as_ref(),
            &self.companions,
        );
        let identity =
            render_identity_for_path(&display_path, self.developed, self.recipes.as_ref());
        let variant = quick_preview_variant(viewport.width, viewport.height, self.scale_factor);

        if matches!(
            self.previews
                .state_for_variant(&display_path, identity, RenderVariant::Full),
            PreviewState::Loaded(_)
        ) {
            self.previews
                .touch_for_variant(&display_path, identity, RenderVariant::Full);
            self.previews.set_pinned_for_scope(
                QUICK_PREVIEW_SCOPE.0,
                [(display_path, identity, RenderVariant::Full)],
            );
            self.scheduler.clear_scope(QUICK_PREVIEW_SCOPE);
            return;
        }

        if let PreviewState::Loaded(preview) =
            self.previews
                .state_for_variant(&display_path, identity, variant)
        {
            let satisfied_variant = preview.metadata.variant;
            self.previews
                .touch_for_variant(&display_path, identity, satisfied_variant);
            self.previews.set_pinned_for_scope(
                QUICK_PREVIEW_SCOPE.0,
                [(display_path, identity, satisfied_variant)],
            );
            self.scheduler.clear_scope(QUICK_PREVIEW_SCOPE);
            return;
        }

        self.previews.set_pinned_for_scope(
            QUICK_PREVIEW_SCOPE.0,
            [(display_path.clone(), identity, variant)],
        );
        if !self
            .previews
            .needs_work_for(&display_path, variant, identity)
        {
            self.scheduler.clear_scope(QUICK_PREVIEW_SCOPE);
            return;
        }

        let mut requests = HashMap::new();
        let subscribe = if let Some(req) = self.previews.begin_for(&display_path, variant, identity)
        {
            requests.insert((display_path.clone(), identity, variant), req);
            true
        } else {
            false
        };
        let recipe = if self.developed {
            self.recipes
                .as_ref()
                .and_then(|map| map.get(&display_path))
                .map(|entry| Arc::new(entry.recipe.clone()))
        } else {
            None
        };
        let demand = JobDemand {
            key: JobKey {
                path: display_path,
                variant,
                render_identity: identity,
                recipe,
            },
            priority: JobPriority::INTERACTIVE,
            subscribe,
        };
        let subs = self
            .scheduler
            .replace_scope(QUICK_PREVIEW_SCOPE, vec![demand]);
        self.drain_evicted_textures();
        self.dispatch_preview_subscriptions(subs, &requests);
    }

    fn request_asset_faces(&self, path: PathBuf) {
        let root = self.settings.root.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let faces = catalog::people::list_asset_faces(&root, &path).unwrap_or_default();
            AppMessage::AssetFacesLoaded { path, faces }
        });
    }

    fn dispatch_subscriptions(
        &self,
        subscriptions: Vec<Subscription>,
        requests: &HashMap<(PathBuf, RenderIdentity, RenderVariant), RequestId>,
    ) {
        let tx = self.async_bridge.sender();
        for sub in subscriptions {
            let cache_key = (
                sub.key.path.clone(),
                sub.key.render_identity,
                sub.key.variant,
            );
            let Some(&request) = requests.get(&cache_key) else {
                continue;
            };
            let tx_item = tx.clone();
            let path = sub.key.path;
            let identity = sub.key.render_identity;
            let variant = sub.key.variant;
            compio::runtime::spawn(async move {
                if let Ok(completion) = sub.receiver.await {
                    let _ = tx_item.unbounded_send(AppMessage::ThumbnailRendered {
                        path,
                        identity,
                        variant,
                        request,
                        completion,
                    });
                }
            })
            .detach();
        }
    }

    /// Canonical thumbnail variant shared across the Main Grid, Stories Index,
    /// Story Studio photo strips, and Story Picker so already-rendered grid
    /// thumbnails hit the memory & disk cache immediately instead of
    /// re-rendering at different widths.
    fn grid_thumbnail_variant(&self) -> RenderVariant {
        RenderVariant::Thumbnail {
            width: ((f64::from(DEFAULT_THUMBNAIL_WIDTH) * self.scale_factor).round() as u32)
                .max(128),
        }
    }

    fn resolve_grid_thumbnail(&self, path: &Path) -> (PathBuf, RenderIdentity) {
        let display_path = thumbnail_display_path_for(
            path,
            self.developed,
            self.recipes.as_ref(),
            &self.companions,
        );
        let identity =
            render_identity_for_path(&display_path, self.developed, self.recipes.as_ref());
        (display_path, identity)
    }

    fn cached_dimensions_for_assets(
        &self,
        asset_paths: &HashMap<i64, PathBuf>,
    ) -> HashMap<i64, (u32, u32)> {
        let variant = self.grid_thumbnail_variant();
        let mut dims = HashMap::with_capacity(asset_paths.len());
        for (&id, path) in asset_paths {
            let (display_path, identity) = self.resolve_grid_thumbnail(path);
            if let PreviewState::Loaded(preview) =
                self.thumbnails
                    .state_for_variant(&display_path, identity, variant)
            {
                let (w, h) = preview.metadata.effective_full_dimensions();
                if w > 0 && h > 0 {
                    dims.insert(id, (w, h));
                }
            }
        }
        dims
    }

    fn sync_grid_demand(&mut self, visible_rows: Range<usize>, metrics: GridMetrics) {
        if !self.is_grid_dir_view() {
            self.scheduler.clear_scope(GRID_SCOPE);
            self.scheduler.clear_scope(NEAR_GRID_SCOPE);
            self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
            return;
        }
        let images = self.visible_grid_images();
        if images.is_empty() {
            self.scheduler.clear_scope(GRID_SCOPE);
            self.scheduler.clear_scope(NEAR_GRID_SCOPE);
            self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
            return;
        }
        let variant = self.grid_thumbnail_variant();

        let vis_start = (visible_rows.start * metrics.columns).min(images.len());
        let vis_end = (visible_rows.end * metrics.columns).min(images.len());
        let near_start = (visible_rows.start.saturating_sub(2) * metrics.columns).min(images.len());
        let near_end =
            ((visible_rows.end + 3).min(metrics.total_rows) * metrics.columns).min(images.len());
        let idle_end =
            ((visible_rows.end + 6).min(metrics.total_rows) * metrics.columns).min(images.len());

        let mut requests = HashMap::new();
        let mut build_demands = |indices: Range<usize>, priority_fn: fn(i32) -> JobPriority| {
            let mut demands = Vec::new();
            for (rank, idx) in indices.enumerate() {
                let path = &images[idx];
                let display_path = thumbnail_display_path_for(
                    path,
                    self.developed,
                    self.recipes.as_ref(),
                    &self.companions,
                );
                let identity =
                    render_identity_for_path(&display_path, self.developed, self.recipes.as_ref());
                if !self
                    .thumbnails
                    .needs_work_for(&display_path, variant, identity)
                {
                    continue;
                }
                let subscribe = if let Some(req) =
                    self.thumbnails.begin_for(&display_path, variant, identity)
                {
                    requests.insert((display_path.clone(), identity, variant), req);
                    true
                } else {
                    false
                };
                let recipe = if self.developed {
                    self.recipes
                        .as_ref()
                        .and_then(|map| map.get(&display_path))
                        .map(|entry| Arc::new(entry.recipe.clone()))
                } else {
                    None
                };
                demands.push(JobDemand {
                    key: JobKey {
                        path: display_path,
                        variant,
                        render_identity: identity,
                        recipe,
                    },
                    priority: priority_fn(-(rank as i32)),
                    subscribe,
                });
            }
            demands
        };

        let vis_demands = build_demands(vis_start..vis_end, JobPriority::visible);
        let near_demands = build_demands(near_start..near_end, JobPriority::near_viewport);
        let idle_demands = build_demands(near_end..idle_end, JobPriority::speculative);

        let subs_vis = self.scheduler.replace_scope(GRID_SCOPE, vis_demands);
        let subs_near = self.scheduler.replace_scope(NEAR_GRID_SCOPE, near_demands);
        let subs_idle = self
            .scheduler
            .replace_scope(IDLE_PREFETCH_SCOPE, idle_demands);
        self.drain_evicted_textures();

        self.dispatch_subscriptions(subs_vis, &requests);
        self.dispatch_subscriptions(subs_near, &requests);
        self.dispatch_subscriptions(subs_idle, &requests);
    }

    fn sync_grid_scrollbar(&mut self, metrics: GridMetrics, viewport_h: f64) -> Result<()> {
        if !self.is_grid_dir_view() || metrics.total_height <= viewport_h + 1.0 {
            self.grid_scrollbar.set_visible(false)?;
            self.grid_scroll_y = 0.0;
            return Ok(());
        }
        let max_scroll = (metrics.total_height - viewport_h).max(0.0);
        self.grid_scroll_y = self.grid_scroll_y.clamp(0.0, max_scroll);
        let total = metrics.total_height.ceil().max(1.0) as usize;
        let page = (viewport_h.floor().max(1.0) as usize).min(total);
        self.grid_scrollbar.set_minimum(0)?;
        self.grid_scrollbar.set_maximum(total)?;
        self.grid_scrollbar.set_page(page)?;
        self.grid_scrollbar
            .set_pos(self.grid_scroll_y.round() as usize)?;
        self.grid_scrollbar.set_visible(true)?;
        Ok(())
    }

    fn rebuild_tree(&mut self) -> Result<()> {
        let filter_tokens: Vec<String> = self
            .tree_filter_query
            .split_whitespace()
            .map(|token| token.to_lowercase())
            .collect();
        let filter_active = !filter_tokens.is_empty();

        self.album_tree.clear()?;
        {
            let mut lookup = self.tree_lookup.borrow_mut();
            lookup.root = self.settings.root.clone();
            lookup.tree_to_node.clear();
            lookup.node_to_tree.clear();
            lookup.tree_to_path.clear();
            lookup.tree_parent.clear();
            lookup.tree_children.clear();
            lookup.tree_expandable.clear();
            lookup.hidden_container = None;
            lookup.hidden_subtrees = self.hidden_subtrees.clone();
            lookup.move_in_flight = self.album_move_in_flight;
            lookup.filter_active = filter_active;
        }

        if filter_active {
            return self.populate_filtered_tree(&filter_tokens);
        }

        let root = self.model.root();
        let _ = self.insert_tree_branch(None, 0, root, true)?;
        self.expand_loaded_branch(root, true)?;

        if !self.hidden_subtrees.is_empty() {
            let hidden_id = self.album_tree.insert_node(None, 1, "Hidden", true)?;
            {
                let mut lookup = self.tree_lookup.borrow_mut();
                lookup.hidden_container = Some(hidden_id);
                lookup.register_node(None, 1, hidden_id, HIDDEN_NODE, None, true);
            }
            let mut hidden_paths: Vec<PathBuf> = self.hidden_subtrees.iter().cloned().collect();
            hidden_paths.sort();
            for (idx, path) in hidden_paths.into_iter().enumerate() {
                if path.is_dir() {
                    let node = self.model.ensure_node(path);
                    let _ = self.insert_tree_branch(Some(hidden_id), idx, node, false)?;
                }
            }
            if self.expanded.contains(&HIDDEN_NODE) {
                self.album_tree.expand(hidden_id)?;
                let mut hidden_paths: Vec<PathBuf> = self.hidden_subtrees.iter().cloned().collect();
                hidden_paths.sort();
                for path in hidden_paths {
                    if let Some(node) = self.model.node_id(&path) {
                        self.expand_loaded_branch(node, false)?;
                    }
                }
            }
        }

        if let Some(selected_tree_id) = self
            .tree_lookup
            .borrow()
            .node_to_tree
            .get(&self.selected)
            .copied()
        {
            self.album_tree.select(Some(selected_tree_id))?;
        }
        Ok(())
    }

    fn collect_loaded_model_dirs(&self, node: NodeId, out: &mut Vec<PathBuf>) {
        if let Some(loaded) = self.model.loaded(node) {
            for &child in &loaded.children {
                let path = self.model.node(child).path.to_path_buf();
                out.push(path);
                self.collect_loaded_model_dirs(child, out);
            }
        }
    }

    fn populate_filtered_tree(&mut self, tokens: &[String]) -> Result<()> {
        let root_path = self.settings.root.clone();
        let mut candidates: Vec<PathBuf> = if let Some(ref indexed) = self.tree_dir_index {
            indexed.clone()
        } else {
            let mut loaded = Vec::new();
            self.collect_loaded_model_dirs(self.model.root(), &mut loaded);
            loaded
        };
        candidates.retain(|p| !self.hidden_subtrees.iter().any(|h| p.starts_with(h)));

        let mut children_by_parent: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        let mut seen: HashSet<PathBuf> = HashSet::from([root_path.clone()]);
        for path in candidates {
            let Ok(rel) = path.strip_prefix(&root_path) else {
                continue;
            };
            let rel_norm = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join("/");
            if !tokens.iter().all(|tok| rel_norm.contains(tok.as_str())) {
                continue;
            }
            // Add the matched folder and every ancestor up to `root_path`.
            let mut cur = path.clone();
            while cur != root_path {
                let Some(parent) = cur.parent().map(Path::to_path_buf) else {
                    break;
                };
                if seen.insert(cur.clone()) {
                    children_by_parent
                        .entry(parent.clone())
                        .or_default()
                        .push(cur.clone());
                }
                cur = parent;
            }
        }
        for children in children_by_parent.values_mut() {
            children.sort_by_cached_key(|p| path_display_name(p).to_lowercase());
        }

        let mut to_expand = Vec::new();
        self.insert_filtered_branch(None, 0, &root_path, &children_by_parent, &mut to_expand)?;
        for tid in to_expand {
            self.album_tree.expand(tid)?;
        }
        if let Some(selected_tree_id) = self
            .tree_lookup
            .borrow()
            .node_to_tree
            .get(&self.selected)
            .copied()
        {
            self.album_tree.select(Some(selected_tree_id))?;
        }
        Ok(())
    }

    fn insert_filtered_branch(
        &mut self,
        parent: Option<TreeNodeId>,
        index: usize,
        path: &Path,
        children_by_parent: &BTreeMap<PathBuf, Vec<PathBuf>>,
        to_expand: &mut Vec<TreeNodeId>,
    ) -> Result<TreeNodeId> {
        let node = self.model.ensure_node(path.to_path_buf());
        let children = children_by_parent
            .get(path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let expandable = !children.is_empty();
        let label = path_display_name(path);
        let tree_id = self
            .album_tree
            .insert_node(parent, index, label, expandable)?;
        {
            let mut lookup = self.tree_lookup.borrow_mut();
            lookup.register_node(
                parent,
                index,
                tree_id,
                node,
                Some(path.to_path_buf()),
                expandable,
            );
        }
        if expandable {
            to_expand.push(tree_id);
        }
        for (child_idx, child_path) in children.iter().enumerate() {
            self.insert_filtered_branch(
                Some(tree_id),
                child_idx,
                child_path,
                children_by_parent,
                to_expand,
            )?;
        }
        Ok(tree_id)
    }

    fn invalidate_tree_dir_index(&mut self) {
        self.tree_dir_index_cancel.store(true, Ordering::Relaxed);
        self.tree_dir_index_cancel = Arc::new(AtomicBool::new(false));
        self.tree_dir_index = None;
        self.tree_dir_index_loading = false;
        self.tree_dir_index_gen = self.tree_dir_index_gen.wrapping_add(1);
    }

    fn request_tree_dir_index(&mut self) {
        if self.tree_dir_index.is_some() || self.tree_dir_index_loading {
            return;
        }
        self.tree_dir_index_loading = true;
        self.tree_dir_index_gen = self.tree_dir_index_gen.wrapping_add(1);
        let generation = self.tree_dir_index_gen;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.tree_dir_index_cancel = Arc::clone(&cancelled);
        let root = self.settings.root.clone();
        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let guard = broker.track_task(
                TrackedTaskKind::DirectoryScan,
                "Indexing folders for filter",
                TaskPriority::Visible,
                TrackedTaskStatus::Queued,
                Some(Arc::clone(&cancelled)),
            );
            let Some(_permit) = broker.acquire(
                rekesz::scheduler::ResourceKind::DiskIo,
                TaskPriority::Visible,
                &cancelled,
            ) else {
                return AppMessage::TreeDirIndexLoaded {
                    generation,
                    dirs: Vec::new(),
                    cancelled: true,
                };
            };
            guard.set_status(TrackedTaskStatus::Running);
            let dirs = collect_subdirectories(&root, &cancelled);
            let was_cancelled = cancelled.load(Ordering::Relaxed);
            AppMessage::TreeDirIndexLoaded {
                generation,
                dirs,
                cancelled: was_cancelled,
            }
        });
    }

    fn scroll_to_selected_tree_node(&mut self) -> Result<()> {
        let selected = self.selected;
        let selected_path = self.model.node(selected).path.to_path_buf();

        // If an active filter hides the currently selected album, clear the
        // filter first so the user lands directly on the real folder.
        let filter_active = !self.tree_filter_query.trim().is_empty();
        if filter_active
            && !self
                .tree_lookup
                .borrow()
                .node_to_tree
                .contains_key(&selected)
        {
            self.tree_filter_query.clear();
            self.tree_filter_edit.set_text("")?;
            self.rebuild_tree()?;
        }

        // Fast path: if `selected` is already present in `album_tree`, expand
        // its tree ancestors, select, and scroll directly without firing any
        // loads or disturbing `main_view`.
        if let Some(tid) = self
            .tree_lookup
            .borrow()
            .node_to_tree
            .get(&selected)
            .copied()
        {
            let is_filtered = !self.tree_filter_query.trim().is_empty();
            let mut ancestor_pairs = Vec::new();
            {
                let lookup = self.tree_lookup.borrow();
                let mut cur = lookup.tree_parent.get(&tid).copied().flatten();
                while let Some(pid) = cur {
                    let pnode = lookup.tree_to_node.get(&pid).copied();
                    ancestor_pairs.push((pid, pnode));
                    cur = lookup.tree_parent.get(&pid).copied().flatten();
                }
            }
            for (pid, pnode) in ancestor_pairs.into_iter().rev() {
                if !is_filtered && let Some(pnode) = pnode {
                    self.expanded.insert(pnode);
                }
                self.album_tree.expand(pid)?;
            }
            self.album_tree.select(Some(tid))?;
            self.album_tree.scroll_to(tid)?;
            self.pending_target = None;
            return Ok(());
        }

        // Slow path: `selected` is deeper than the currently loaded tree
        // branches (e.g. selected while filtered, then filter cleared). Load
        // only its ancestor chain and scroll to it once inserted, preserving
        // `main_view` (`open_dir: false`).
        let hidden_root = self
            .hidden_subtrees
            .iter()
            .find(|hidden| selected_path.starts_with(hidden))
            .cloned();
        let mut to_reload = Vec::new();
        if let Some(hroot) = hidden_root {
            self.expanded.insert(HIDDEN_NODE);
            if let Some(hidden_tid) = self.tree_lookup.borrow().hidden_container {
                self.album_tree.expand(hidden_tid)?;
            }
            if let Some(parent) = selected_path.parent()
                && parent.starts_with(&hroot)
                && let Ok(rel) = parent.strip_prefix(&hroot)
            {
                let mut cur = hroot;
                let mut ancestors = vec![cur.clone()];
                for comp in rel.components() {
                    cur.push(comp);
                    ancestors.push(cur.clone());
                }
                for ancestor in ancestors {
                    if let Some(node) = self.model.node_id(&ancestor) {
                        self.expanded.insert(node);
                        if matches!(self.model.node(node).contents, DirectoryContents::Error(_)) {
                            self.model.invalidate(node);
                        }
                        if matches!(self.model.node(node).contents, DirectoryContents::Unloaded)
                            && !to_reload.contains(&node)
                        {
                            to_reload.push(node);
                        }
                    } else {
                        self.pending_expand_paths.insert(ancestor);
                    }
                }
            }
        } else if let Some(parent) = selected_path.parent()
            && parent.starts_with(&self.settings.root)
        {
            self.queue_expand_ancestors(parent, &mut to_reload);
        }

        self.pending_target = Some(PendingTreeTarget {
            path: selected_path,
            select: true,
            open_dir: false,
        });
        for node in to_reload {
            self.request_directory_load(node);
        }
        Ok(())
    }

    fn insert_tree_branch(
        &mut self,
        parent: Option<TreeNodeId>,
        index: usize,
        node: NodeId,
        skip_hidden: bool,
    ) -> Result<TreeNodeId> {
        let path = self.model.node(node).path.to_path_buf();
        let label = path_display_name(&path);
        let children: Vec<NodeId> = self
            .model
            .loaded(node)
            .map(|contents| {
                contents
                    .children
                    .iter()
                    .copied()
                    .filter(|child| {
                        !skip_hidden
                            || !self
                                .hidden_subtrees
                                .iter()
                                .any(|hidden| self.model.node(*child).path.starts_with(hidden))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let expandable = self.model.loaded(node).is_none() || !children.is_empty();
        let tree_id = self
            .album_tree
            .insert_node(parent, index, label, expandable)?;
        {
            let mut lookup = self.tree_lookup.borrow_mut();
            lookup.register_node(parent, index, tree_id, node, Some(path), expandable);
        }
        for (child_idx, child) in children.into_iter().enumerate() {
            let _ = self.insert_tree_branch(Some(tree_id), child_idx, child, skip_hidden)?;
        }
        Ok(tree_id)
    }

    /// Incrementally updates a single loaded node in `album_tree` without
    /// calling `album_tree.clear()`, avoiding whole-tree refill flicker and
    /// preserving scroll/expansion state when selecting or expanding an album
    /// for the first time.
    fn sync_loaded_tree_node(&mut self, node: NodeId) -> Result<()> {
        if !self.tree_filter_query.trim().is_empty() {
            return Ok(());
        }
        // If loading `node` just discovered a hidden subtree that is not yet
        // mounted under the `Hidden` container, rebuild so it becomes reachable.
        if !self.hidden_subtrees.is_empty()
            && let Some(contents) = self.model.loaded(node)
        {
            let lookup = self.tree_lookup.borrow();
            let has_unmounted_hidden = contents.children.iter().any(|child| {
                let p = self.model.node(*child).path.as_ref();
                self.hidden_subtrees.contains(p) && !lookup.node_to_tree.contains_key(child)
            });
            drop(lookup);
            if has_unmounted_hidden {
                return self.rebuild_tree();
            }
        }
        let Some(old_tree_id) = self.tree_lookup.borrow().node_to_tree.get(&node).copied() else {
            return self.rebuild_tree();
        };
        let node_path = self.model.node(node).path.to_path_buf();
        let skip_hidden = !self
            .hidden_subtrees
            .iter()
            .any(|hidden| node_path.starts_with(hidden));
        let desired_children: Vec<NodeId> = self
            .model
            .loaded(node)
            .map(|contents| {
                contents
                    .children
                    .iter()
                    .copied()
                    .filter(|child| {
                        !skip_hidden
                            || !self
                                .hidden_subtrees
                                .iter()
                                .any(|hidden| self.model.node(*child).path.starts_with(hidden))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let desired_expandable = self.model.loaded(node).is_none() || !desired_children.is_empty();

        let (
            parent_tree_id,
            sibling_index,
            existing_children,
            existing_child_nodes,
            was_expandable,
        ) = {
            let lookup = self.tree_lookup.borrow();
            let parent_tree_id = lookup.tree_parent.get(&old_tree_id).copied().flatten();
            let sibling_index = lookup
                .tree_children
                .get(&parent_tree_id)
                .and_then(|siblings| siblings.iter().position(|&id| id == old_tree_id))
                .unwrap_or(0);
            let existing_children = lookup
                .tree_children
                .get(&Some(old_tree_id))
                .cloned()
                .unwrap_or_default();
            let existing_child_nodes: Vec<NodeId> = existing_children
                .iter()
                .filter_map(|tid| lookup.tree_to_node.get(tid).copied())
                .collect();
            let was_expandable = lookup
                .tree_expandable
                .get(&old_tree_id)
                .copied()
                .unwrap_or(false);
            (
                parent_tree_id,
                sibling_index,
                existing_children,
                existing_child_nodes,
                was_expandable,
            )
        };

        if existing_child_nodes == desired_children && was_expandable == desired_expandable {
            self.expand_loaded_branch(node, skip_hidden)?;
            return Ok(());
        }

        if desired_children.is_empty() {
            if was_expandable != desired_expandable {
                // Insert the non-expandable replacement node BEFORE removing
                // the old node so the parent never temporarily drops to 0
                // children (which auto-collapses on Win32) and selection stays
                // pinned without jumping to a sibling.
                let label = path_display_name(&node_path);
                let new_tree_id = self.album_tree.insert_node(
                    parent_tree_id,
                    sibling_index,
                    label,
                    desired_expandable,
                )?;
                {
                    let mut lookup = self.tree_lookup.borrow_mut();
                    lookup.register_node(
                        parent_tree_id,
                        sibling_index,
                        new_tree_id,
                        node,
                        Some(node_path),
                        desired_expandable,
                    );
                }
                if self.selected == node {
                    self.album_tree.select(Some(new_tree_id))?;
                }
                self.album_tree.remove_node(old_tree_id)?;
                self.tree_lookup
                    .borrow_mut()
                    .remove_subtree_entries(old_tree_id);
            } else {
                for stale_tid in existing_children {
                    self.album_tree.remove_node(stale_tid)?;
                    self.tree_lookup
                        .borrow_mut()
                        .remove_subtree_entries(stale_tid);
                }
            }
            return Ok(());
        }

        // Insert updated children before removing any stale ones so `old_tree_id`
        // never temporarily reaches 0 children and never collapses on Win32.
        for (child_idx, child) in desired_children.into_iter().enumerate() {
            let _ = self.insert_tree_branch(Some(old_tree_id), child_idx, child, skip_hidden)?;
        }
        self.tree_lookup
            .borrow_mut()
            .tree_expandable
            .insert(old_tree_id, true);

        if !existing_children.is_empty() {
            if let Some(new_sel_tid) = self
                .tree_lookup
                .borrow()
                .node_to_tree
                .get(&self.selected)
                .copied()
            {
                self.album_tree.select(Some(new_sel_tid))?;
            }
            for stale_tid in existing_children {
                self.album_tree.remove_node(stale_tid)?;
                self.tree_lookup
                    .borrow_mut()
                    .remove_subtree_entries(stale_tid);
            }
        }

        self.expand_loaded_branch(node, skip_hidden)?;
        Ok(())
    }

    fn expand_loaded_branch(&mut self, node: NodeId, skip_hidden: bool) -> Result<()> {
        if !self.expanded.contains(&node) {
            return Ok(());
        }
        if let Some(tree_id) = self.tree_lookup.borrow().node_to_tree.get(&node).copied() {
            self.album_tree.expand(tree_id)?;
        }
        let children: Vec<NodeId> = self
            .model
            .loaded(node)
            .map(|contents| {
                contents
                    .children
                    .iter()
                    .copied()
                    .filter(|child| {
                        !skip_hidden
                            || !self
                                .hidden_subtrees
                                .iter()
                                .any(|hidden| self.model.node(*child).path.starts_with(hidden))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for child in children {
            self.expand_loaded_branch(child, skip_hidden)?;
        }
        Ok(())
    }

    fn ancestors_expanded(&self, target_path: &Path) -> bool {
        let Some(parent) = target_path.parent() else {
            return true;
        };
        let Ok(rel) = parent.strip_prefix(&self.settings.root) else {
            return false;
        };
        let mut cur = self.settings.root.clone();
        if !self.expanded.contains(&self.model.root()) {
            return false;
        }
        for comp in rel.components() {
            cur.push(comp);
            let Some(node) = self.model.node_id(&cur) else {
                return false;
            };
            if !self.expanded.contains(&node) {
                return false;
            }
        }
        true
    }

    fn queue_expand_ancestors(&mut self, target_dir: &Path, to_reload: &mut Vec<NodeId>) {
        let Ok(rel) = target_dir.strip_prefix(&self.settings.root) else {
            return;
        };
        let mut cur = self.settings.root.clone();
        let mut ancestors = vec![cur.clone()];
        for comp in rel.components() {
            cur.push(comp);
            ancestors.push(cur.clone());
        }
        for ancestor in ancestors {
            if let Some(node) = self.model.node_id(&ancestor) {
                self.expanded.insert(node);
                if matches!(self.model.node(node).contents, DirectoryContents::Error(_)) {
                    self.model.invalidate(node);
                }
                if matches!(self.model.node(node).contents, DirectoryContents::Unloaded)
                    && !to_reload.contains(&node)
                {
                    to_reload.push(node);
                }
            } else {
                self.pending_expand_paths.insert(ancestor);
            }
        }
    }

    fn refresh_people_subview(&mut self) {
        self.people_state.face_context_overrides.clear();
        self.people_state.face_selection.clear();
        match self.people_state.subview.clone() {
            PeopleSubView::Overview => self.load_people_overview(),
            PeopleSubView::PersonDetail {
                person_id,
                person_name,
            } => self.load_people_faces(1, Some(person_id), Some(person_name), false),
            PeopleSubView::ReviewQueue => self.load_people_faces(2, None, None, false),
            PeopleSubView::UnnamedFaces => self.load_people_faces(0, None, None, false),
            PeopleSubView::Triage(triage) => match triage.source {
                TriageQueueSource::ReviewQueue => self.load_people_faces(2, None, None, true),
                TriageQueueSource::Person => {
                    self.load_people_faces(1, triage.person_id, triage.person_name, true)
                }
            },
        }
        self.sync_people_accessibility();
    }

    fn apply_album_moves(
        &mut self,
        moved: &[(PathBuf, PathBuf)],
        primary_dest: Option<PathBuf>,
    ) -> Result<()> {
        if moved.is_empty() {
            return Ok(());
        }

        let selected_path_before = self.selected_dir_path();
        let selected_inside = moved
            .iter()
            .any(|(from, _)| selected_path_before.starts_with(from));
        let recursive_active_or_loading =
            self.recursive_images.is_some() || self.recursive_in_flight;
        let recursive_affected = recursive_active_or_loading
            && !selected_inside
            && moved.iter().any(|(from, to)| {
                from.starts_with(&selected_path_before) || to.starts_with(&selected_path_before)
            });
        let recursive_needs_restart =
            recursive_affected || (selected_inside && self.recursive_in_flight);
        if selected_inside || recursive_affected {
            self.cancel_grid_hold_preview();
        }

        self.hidden_subtrees = controller::relocate_set(&self.hidden_subtrees, moved);
        self.selections_by_dir = controller::relocate_selections(&self.selections_by_dir, moved);
        if let Some(recipes) = &self.recipes {
            self.recipes = Some(controller::relocate_recipes(recipes, moved));
        }
        self.companions = std::mem::take(&mut self.companions)
            .into_iter()
            .map(|(k, v)| {
                (
                    controller::relocated_by(&k, moved),
                    controller::relocated_by(&v, moved),
                )
            })
            .collect();
        self.capture_times = std::mem::take(&mut self.capture_times)
            .into_iter()
            .map(|(k, v)| (controller::relocated_by(&k, moved), v))
            .collect();
        self.photo_coordinates = std::mem::take(&mut self.photo_coordinates)
            .into_iter()
            .map(|(k, v)| (controller::relocated_by(&k, moved), v))
            .collect();
        if let Some((_, paths)) = &mut self.person_filter {
            *paths = controller::relocate_set(paths, moved);
        }
        if let Some(rec) = &mut self.recursive_images {
            let selected_path_after = controller::relocated_by(&selected_path_before, moved);
            let old_paths: Vec<PathBuf> = rec
                .paths
                .iter()
                .map(|img| controller::relocated_by(img, moved))
                .collect();
            rec.paths = old_paths
                .iter()
                .filter(|img| img.starts_with(&selected_path_after))
                .cloned()
                .collect();
            if let Some(order) = &mut rec.pending_capture_order {
                *order = order
                    .iter()
                    .map(|img| controller::relocated_by(img, moved))
                    .filter(|img| img.starts_with(&selected_path_after))
                    .collect();
                if *order == rec.paths {
                    rec.pending_capture_order = None;
                }
            }
            rec.capture_times = std::mem::take(&mut rec.capture_times)
                .into_iter()
                .map(|(k, v)| (controller::relocated_by(&k, moved), v))
                .filter(|(k, _)| k.starts_with(&selected_path_after))
                .collect();
            rec.coordinates = std::mem::take(&mut rec.coordinates)
                .into_iter()
                .map(|(k, v)| (controller::relocated_by(&k, moved), v))
                .filter(|(k, _)| k.starts_with(&selected_path_after))
                .collect();
            rec.companions = std::mem::take(&mut rec.companions)
                .into_iter()
                .map(|(k, v)| {
                    (
                        controller::relocated_by(&k, moved),
                        controller::relocated_by(&v, moved),
                    )
                })
                .filter(|(k, _)| k.starts_with(&selected_path_after))
                .collect();
            if rec.paths.len() != old_paths.len()
                && let MainView::Dir(_, sel) = &mut self.main_view
            {
                *sel = remap_image_selection_to_paths(sel, &old_paths, &rec.paths);
            }
        }
        if let Some(target) = &mut self.grid_context_target {
            *target = controller::relocated_by(target, moved);
        }
        self.pending_expand_paths = controller::relocate_set(&self.pending_expand_paths, moved);
        if let Some(target) = &mut self.pending_target {
            target.path = controller::relocated_by(&target.path, moved);
        }
        match &mut self.main_view {
            MainView::Dir(path, _) => *path = controller::relocated_by(path, moved),
            MainView::Image(state) => state.path = controller::relocated_by(&state.path, moved),
        }

        let mut to_reload = Vec::new();
        for (from_abs, to_abs) in moved {
            for node in self.model.relocate_subtree(from_abs, to_abs) {
                if matches!(
                    self.model.node(node).contents,
                    DirectoryContents::Loading(_)
                ) {
                    self.model.invalidate(node);
                    if !to_reload.contains(&node) {
                        to_reload.push(node);
                    }
                }
            }
            self.model.apply_moved_in_loaded_parents(from_abs, to_abs);

            // If either parent had an in-flight scan started before the move,
            // restart it so stale results cannot re-introduce the old layout.
            for parent in [from_abs.parent(), to_abs.parent()].into_iter().flatten() {
                if let Some(parent_node) = self.model.node_id(parent)
                    && matches!(
                        self.model.node(parent_node).contents,
                        DirectoryContents::Loading(_)
                    )
                {
                    self.model.invalidate(parent_node);
                    if !to_reload.contains(&parent_node) {
                        to_reload.push(parent_node);
                    }
                }
            }
        }

        // Preserve all currently expanded branches and ensure the primary
        // destination parent (and its ancestors) are expanded so the moved
        // album is immediately visible where it was dropped.
        if let Some(ref dest) = primary_dest
            && let Some(dest_parent) = dest.parent()
        {
            self.queue_expand_ancestors(dest_parent, &mut to_reload);
        }

        self.invalidate_tree_dir_index();
        if !self.tree_filter_query.trim().is_empty() {
            self.request_tree_dir_index();
        }
        self.rebuild_tree()?;
        if let Some(dest) = primary_dest {
            if let Some(moved_node) = self.model.node_id(&dest)
                && let Some(moved_tree_id) = self
                    .tree_lookup
                    .borrow()
                    .node_to_tree
                    .get(&moved_node)
                    .copied()
                && self.ancestors_expanded(&dest)
            {
                self.album_tree.scroll_to(moved_tree_id)?;
                self.pending_target = None;
            } else {
                self.pending_target = Some(PendingTreeTarget {
                    path: dest,
                    select: false,
                    open_dir: false,
                });
            }
        }

        for node in to_reload {
            self.request_directory_load(node);
        }
        // If `relocate_subtree` cancelled an in-flight metadata load on the
        // selected album, restart enrichment against its relocated paths.
        if selected_inside {
            self.request_metadata_load(self.selected);
        }
        if recursive_needs_restart {
            self.start_recursive_grid();
        } else {
            self.maybe_request_selection_members();
        }
        self.map_state.active_card = None;
        let _ = self.map_popover.hide();
        if self.directory_view_mode == DirectoryViewMode::Map {
            self.sync_map_photos();
            self.schedule_map_render();
        }
        if self.directory_view_mode == DirectoryViewMode::People {
            self.refresh_people_subview();
        }
        // Relocate any cached or queued Photo Stories paths so an open Studio
        // never saves stale directories after an album move/rename.
        for path in self.stories_canvas.asset_paths.values_mut() {
            *path = controller::relocated_by(path, moved);
        }
        for pending in &mut self.pending_story_save_queue {
            for src in &mut pending.story.sources {
                src.directory = controller::relocated_by(&src.directory, moved);
            }
        }
        if let Some(studio) = self.story_studio.as_mut() {
            let sources_changed = studio.relocate_paths(moved);
            let old_active_dir = self.story_picker.active_dir.clone();
            let picker_tree_affected = old_active_dir.as_ref().is_some_and(|active| {
                moved.iter().any(|(from, to)| {
                    active.starts_with(from) || from.starts_with(active) || to.starts_with(active)
                })
            });
            if let Some(dir) = &mut self.story_picker.active_dir {
                *dir = controller::relocated_by(dir, moved);
            }
            for p in &mut self.story_picker.dir_images {
                *p = controller::relocated_by(p, moved);
            }
            self.story_picker.selected_paths = self
                .story_picker
                .selected_paths
                .drain()
                .map(|p| controller::relocated_by(&p, moved))
                .collect();
            self.story_picker.used_paths = self
                .story_picker
                .used_paths
                .drain()
                .map(|p| controller::relocated_by(&p, moved))
                .collect();
            let story_clone = studio.story.clone();
            let cached_dims = self.cached_dimensions_for_assets(&self.stories_canvas.asset_paths);
            if let Some(server) = &self.story_preview_server {
                server.seed_assets(
                    &self.stories_canvas.asset_paths,
                    &cached_dims,
                    self.recipes.as_ref(),
                );
                server.update_story_async(self.stories_index.site_config.clone(), story_clone);
            }
            if sources_changed || picker_tree_affected {
                // Force a fresh recursive scan when active_dir or any descendant moved/renamed
                // so in-flight scans can't leave stale paths or a blank picker.
                if picker_tree_affected {
                    self.story_picker.active_dir = None;
                }
                self.sync_story_picker_sources_and_load()?;
            } else {
                self.recompute_story_picker_candidates();
            }
            self.sync_stories_chrome()?;
        } else if self.directory_view_mode == DirectoryViewMode::Stories {
            self.load_stories_index();
        }
        self.refresh_story_usage_async();
        self.update_header()?;
        let status = self.status_text();
        self.status_label.set_text(status)?;
        Ok(())
    }

    fn apply_album_move_outcome(&mut self, outcome: MoveOutcome) -> Result<()> {
        let mut moved: Vec<(PathBuf, PathBuf)> = outcome
            .also_moved
            .into_iter()
            .map(|(from, to)| (self.settings.root.join(from), self.settings.root.join(to)))
            .collect();
        let to_abs = self.settings.root.join(&outcome.to);
        moved.push((self.settings.root.join(&outcome.from), to_abs.clone()));
        self.apply_album_moves(&moved, Some(to_abs))
    }

    fn reload_library_tree(&mut self, select_path: Option<PathBuf>) -> Result<()> {
        let root_path = self.settings.root.clone();
        self.model = DirectoryModel::new(root_path.clone());
        let root = self.model.root();
        self.selected = root;
        self.expanded = HashSet::from([root]);
        self.pending_expand_paths.clear();
        self.pending_target = select_path.as_ref().and_then(|target| {
            (*target != root_path).then(|| PendingTreeTarget {
                path: target.clone(),
                select: true,
                open_dir: true,
            })
        });
        self.cancel_grid_hold_preview();
        self.clear_recursive_grid();
        self.clear_selection_members_state();
        self.selection_mode = GridSelectionMode::Default;
        self.grid_scroll_y = 0.0;
        let mut unused_reloads = Vec::new();
        if let Some(ref target) = select_path
            && *target != root_path
        {
            let expand_target = target.parent().unwrap_or(target);
            self.queue_expand_ancestors(expand_target, &mut unused_reloads);
        }
        self.main_view = MainView::Dir(root_path, ImageSelection::default());
        if !self.tree_filter_query.is_empty() {
            self.tree_filter_query.clear();
            let _ = self.tree_filter_edit.set_text("");
        }
        self.invalidate_tree_dir_index();
        self.rebuild_tree()?;
        self.request_directory_load(root);
        self.update_header()?;
        Ok(())
    }

    async fn confirm_and_move_album(
        &mut self,
        album: PathBuf,
        new_parent: PathBuf,
    ) -> Result<bool> {
        let album_name = path_display_name(&album);
        let root = self.settings.root.clone();
        match album_move::inspect(&root, &album, &new_parent) {
            Ok(_) => {
                let contents = album_move::scan_album_contents(
                    &album,
                    self.settings.pair_preference.into(),
                    &self.hidden_subtrees,
                );
                let parent_label = new_parent
                    .strip_prefix(&root)
                    .ok()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| album_move::LIBRARY_ROOT_LABEL.to_owned());
                let body = format!(
                    "Move “{album_name}” ({}) into {parent_label}?\n\nThe folder will be moved on disk and all catalog records, recipes, faces, and selections will be updated.",
                    contents.summary()
                );
                let init = AlbumMoveConfirmInit {
                    owner: self.window.as_window(),
                    title: "Move Album".to_owned(),
                    body,
                    confirm_label: "Move".to_owned(),
                    show_cancel: true,
                };
                if AlbumMoveConfirmDialog::run_until_event(init).await? == ConfirmResult::Confirmed
                {
                    self.start_album_move(album, new_parent)?;
                }
            }
            Err(problem) => {
                let body = format_move_problem(&root, &album_name, &new_parent, &problem);
                let init = AlbumMoveConfirmInit {
                    owner: self.window.as_window(),
                    title: "Cannot Move Album".to_owned(),
                    body,
                    confirm_label: "OK".to_owned(),
                    show_cancel: false,
                };
                let _ = AlbumMoveConfirmDialog::run_until_event(init).await?;
            }
        }
        Ok(true)
    }

    fn start_album_move(&mut self, album: PathBuf, new_parent: PathBuf) -> Result<()> {
        self.cancel_ensure_thumbnails();
        let album_name = path_display_name(&album);
        self.album_move_in_flight = true;
        self.tree_lookup.borrow_mut().move_in_flight = true;
        let work_id = self.work.start(format!("Moving “{album_name}”…"));
        let status = self.status_text();
        self.status_label.set_text(status)?;
        let root = self.settings.root.clone();
        let tx = self.async_bridge.sender();
        let target_parent = new_parent.clone();
        spawn_blocking_msg(tx, move || {
            let mut recovered = Vec::new();
            let result =
                album_move::perform_reporting(&root, &album, &target_parent, &mut recovered, None);
            AppMessage::AlbumMoveCompleted {
                work_id,
                album_name,
                new_parent: target_parent,
                recovered,
                result,
            }
        });
        Ok(())
    }

    async fn prompt_and_rename_album(&mut self, album: PathBuf) -> Result<bool> {
        if album == self.settings.root || self.album_move_in_flight {
            return Ok(false);
        }
        let init = AlbumRenameInit {
            owner: self.window.as_window(),
            root: self.settings.root.clone(),
            album: album.clone(),
        };
        if let AlbumRenameResult::Renamed(new_name) =
            AlbumRenameDialog::run_until_event(init).await?
        {
            self.cancel_ensure_thumbnails();
            let album_name = path_display_name(&album);
            self.album_move_in_flight = true;
            self.tree_lookup.borrow_mut().move_in_flight = true;
            let work_id = self
                .work
                .start(format!("Renaming “{album_name}” to “{new_name}”…"));
            let status = self.status_text();
            self.status_label.set_text(status)?;
            let root = self.settings.root.clone();
            let tx = self.async_bridge.sender();
            spawn_blocking_msg(tx, move || {
                let mut recovered = Vec::new();
                let result =
                    album_move::rename_reporting(&root, &album, &new_name, &mut recovered, None);
                AppMessage::AlbumRenameCompleted {
                    work_id,
                    album_name,
                    new_name,
                    recovered,
                    result,
                }
            });
        }
        Ok(true)
    }

    async fn prompt_and_pick_move_destination(&mut self, album: PathBuf) -> Result<bool> {
        if album == self.settings.root || self.album_move_in_flight {
            return Ok(false);
        }
        let init = AlbumMovePickerInit {
            owner: self.window.as_window(),
            root: self.settings.root.clone(),
            album: album.clone(),
        };
        if let AlbumMovePickerResult::Selected(dest_parent) =
            AlbumMovePickerDialog::run_until_event(init).await?
        {
            self.start_album_move(album, dest_parent)?;
        }
        Ok(true)
    }

    fn toggle_selection_member(&mut self, selection_name: &str, path: &Path) {
        let dir = self.selected_dir_path();
        if let Some(sel) = self
            .selections_by_dir
            .entry(dir)
            .or_default()
            .iter_mut()
            .find(|s| s.name == selection_name)
        {
            if let Some(pos) = sel.members.iter().position(|p| p == path) {
                sel.members.remove(pos);
            } else {
                sel.members.push(path.to_path_buf());
            }
        }
        self.persist_current_dir_selections();
    }

    fn selected_popover_selection_name(&self) -> Option<String> {
        let list = self.current_dir_selections();
        for (idx, sel) in list.iter().enumerate() {
            if self.sel_popover_list.is_selected(idx).unwrap_or(false) {
                return Some(sel.name.clone());
            }
        }
        list.first().map(|s| s.name.clone())
    }

    fn open_image_in_viewer(&mut self, path: PathBuf) -> Result<()> {
        self.cancel_grid_hold_preview();
        let _ = self.tooltip_popover.hide();
        self.active_grid_tooltip = None;
        self.viewer_faces.clear();
        self.viewer_rendered_rect = None;
        self.viewer_pan_drag = None;
        self.viewer_wheel_delta_y = 0.0;
        self.viewer_draw_face_start = None;
        self.viewer_draw_face_rect = None;
        let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
        self.main_view = MainView::Image(ImageViewState::new(path.clone()));
        self.scheduler.clear_scope(GRID_SCOPE);
        self.scheduler.clear_scope(NEAR_GRID_SCOPE);
        self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
        self.sync_viewer_demand(&path);
        self.request_asset_faces(path);
        self.update_header()?;
        Ok(())
    }

    fn close_image_viewer(&mut self) -> Result<()> {
        self.viewer_pan_drag = None;
        self.viewer_wheel_delta_y = 0.0;
        self.viewer_draw_face_start = None;
        self.viewer_draw_face_rect = None;
        let _ = self.workspace_canvas.set_mouse_capture(false);
        let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
        self.scheduler.clear_scope(IMAGE_SCOPE);
        self.scheduler.clear_scope(IMAGE_PREFETCH_SCOPE);
        let dir = self.selected_dir_path();
        self.main_view = MainView::Dir(dir, ImageSelection::default());
        self.update_header()?;
        Ok(())
    }

    fn navigate_viewer(&mut self, delta: isize) -> Result<bool> {
        let current = match &self.main_view {
            MainView::Image(state) => state.path.clone(),
            MainView::Dir(_, _) => return Ok(false),
        };
        let images = self.visible_grid_images();
        let Some(pos) = images.iter().position(|p| p == &current) else {
            return Ok(false);
        };
        let next_idx = if delta < 0 {
            pos.saturating_sub((-delta) as usize)
        } else {
            (pos + delta as usize).min(images.len().saturating_sub(1))
        };
        if next_idx == pos {
            return Ok(false);
        }
        self.open_image_in_viewer(images[next_idx].clone())?;
        Ok(true)
    }

    fn toggle_viewer_zoom(&mut self) -> Result<bool> {
        let MainView::Image(state) = &mut self.main_view else {
            return Ok(false);
        };
        match state.zoom {
            ZoomLevel::FitWindow => {
                state.zoom = ZoomLevel::ActualSize;
                state.pan = (0.0, 0.0);
                let _ = self.workspace_canvas.set_cursor(CursorShape::OpenHand);
            }
            ZoomLevel::ActualSize => {
                state.zoom = ZoomLevel::FitWindow;
                state.pan = (0.0, 0.0);
                let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
            }
        }
        Ok(true)
    }

    fn active_inspector_path(&self) -> Option<PathBuf> {
        match &self.main_view {
            MainView::Image(state) => Some(state.path.clone()),
            MainView::Dir(_, sel) => {
                let images = self.visible_grid_images();
                sel.focused
                    .or_else(|| sel.indices.iter().next().copied())
                    .and_then(|idx| images.get(idx).cloned())
            }
        }
    }

    fn export_sources_for_current_context(&self) -> (Vec<(PathBuf, Option<SystemTime>)>, String) {
        let paths: Vec<PathBuf> = match &self.main_view {
            MainView::Image(state) => vec![state.path.clone()],
            MainView::Dir(_, sel) => {
                let images = self.visible_grid_images();
                if sel.indices.is_empty() {
                    images
                } else {
                    sel.indices
                        .iter()
                        .filter_map(|&idx| images.get(idx).cloned())
                        .collect()
                }
            }
        };
        let label = format!(
            "{} from {}",
            photo_count_label(paths.len()),
            path_display_name(&self.selected_dir_path())
        );
        let sources = paths
            .into_iter()
            .map(|p| {
                let t = self.capture_times.get(&p).copied();
                (p, t)
            })
            .collect();
        (sources, label)
    }

    async fn launch_export_dialog(
        &mut self,
        sources: Vec<(PathBuf, Option<SystemTime>)>,
        scope_label: String,
    ) -> Result<bool> {
        let dismissed = self.cancel_grid_hold_preview();
        if sources.is_empty() {
            return Ok(dismissed);
        }
        let init = ExportDialogInit {
            owner: self.window.as_window(),
            sources: sources.clone(),
            scope_label: scope_label.clone(),
            settings: self.settings.export.clone(),
        };
        if let ExportDialogResult::Export(export_settings) =
            ExportDialog::run_until_event(init).await?
        {
            self.settings.export = export_settings.clone();
            let _ = config::save(&self.settings_path, &self.settings);
            self.start_background_export(sources, scope_label, export_settings)?;
            return Ok(true);
        }
        Ok(dismissed)
    }

    fn start_background_export(
        &mut self,
        sources: Vec<(PathBuf, Option<SystemTime>)>,
        scope_label: String,
        export_settings: ExportSettings,
    ) -> Result<()> {
        let items: Vec<ExportJobItem> = sources
            .into_iter()
            .map(|(path, capture_time)| {
                let identity = render_identity_for_path(
                    &path,
                    export_settings.apply_develop_edits,
                    self.recipes.as_ref(),
                );
                let recipe = if export_settings.apply_develop_edits {
                    self.recipes
                        .as_ref()
                        .and_then(|m| m.get(&path))
                        .map(|e| e.recipe.clone())
                } else {
                    None
                };
                ExportJobItem {
                    path,
                    capture_time,
                    render_identity: identity,
                    recipe,
                }
            })
            .collect();
        let total = items.len();
        let destination = export_settings.destination.clone().unwrap_or_default();
        let state = Arc::new(Mutex::new(ExportJobState::new(
            1,
            scope_label.clone(),
            destination,
            &export_settings,
            total,
        )));
        let cancelled = Arc::new(AtomicBool::new(false));
        let pipeline = self.render_pipeline.pipeline.clone();
        let broker = self.broker.clone();
        let tx = self.async_bridge.sender();
        self.active_export_status = Some(format!("Exporting 0/{total} ({scope_label})…"));
        let status = self.status_text();
        self.status_label.set_text(status)?;

        spawn_blocking_msg(tx.clone(), move || {
            let _guard = broker.track_task(
                rekesz::scheduler::TrackedTaskKind::Import,
                format!("Exporting {scope_label}"),
                TaskPriority::UserBatch,
                rekesz::scheduler::TrackedTaskStatus::Running,
                Some(Arc::clone(&cancelled)),
            );
            let progress_tx = tx.clone();
            let progress_state = Arc::clone(&state);
            let label_copy = scope_label.clone();
            export::run_export_session(
                &pipeline,
                &items,
                &export_settings,
                &state,
                &cancelled,
                move || {
                    if let Ok(s) = progress_state.lock() {
                        let _ = progress_tx.unbounded_send(AppMessage::ExportProgress(format!(
                            "Exporting {}/{} ({label_copy})…",
                            s.completed, s.total
                        )));
                    }
                },
            );
            let summary = state
                .lock()
                .map(|s| {
                    format!(
                        "Export finished: {} exported, {} skipped, {} failed",
                        s.exported, s.skipped, s.failed
                    )
                })
                .unwrap_or_else(|_| "Export finished".to_owned());
            AppMessage::ExportFinished(summary)
        });
        Ok(())
    }

    async fn launch_settings_dialog(&mut self) -> Result<bool> {
        self.launch_settings_dialog_with(None, None).await
    }

    async fn launch_settings_dialog_with(
        &mut self,
        initial_category: Option<&'static str>,
        notice: Option<String>,
    ) -> Result<bool> {
        let dismissed = self.cancel_grid_hold_preview();
        let init = SettingsDialogInit {
            owner: self.window.as_window(),
            settings: self.settings.clone(),
            initial_category,
            notice,
        };
        if let SettingsDialogResult::Saved(boxed) = SettingsDialog::run_until_event(init).await? {
            let new_settings = *boxed;
            let root_changed = new_settings.root != self.settings.root;
            let cache_root_changed = new_settings.cache_root != self.settings.cache_root;
            let parallelism_changed = new_settings.job_parallelism != self.settings.job_parallelism
                || new_settings.raw_parallelism != self.settings.raw_parallelism;
            let root_or_pair_changed =
                root_changed || new_settings.pair_preference != self.settings.pair_preference;
            if root_or_pair_changed || cache_root_changed {
                self.cancel_ensure_thumbnails();
            }
            if root_changed {
                if let Some(cancel) = self.story_build_cancel.take() {
                    cancel.store(true, Ordering::Release);
                }
                self.story_build_seq = self.story_build_seq.wrapping_add(1);
                if let Some(cancel) = self.story_raw_export_cancel.take() {
                    cancel.store(true, Ordering::Release);
                }
                self.story_raw_export_seq = self.story_raw_export_seq.wrapping_add(1);
                if let Some(cancel) = self.story_draft_cancel.take() {
                    cancel.store(true, Ordering::Release);
                }
                self.story_draft_seq = self.story_draft_seq.wrapping_add(1);
                if let Some(cancel) = self.story_map_job_cancel.take() {
                    cancel.store(true, Ordering::Release);
                }
                self.story_map_job_seq = self.story_map_job_seq.wrapping_add(1);
                if let Some(cancel) = self.story_video_job_cancel.take() {
                    cancel.store(true, Ordering::Release);
                }
                self.story_video_job_seq = self.story_video_job_seq.wrapping_add(1);
                if let Some(cancel) = self.story_picker_cancel.take() {
                    cancel.store(true, Ordering::Release);
                    self.broker.notify_pool(ResourceKind::DiskIo);
                }
                self.story_picker_load_seq = self.story_picker_load_seq.wrapping_add(1);
                self.story_index_load_seq = self.story_index_load_seq.wrapping_add(1);
                self.story_open_seq = self.story_open_seq.wrapping_add(1);
                self.story_cover_op_seq = self.story_cover_op_seq.wrapping_add(1);
                self.story_create_in_flight = false;
                self.story_create_seq = self.story_create_seq.wrapping_add(1);
                self.story_meta_seq = self.story_meta_seq.wrapping_add(1);
                self.story_pin_seq = self.story_pin_seq.wrapping_add(1);
                self.story_grid_add_seq = self.story_grid_add_seq.wrapping_add(1);
                self.story_site_config_seq = self.story_site_config_seq.wrapping_add(1);
                self.pending_after_story_saves.clear();
                // Close Studio before switching `self.settings.root` while keeping
                // the save queue intact so any in-flight/final old-root save drains
                // strictly sequentially without racing on the old SQLite file.
                let _ = self.close_story_studio(true);
                self.stories_index = StoriesIndexState::default();
                self.story_usage_by_path.clear();
                self.active_export_status = None;
                let _ = self.story_progress.set_indeterminate(false);
                let _ = self.story_progress.set_visible(false);
            }
            let _ = config::save(&self.settings_path, &new_settings);
            self.previews
                .set_capacity(new_settings.image_cache_size.max(1));
            self.raw_previews
                .set_capacity(new_settings.image_cache_size.max(1));
            self.thumbnails
                .set_capacity(new_settings.image_cache_size.saturating_mul(16).max(64));
            self.render_pipeline
                .set_source_cache_capacity(new_settings.image_cache_size.clamp(4, 32));
            if !cache_root_changed
                && self
                    .render_pipeline
                    .set_disk_cache_max_bytes(new_settings.render_cache_bytes)
            {
                let renderer = self.render_pipeline.clone();
                let broker = self.broker.clone();
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let cancel = Arc::new(AtomicBool::new(false));
                    let _task = broker.track_task(
                        TrackedTaskKind::EnsureThumbnails,
                        "Trimming render disk cache…",
                        TaskPriority::Speculative,
                        TrackedTaskStatus::Running,
                        Some(cancel.clone()),
                    );
                    if let Some(_io) =
                        broker.acquire(ResourceKind::DiskIo, TaskPriority::Speculative, &cancel)
                    {
                        let _ = renderer.prune_disk_cache();
                    }
                    AppMessage::Redraw
                });
            }
            if parallelism_changed {
                self.broker.reconfigure_parallelism(
                    new_settings.job_parallelism.max(1),
                    new_settings.raw_parallelism.max(1),
                );
                self.scheduler
                    .set_parallelism(new_settings.job_parallelism.max(1));
            }
            self.drain_evicted_textures();
            self.settings = new_settings;
            if parallelism_changed {
                let _ = self.top_up_ensure_thumbnails_window();
            }
            if root_or_pair_changed {
                self.reload_library_tree(None)?;
            }
            if root_changed {
                self.selections_by_dir.clear();
                self.selections_loaded = false;
                self.selections_load_seq = self.selections_load_seq.wrapping_add(1);
                let seq = self.selections_load_seq;
                let selections_root = self.settings.root.clone();
                let broker = self.broker.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let _permit = broker.acquire(
                        ResourceKind::DiskIo,
                        TaskPriority::Visible,
                        cancel.as_ref(),
                    );
                    let selections = catalog::selections::load_album_selections(&selections_root)
                        .unwrap_or_default();
                    AppMessage::SelectionsLoaded {
                        root: selections_root,
                        seq,
                        selections,
                    }
                });
                self.refresh_story_usage_async();
            }
            if root_changed && self.directory_view_mode == DirectoryViewMode::Stories {
                self.load_stories_index();
                self.sync_stories_chrome()?;
                self.update_header()?;
            }
            if cache_root_changed {
                let _ = self.status_label.set_text(
                    "Settings saved. Restart Rekesz for the new cache directory to take effect.",
                );
            }
            return Ok(true);
        }
        Ok(dismissed)
    }

    async fn launch_cache_stats_dialog(&mut self) -> Result<bool> {
        self.cancel_grid_hold_preview();
        let init = CacheStatsInit {
            owner: self.window.as_window(),
            cache_root: self.settings.cache_root.clone(),
            map_cache_capacity: self.settings.map_cache_bytes,
            renderer: self.render_pipeline.clone(),
        };
        let _ = CacheStatsDialog::run_until_event(init).await?;
        Ok(true)
    }

    fn cancel_ensure_thumbnails(&mut self) {
        let had_active =
            self.ensure_thumbnails_scan.is_some() || self.ensure_thumbnails_job.is_some();
        self.ensure_thumbnails_seq = self.ensure_thumbnails_seq.wrapping_add(1);
        if let Some(scan) = self.ensure_thumbnails_scan.take() {
            scan.cancelled.store(true, Ordering::Release);
            self.work.finish(scan.work_id);
        }
        if let Some(job) = self.ensure_thumbnails_job.take() {
            job.cancelled.store(true, Ordering::Release);
            self.work.finish(job.work_id);
        }
        self.scheduler.clear_scope(ENSURE_THUMBNAILS_SCOPE);
        if had_active {
            self.broker.notify_pool(ResourceKind::DiskIo);
        }
    }

    fn start_ensure_thumbnails(&mut self, dir: PathBuf) {
        self.cancel_ensure_thumbnails();
        let seq = self.ensure_thumbnails_seq;
        let folder_name = path_display_name(&dir);
        let cancel = Arc::new(AtomicBool::new(false));
        let label = format!("Checking thumbnails for “{folder_name}”…");
        let task_guard = self.broker.track_task(
            TrackedTaskKind::EnsureThumbnails,
            label.clone(),
            TaskPriority::Speculative,
            TrackedTaskStatus::Running,
            Some(cancel.clone()),
        );
        let work_id = self.work.start(label.clone());
        let _ = self.status_label.set_text(&label);

        let scanner = self.directory_scanner.clone();
        let renderer = self.render_pipeline.clone();
        let library_root = self.settings.root.clone();
        let root_dir = dir.clone();
        let pair_preference = self.settings.pair_preference.into();
        let hidden_subtrees = self.hidden_subtrees.clone();
        let developed = self.developed;
        let recipes = self.recipes.clone();
        let variant = self.grid_thumbnail_variant();
        let cancel_bg = cancel.clone();
        let tx = self.async_bridge.sender();
        let progress_tx = tx.clone();

        self.ensure_thumbnails_scan = Some(EnsureThumbnailsScanState {
            root_dir: dir,
            folder_name,
            cancelled: cancel,
            task_guard,
            work_id,
        });

        spawn_blocking_msg(tx, move || {
            let result = controller::plan_ensure_thumbnails(
                &scanner,
                &renderer,
                &library_root,
                root_dir,
                pair_preference,
                &hidden_subtrees,
                developed,
                recipes.as_ref(),
                variant,
                &cancel_bg,
                |progress_label| {
                    let _ = progress_tx.unbounded_send(AppMessage::EnsureThumbnailsProgress {
                        seq,
                        label: progress_label.to_owned(),
                    });
                },
            )
            .map_err(|err| err.to_string());
            AppMessage::EnsureThumbnailsPlanned { seq, result }
        });
    }

    fn ensure_thumbnails_window_size(&self) -> usize {
        self.settings
            .job_parallelism
            .max(1)
            .saturating_mul(4)
            .max(ENSURE_THUMBNAILS_BATCH_SIZE)
    }

    /// Keeps `ENSURE_THUMBNAILS_SCOPE` continuously filled up to the sliding
    /// window size so slow straggler RAW decodes never leave other render
    /// workers idle.
    fn top_up_ensure_thumbnails_window(&mut self) -> Result<()> {
        let window_size = self.ensure_thumbnails_window_size();
        let Some(job) = self.ensure_thumbnails_job.as_mut() else {
            return Ok(());
        };
        if job.cancelled.load(Ordering::Acquire) {
            self.cancel_ensure_thumbnails();
            self.status_label.set_text("Thumbnail caching cancelled.")?;
            return Ok(());
        }

        let mut target_by_key: HashMap<JobKey, EnsureThumbnailTarget> = HashMap::new();
        let mut demands = Vec::new();
        while job.in_flight_keys.len() < window_size {
            let Some(target) = job.pending_targets.pop_front() else {
                break;
            };
            let key = JobKey {
                path: target.display_path.clone(),
                variant: target.variant,
                render_identity: target.render_identity,
                recipe: target.recipe.clone(),
            };
            if !job.in_flight_keys.insert(key.clone()) {
                continue;
            }
            let rank = job.next_rank;
            job.next_rank = job.next_rank.saturating_sub(1);
            target_by_key.insert(key.clone(), target);
            demands.push(JobDemand {
                key,
                priority: JobPriority::speculative(rank),
                subscribe: true,
            });
        }

        if !demands.is_empty() {
            let seq = job.seq;
            let label = format!(
                "Ensuring thumbnails for “{}” ({}/{})…",
                job.folder_name, job.completed_missing, job.total_missing
            );
            job.task_guard.set_label(label.clone());
            self.work.activities.insert(job.work_id, label.clone());
            let _ = self.status_label.set_text(&label);

            let subs = self
                .scheduler
                .add_to_scope(ENSURE_THUMBNAILS_SCOPE, demands);
            let tx = self.async_bridge.sender();
            for sub in subs {
                let key = sub.key;
                let Some(target) = target_by_key.remove(&key) else {
                    continue;
                };
                let tx = tx.clone();
                compio::runtime::spawn(async move {
                    let (succeeded, cancelled) = match sub.receiver.await {
                        Ok(JobCompletion::Finished(PreviewState::Loaded(_))) => (true, false),
                        Ok(JobCompletion::Finished(_)) => (false, false),
                        Ok(JobCompletion::Cancelled) | Err(_) => (false, true),
                    };
                    let _ = tx.unbounded_send(AppMessage::EnsureThumbnailItemFinished {
                        seq,
                        key,
                        target,
                        succeeded,
                        cancelled,
                    });
                })
                .detach();
            }
            // Drop any key that did not yield a subscription so `in_flight_keys`
            // never leaks an unresolvable entry.
            for missing_key in target_by_key.into_keys() {
                job.in_flight_keys.remove(&missing_key);
            }
        }
        Ok(())
    }

    /// Runs periodic disk-cache verification concurrently in the background
    /// (without draining or pausing render workers), and performs one final
    /// complete audit once every queued thumbnail has finished rendering.
    fn maybe_advance_ensure_thumbnails_verification(&mut self) -> Result<()> {
        let Some(job) = self.ensure_thumbnails_job.as_mut() else {
            return Ok(());
        };
        if job.cancelled.load(Ordering::Acquire) {
            self.cancel_ensure_thumbnails();
            self.status_label.set_text("Thumbnail caching cancelled.")?;
            return Ok(());
        }
        if job.verification_in_flight {
            return Ok(());
        }

        let all_rendered = job.in_flight_keys.is_empty() && job.pending_targets.is_empty();
        if all_rendered && job.unverified_succeeded.is_empty() && job.final_verified {
            let folder_name = job.folder_name.clone();
            let total_images = job.total_images;
            let failed_count = job.failed_count;
            let work_id = job.work_id;
            self.ensure_thumbnails_job = None;
            self.scheduler.clear_scope(ENSURE_THUMBNAILS_SCOPE);
            self.work.finish(work_id);
            let summary = if failed_count == 0 {
                format!(
                    "Ensured all {} for “{folder_name}”.",
                    thumbnail_count_label(total_images)
                )
            } else {
                let succeeded = total_images.saturating_sub(failed_count);
                format!(
                    "Ensured {succeeded} of {} for “{folder_name}” ({failed_count} failed).",
                    thumbnail_count_label(total_images)
                )
            };
            self.status_label.set_text(summary)?;
            return Ok(());
        }

        let should_verify =
            all_rendered || job.unverified_succeeded.len() >= ENSURE_THUMBNAILS_BATCH_SIZE;
        if !should_verify {
            return Ok(());
        }

        let seq = job.seq;
        let is_final = all_rendered;
        let batch_targets = std::mem::take(&mut job.unverified_succeeded);
        let sentinel_targets = if is_final {
            job.verified_targets.clone()
        } else {
            job.verified_targets.iter().take(2).cloned().collect()
        };
        let renderer = self.render_pipeline.clone();
        let variant = job.variant;
        let total_live_images = job.total_images.saturating_sub(job.failed_count);
        let prior_measured_count = job.measured_count;
        let prior_measured_bytes = job.measured_bytes;
        let initial_evictions = job.initial_evictions;
        let initial_clears = job.initial_clears;
        let cancel_bg = job.cancelled.clone();
        job.verification_in_flight = true;

        let tx = self.async_bridge.sender();
        spawn_blocking_msg(tx, move || {
            let outcome = controller::verify_ensured_thumbnails_batch(
                &renderer,
                variant,
                total_live_images,
                prior_measured_count,
                prior_measured_bytes,
                initial_evictions,
                initial_clears,
                &batch_targets,
                &sentinel_targets,
                is_final,
                &cancel_bg,
            );
            AppMessage::EnsureThumbnailsBatchVerified {
                seq,
                batch_targets,
                is_final,
                outcome,
            }
        });
        Ok(())
    }

    async fn handle_ensure_thumbnails_cache_too_small(
        &mut self,
        root_dir: PathBuf,
        folder_name: String,
        assessment: CacheCapacityAssessment,
        evicted_during_run: bool,
    ) -> Result<bool> {
        let explanation = assessment.explanation(&folder_name, evicted_during_run);
        self.status_label.set_text(format!(
            "Render disk cache is too small for “{folder_name}” thumbnails."
        ))?;
        let previous_root = self.settings.root.clone();
        let previous_cache_root = self.settings.cache_root.clone();
        let previous_limit = self.settings.render_cache_bytes;
        let saved = self
            .launch_settings_dialog_with(Some("performance"), Some(explanation))
            .await?;
        if saved {
            if self.settings.root != previous_root {
                // Library root changed; do not resume against the old library's folder.
                return Ok(true);
            }
            if self.settings.cache_root != previous_cache_root {
                self.status_label.set_text(
                    "Cache directory changed; restart Rekesz before ensuring thumbnails into the new cache.",
                )?;
                return Ok(true);
            }
            let fits_now = self.settings.render_cache_bytes > previous_limit
                && self.settings.render_cache_bytes >= assessment.estimated_total_bytes;
            if fits_now {
                self.start_ensure_thumbnails(root_dir);
            } else if evicted_during_run
                && self.settings.render_cache_bytes >= assessment.estimated_total_bytes
            {
                self.status_label.set_text(format!(
                    "Render disk cache limit ({}) was not increased above {} (recommended at least {} for “{folder_name}”).",
                    config::format_render_cache_limit(self.settings.render_cache_bytes),
                    config::format_render_cache_limit(previous_limit),
                    config::format_render_cache_limit_ceil(assessment.recommended_min_bytes),
                ))?;
            } else {
                self.status_label.set_text(format!(
                    "Render disk cache limit ({}) is still too small for “{folder_name}” ({} needed).",
                    controller::format_cache_size(self.settings.render_cache_bytes),
                    controller::format_cache_size(assessment.estimated_total_bytes),
                ))?;
            }
        }
        Ok(true)
    }

    async fn launch_lightroom_dialog(&mut self) -> Result<bool> {
        let dismissed = self.cancel_grid_hold_preview();
        let init = LightroomDialogInit {
            owner: self.window.as_window(),
            library_root: self.settings.root.clone(),
        };
        if let LightroomDialogResult::Imported {
            images,
            recipes,
            faces,
        } = LightroomImportDialog::run_until_event(init).await?
        {
            self.status_label.set_text(format!(
                "Lightroom import: {recipes} recipes, {faces} faces across {images} images"
            ))?;
            let recipes_root = self.settings.root.clone();
            spawn_blocking_msg(self.async_bridge.sender(), move || {
                let recipes = catalog::load_recipes(&recipes_root).unwrap_or_default();
                AppMessage::RecipesLoaded(recipes)
            });
            return Ok(true);
        }
        Ok(dismissed)
    }

    fn sync_map_photos(&mut self) {
        if let Ok(sz) = self.workspace_canvas.size()
            && sz.width > 100.0
            && sz.height > 100.0
        {
            self.map_state.last_viewport = sz;
        }
        let dir = self.selected_dir_path();
        let photos: Vec<(PathBuf, GeoCoordinate)> = self
            .visible_grid_images()
            .into_iter()
            .filter_map(|p| self.photo_coordinates.get(&p).copied().map(|c| (p, c)))
            .collect();
        self.map_state.set_geotagged_photos(dir, photos);
    }

    fn schedule_map_render(&mut self) {
        if self.directory_view_mode != DirectoryViewMode::Map {
            return;
        }
        self.map_state.cancel_in_flight();
        self.map_state.render_epoch = self.map_state.render_epoch.wrapping_add(1);
        let epoch = self.map_state.render_epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.map_state.in_flight_cancel = Some(Arc::clone(&cancel));
        self.map_state.loading = true;

        let (w, h) = MapViewState::render_dimensions(self.map_state.last_viewport);
        let camera = self.map_state.camera;
        let cache_path = self.settings.cache_root.join("map").join("ambient.sqlite3");
        let cache_capacity = self.settings.map_cache_bytes;
        let online_access = OnlineMapAccess::from_permission(self.settings.online_map_permission);
        let broker = self.broker.clone();
        let tx = self.async_bridge.sender();

        spawn_blocking_msg(tx, move || {
            let cancel_check = Arc::clone(&cancel);
            let res = map::renderer::render_map_with_broker(
                w,
                h,
                camera,
                cache_path,
                cache_capacity,
                online_access,
                Some(&broker),
                Some(&cancel),
                move || cancel_check.load(Ordering::Acquire),
            );
            AppMessage::MapRendered {
                epoch,
                camera,
                result: Box::new(res),
            }
        });
    }

    async fn maybe_prompt_online_map_consent(&mut self) -> Result<()> {
        if self.settings.online_map_permission != OnlineMapPermission::Unknown
            || self.map_state.consent_prompted
            || self.map_state.camera.zoom <= map::BUNDLED_DETAIL_MAX_ZOOM
        {
            return Ok(());
        }
        self.map_state.consent_prompted = true;
        let init = OnlineMapConsentInit {
            owner: self.window.as_window(),
        };
        match OnlineMapConsentDialog::run_until_event(init).await? {
            OnlineMapConsentResult::Enabled => {
                self.settings.online_map_permission = OnlineMapPermission::Enabled;
                let _ = config::save(&self.settings_path, &self.settings);
                self.schedule_map_render();
            }
            OnlineMapConsentResult::Disabled => {
                self.settings.online_map_permission = OnlineMapPermission::Disabled;
                let _ = config::save(&self.settings_path, &self.settings);
                self.schedule_map_render();
            }
            OnlineMapConsentResult::Dismissed => {}
        }
        Ok(())
    }

    fn sync_map_card_thumbnail_demand(&mut self) {
        let Some(card) = &self.map_state.active_card else {
            return;
        };
        let variant = RenderVariant::Thumbnail {
            width: DEFAULT_THUMBNAIL_WIDTH,
        };
        let mut requests = HashMap::new();
        let mut demands = Vec::new();
        for item in card.page_items() {
            let display_path = thumbnail_display_path_for(
                &item.path,
                self.developed,
                self.recipes.as_ref(),
                &self.companions,
            );
            let identity =
                render_identity_for_path(&display_path, self.developed, self.recipes.as_ref());
            if !self
                .thumbnails
                .needs_work_for(&display_path, variant, identity)
            {
                continue;
            }
            let subscribe =
                if let Some(req) = self.thumbnails.begin_for(&display_path, variant, identity) {
                    requests.insert((display_path.clone(), identity, variant), req);
                    true
                } else {
                    false
                };
            let recipe = if self.developed {
                self.recipes
                    .as_ref()
                    .and_then(|map| map.get(&display_path))
                    .map(|entry| Arc::new(entry.recipe.clone()))
            } else {
                None
            };
            demands.push(JobDemand {
                key: JobKey {
                    path: display_path,
                    variant,
                    render_identity: identity,
                    recipe,
                },
                priority: JobPriority::INTERACTIVE,
                subscribe,
            });
        }
        if !demands.is_empty() {
            let subs = self.scheduler.replace_scope(GRID_SCOPE, demands);
            self.dispatch_subscriptions(subs, &requests);
        }
    }

    fn paint_map_card_canvas(&mut self, sender: &ComponentSender<Self>) -> Result<()> {
        if self.map_state.active_card.is_none() || !self.map_popover.is_shown().unwrap_or(false) {
            return Ok(());
        }
        let size = self.map_pop_canvas.size()?;
        if size.width < 10.0 || size.height < 10.0 {
            return Ok(());
        }
        let developed = self.developed;
        let recipes = self.recipes.as_ref();
        let companions = &self.companions;
        let device_lost = {
            let mut ctx = self.map_pop_canvas.context()?;
            paint_map_card_gallery(
                &mut ctx,
                size,
                &mut self.map_state,
                &self.thumbnails,
                &mut self.canvas_image_cache,
                self.palette,
                |p| {
                    let dp = thumbnail_display_path_for(p, developed, recipes, companions);
                    render_identity_for_path(&dp, developed, recipes)
                },
            )?
        };
        if device_lost {
            self.canvas_image_cache.clear();
            sender.post(AppMessage::Redraw);
        }
        Ok(())
    }

    fn paint_activity_overlay(&mut self) -> Result<()> {
        if self.show_job_queue {
            let act_size = self.activity_canvas.size()?;
            let snapshot = ActivitySnapshot {
                broker: self.broker.snapshot(),
                tracked_tasks: self.broker.tracked_tasks(),
                scheduler_stats: self.scheduler.stats(),
                scheduler: self.scheduler.snapshot(),
                maintenance_paused: self.maintenance_pause_guard.is_some(),
                active_export: self.active_export_status.clone(),
            };
            let mut ctx = self.activity_canvas.context()?;
            paint_activity_drawer(&mut ctx, act_size, &snapshot, self.palette)?;
        }
        Ok(())
    }

    /// Repaints only `workspace_canvas` (and the floating Activity popup if
    /// visible) without re-running native widget layout. Used for pointer hover
    /// and tooltip updates so banner labels and buttons never flicker.
    fn repaint_workspace_overlay(&mut self, sender: &ComponentSender<Self>) -> Result<()> {
        self.paint_workspace_canvas(sender)?;
        self.paint_activity_overlay()
    }

    fn show_map_card_popover(&mut self, anchor: Point) -> Result<()> {
        let Some(card) = &self.map_state.active_card else {
            let _ = self.map_popover.hide();
            return Ok(());
        };
        let pages = card.page_count().max(1);
        let item_count = card.page_items().len();
        let title = if pages > 1 {
            format!(
                "{} here · Page {}/{}",
                photo_count_label(card.total),
                card.page + 1,
                pages
            )
        } else {
            format!("{} here", photo_count_label(card.total))
        };
        self.map_pop_title.set_text(title)?;
        let show_nav = pages > 1;
        self.map_pop_prev_btn.set_visible(show_nav)?;
        self.map_pop_prev_btn.set_enabled(card.page > 0)?;
        self.map_pop_next_btn.set_visible(show_nav)?;
        self.map_pop_next_btn.set_enabled(card.page + 1 < pages)?;
        self.map_pop_zoom_btn
            .set_visible(card.expansion_zoom.is_some())?;
        self.map_pop_zoom_btn
            .set_enabled(card.expansion_zoom.is_some())?;
        self.map_state.card_hovered = None;

        let rows = item_count.div_ceil(3).clamp(1, 2);
        let grid_h = if rows == 1 { 112.0 } else { 220.0 };
        let nav_h = if show_nav { 34.0 } else { 0.0 };
        let pop_size = Size::new(348.0, 42.0 + grid_h + nav_h + 10.0);

        let mut hdr_row = layout! {
            Grid::from_str("1*,auto,auto", "30").unwrap(),
            self.map_pop_title => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(10.0, 4.0, 6.0, 2.0) },
            self.map_pop_zoom_btn => { column: 1, row: 0, width: 58.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 4.0, 4.0, 2.0) },
            self.map_pop_close_btn => { column: 2, row: 0, width: 26.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 4.0, 8.0, 2.0) },
        };
        if show_nav {
            let mut nav_row = layout! {
                Grid::from_str("auto,1*,auto", "28").unwrap(),
                self.map_pop_prev_btn => { column: 0, row: 0, width: 76.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(10.0, 2.0, 4.0, 4.0) },
                self.map_pop_next_btn => { column: 2, row: 0, width: 76.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(4.0, 2.0, 10.0, 4.0) },
            };
            let mut pop_layout = layout! {
                Grid::from_str("1*", "auto,1*,auto").unwrap(),
                hdr_row => { column: 0, row: 0 },
                self.map_pop_canvas => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(8.0, 4.0, 8.0, 4.0) },
                nav_row => { column: 0, row: 2 },
            };
            pop_layout.set_size(pop_size)?;
        } else {
            let mut pop_layout = layout! {
                Grid::from_str("1*", "auto,1*").unwrap(),
                hdr_row => { column: 0, row: 0 },
                self.map_pop_canvas => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(8.0, 4.0, 8.0, 8.0) },
            };
            pop_layout.set_size(pop_size)?;
        }
        let anchor_rect = Rect::new(
            Point::new(anchor.x - 10.0, anchor.y - 10.0),
            Size::new(20.0, 20.0),
        );
        self.map_popover.show_anchored(
            &self.workspace_canvas,
            anchor_rect,
            PopoverEdge::Top,
            pop_size,
        )?;
        self.sync_map_card_thumbnail_demand();
        Ok(())
    }

    fn sync_people_chrome(&mut self) -> Result<()> {
        let in_people = self.directory_view_mode == DirectoryViewMode::People
            && !matches!(self.main_view, MainView::Image(_));
        let is_overview = matches!(self.people_state.subview, PeopleSubView::Overview);
        let is_person = matches!(
            self.people_state.subview,
            PeopleSubView::PersonDetail { .. }
        );
        let is_triage = matches!(self.people_state.subview, PeopleSubView::Triage(_));

        self.people_back_btn
            .set_visible(in_people && !is_overview)?;
        self.people_search_edit
            .set_visible(in_people && is_overview)?;
        self.people_sort_combo
            .set_visible(in_people && is_overview)?;
        self.people_whole_lib_check
            .set_visible(in_people && !is_triage)?;
        self.people_triage_btn
            .set_visible(in_people && !is_triage)?;
        self.people_rename_btn.set_visible(in_people && is_person)?;
        self.people_merge_btn.set_visible(in_people && is_person)?;
        self.people_delete_btn.set_visible(in_people && is_person)?;
        Ok(())
    }

    fn load_people_overview(&self) {
        let root = self.settings.root.clone();
        let subtree = (!self.people_state.whole_library).then(|| self.selected_dir_path());
        let sort = self.people_state.sort;
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let res = catalog_people::list_people_page_sorted_cancellable(
                &root,
                subtree.as_deref(),
                sort,
                0,
                200,
                HashMap::new(),
                cancel,
            )
            .map_err(|e| e.to_string());
            AppMessage::PeopleOverviewLoaded(res)
        });
    }

    fn load_people_faces(
        &self,
        subview_tag: u8,
        person_id: Option<i64>,
        person_name: Option<String>,
        enter_triage: bool,
    ) {
        let root = self.settings.root.clone();
        let subtree = (!self.people_state.whole_library).then(|| self.selected_dir_path());
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let result = match subview_tag {
                1 => {
                    let pid = person_id.unwrap_or(0);
                    if enter_triage {
                        catalog_people::list_person_suggested_faces_page_cancellable(
                            &root,
                            pid,
                            subtree.as_deref(),
                            0,
                            500,
                            cancel,
                        )
                    } else {
                        catalog_people::list_person_faces_page_cancellable(
                            &root,
                            pid,
                            subtree.as_deref(),
                            0,
                            200,
                            cancel,
                        )
                    }
                }
                2 => catalog_people::list_review_queue_page_cancellable(
                    &root,
                    subtree.as_deref(),
                    0,
                    500,
                    cancel,
                ),
                _ => catalog_people::list_unnamed_faces_page_cancellable(
                    &root,
                    subtree.as_deref(),
                    0,
                    200,
                    cancel,
                ),
            }
            .map_err(|e| e.to_string());
            AppMessage::PeopleFacesLoaded {
                subview_tag,
                person_id,
                person_name,
                enter_triage,
                result,
            }
        });
    }

    fn sync_people_accessibility(&mut self) {
        if self.directory_view_mode != DirectoryViewMode::People {
            return;
        }
        let snapshot = self.people_state.build_accessibility_snapshot();
        let update = snapshot.update.clone();
        self.people_a11y_snapshot = Some(snapshot);
        if !self.people_a11y_enabled {
            if self.workspace_canvas.enable_accessibility(update).is_ok() {
                self.people_a11y_enabled = true;
            }
        } else {
            let _ = self.workspace_canvas.update_accessibility(update);
        }
    }

    fn sync_people_face_demand(&mut self) {
        if self.directory_view_mode != DirectoryViewMode::People {
            self.scheduler.clear_scope(PEOPLE_SCOPE);
            return;
        }
        let desired = self.people_state.desired_face_renders();
        let mut requests = HashMap::new();
        let mut demands = Vec::new();
        let identity = RenderIdentity::default();
        for (rank, (path, variant)) in desired.into_iter().enumerate() {
            if !self.thumbnails.needs_work_for(&path, variant, identity) {
                continue;
            }
            let subscribe = if let Some(req) = self.thumbnails.begin_for(&path, variant, identity) {
                requests.insert((path.clone(), identity, variant), req);
                true
            } else {
                false
            };
            demands.push(JobDemand {
                key: JobKey {
                    path,
                    variant,
                    render_identity: identity,
                    recipe: None,
                },
                priority: JobPriority::visible(-(rank as i32)),
                subscribe,
            });
        }
        let subs = self.scheduler.replace_scope(PEOPLE_SCOPE, demands);
        self.drain_evicted_textures();
        self.dispatch_subscriptions(subs, &requests);
    }

    fn apply_face_decision(&mut self, face_id: i64, person_id: i64, decision: PeopleDecision) {
        self.people_batch_seq = self.people_batch_seq.wrapping_add(1);
        let batch_id = format!("winio-triage-{}", self.people_batch_seq);
        let (action, pid) = match decision {
            PeopleDecision::Confirm => (DecisionAction::Confirm, Some(person_id)),
            PeopleDecision::Reject => (DecisionAction::Reject, Some(person_id)),
            PeopleDecision::NotFace => (DecisionAction::Ignore, None),
        };
        let batch = DecisionBatch {
            id: batch_id,
            commands: vec![DecisionCommand {
                face_id,
                person_id: pid,
                action,
            }],
        };
        self.people_state.undo_available = true;
        let root = self.settings.root.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let res = catalog_people::apply_decisions(&root, &batch)
                .map(|_| "Saved face decision".to_owned())
                .map_err(|e| e.to_string());
            AppMessage::PeopleMutationDone(res)
        });
    }

    fn undo_people_review(&mut self) {
        let root = self.settings.root.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let res = catalog_people::undo_most_recent_decision_batch(&root)
                .map(|opt| match opt {
                    Some(_) => "Undid last face review decision".to_owned(),
                    None => "Nothing to undo".to_owned(),
                })
                .map_err(|e| e.to_string());
            AppMessage::PeopleMutationDone(res)
        });
    }

    async fn handle_people_a11y_action(
        &mut self,
        action: PeopleAccessibilityAction,
    ) -> Result<bool> {
        match action {
            PeopleAccessibilityAction::OpenPerson(person_id) => {
                let name = self
                    .people_state
                    .overview
                    .as_ref()
                    .and_then(|o| o.items.iter().find(|p| p.id == person_id))
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| format!("Person {person_id}"));
                self.people_state.subview = PeopleSubView::PersonDetail {
                    person_id,
                    person_name: name.clone(),
                };
                self.load_people_faces(1, Some(person_id), Some(name), false);
                self.sync_people_chrome()?;
                self.sync_people_accessibility();
                Ok(true)
            }
            PeopleAccessibilityAction::OpenReviewQueue => {
                self.people_state.subview = PeopleSubView::ReviewQueue;
                self.load_people_faces(2, None, None, false);
                self.sync_people_chrome()?;
                self.sync_people_accessibility();
                Ok(true)
            }
            PeopleAccessibilityAction::OpenUnnamedFaces => {
                self.people_state.subview = PeopleSubView::UnnamedFaces;
                self.load_people_faces(3, None, None, false);
                self.sync_people_chrome()?;
                self.sync_people_accessibility();
                Ok(true)
            }
            PeopleAccessibilityAction::Back => {
                self.people_state.subview = PeopleSubView::Overview;
                self.load_people_overview();
                self.sync_people_chrome()?;
                self.sync_people_accessibility();
                Ok(true)
            }
            PeopleAccessibilityAction::AcceptFace { face_id, person_id } => {
                self.apply_face_decision(face_id, person_id, PeopleDecision::Confirm);
                Ok(true)
            }
            PeopleAccessibilityAction::RejectFace { face_id, person_id } => {
                self.apply_face_decision(face_id, person_id, PeopleDecision::Reject);
                Ok(true)
            }
            PeopleAccessibilityAction::MarkNotFace { face_id, person_id } => {
                self.apply_face_decision(face_id, person_id, PeopleDecision::NotFace);
                Ok(true)
            }
            PeopleAccessibilityAction::ToggleGridContext => {
                self.people_state.grid_context_mode = !self.people_state.grid_context_mode;
                self.sync_people_accessibility();
                Ok(true)
            }
            PeopleAccessibilityAction::ToggleFaceContext { face_id, person_id } => {
                let key = PeopleFaceKey { face_id, person_id };
                if !self.people_state.face_context_overrides.remove(&key) {
                    self.people_state.face_context_overrides.insert(key);
                }
                self.sync_people_accessibility();
                Ok(true)
            }
            PeopleAccessibilityAction::UndoReview => {
                self.undo_people_review();
                Ok(true)
            }
            PeopleAccessibilityAction::UseWholeLibrary(val) => {
                self.people_state.whole_library = val;
                self.people_whole_lib_check.set_checked(val)?;
                self.load_people_overview();
                Ok(true)
            }
            PeopleAccessibilityAction::OpenPhoto(path) => {
                self.open_image_in_viewer(path)?;
                Ok(true)
            }
            PeopleAccessibilityAction::CreatePerson => {
                let face_ids: Vec<i64> = self
                    .people_state
                    .face_selection
                    .selected
                    .iter()
                    .map(|k| k.face_id)
                    .collect();
                if face_ids.is_empty() {
                    return Ok(false);
                }
                let init = PeopleNameInit {
                    owner: self.window.as_window(),
                    mode: PeopleNameMode::Create {
                        face_count: face_ids.len(),
                    },
                };
                if let PeopleNameResult::Submitted(name) =
                    PeopleNameDialog::run_until_event(init).await?
                {
                    let root = self.settings.root.clone();
                    spawn_blocking_msg(self.async_bridge.sender(), move || {
                        let res = catalog_people::create_person_from_faces(&root, &name, &face_ids)
                            .map(|_| format!("Created person “{name}”"))
                            .map_err(|e| e.to_string());
                        AppMessage::PeopleMutationDone(res)
                    });
                    return Ok(true);
                }
                Ok(false)
            }
            PeopleAccessibilityAction::MoveSelected(exclude_pid) => {
                let face_ids: Vec<i64> = self
                    .people_state
                    .face_selection
                    .selected
                    .iter()
                    .map(|k| k.face_id)
                    .collect();
                if face_ids.is_empty() {
                    return Ok(false);
                }
                let people = self
                    .people_state
                    .overview
                    .as_ref()
                    .map(|o| o.items.clone())
                    .unwrap_or_default();
                let init = PeopleTargetInit {
                    owner: self.window.as_window(),
                    library_root: self.settings.root.clone(),
                    mode: PeopleTargetMode::MoveOrAssign {
                        face_count: face_ids.len(),
                        exclude_person_id: (exclude_pid > 0).then_some(exclude_pid),
                    },
                    people,
                };
                if let PeopleTargetResult::Selected(target_id) =
                    PeopleTargetDialog::run_until_event(init).await?
                {
                    let root = self.settings.root.clone();
                    spawn_blocking_msg(self.async_bridge.sender(), move || {
                        let res =
                            catalog_people::assign_faces_to_person(&root, target_id, &face_ids)
                                .map(|()| "Assigned faces to person".to_owned())
                                .map_err(|e| e.to_string());
                        AppMessage::PeopleMutationDone(res)
                    });
                    return Ok(true);
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn refresh_import_sources_async(&self) {
        let recent_folders = self.settings.import_recent_sources.clone();
        let cache_root = self.settings.cache_root.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let entries = SourceRegistry::new().refresh(&recent_folders, &cache_root);
            AppMessage::ImportSourcesRefreshed(entries)
        });
    }

    fn schedule_import_source_poll(&mut self, delay: Duration) {
        if self.import_state.source_poll_scheduled
            || self.directory_view_mode != DirectoryViewMode::Import
            || self.import_state.importing
        {
            return;
        }
        self.import_state.source_poll_scheduled = true;
        let tx = self.async_bridge.sender();
        compio::runtime::spawn(async move {
            compio::time::sleep(delay).await;
            let _ = tx.unbounded_send(AppMessage::ImportSourcesPollTick);
        })
        .detach();
    }

    fn schedule_scanner_push_poll(&mut self) {
        if self.import_state.push_poll_scheduled
            || self.directory_view_mode != DirectoryViewMode::Import
            || !self.import_state.is_scanner_active()
        {
            return;
        }
        self.import_state.push_poll_scheduled = true;
        let tx = self.async_bridge.sender();
        compio::runtime::spawn(async move {
            compio::time::sleep(Duration::from_millis(500)).await;
            let _ = tx.unbounded_send(AppMessage::ScannerPushPollTick);
        })
        .detach();
    }

    fn disarm_push_engine(&self) {
        scanner_src::push::engine::push_engine().publish_input(|input| {
            input.armed = false;
            input.busy = false;
            input.scanner_ips.clear();
            input.scan = None;
            input.scan_dir = None;
        });
    }

    fn sync_push_engine(&mut self) -> Result<bool> {
        let key = self
            .import_state
            .active_source
            .and_then(|idx| self.import_state.sources.get(idx))
            .and_then(ImportSourceItem::scanner_key)
            .map(str::to_owned);
        let engine = scanner_src::push::engine::push_engine();
        let scan_dir = key
            .as_deref()
            .map(|k| scanner_src::session_scan_dir(&self.settings.cache_root, k));
        let scanner_ips: Vec<std::net::IpAddr> = key
            .as_deref()
            .and_then(|k| {
                scanner_src::discover::SCANNERS.lock().ok().and_then(|map| {
                    map.get(k)
                        .map(|d| d.endpoints.iter().map(|e| e.ip).collect())
                })
            })
            .unwrap_or_default();
        let reg = self.import_state.platen.active_region();
        let dpi = self.import_state.platen.dpi;
        let color = match self.import_state.platen.color {
            rekesz::config::ScanColorMode::Rgb => scanner_src::push::dialect::ParaColorMode::Color,
            rekesz::config::ScanColorMode::Gray | rekesz::config::ScanColorMode::BlackAndWhite => {
                scanner_src::push::dialect::ParaColorMode::Grayscale
            }
        };
        let armed = key.is_some()
            && !scanner_ips.is_empty()
            && self.import_state.platen.caps.is_some()
            && self.import_state.platen.endpoint.is_some();
        let busy = self.import_state.platen.job_running || self.import_state.importing;

        engine.publish_input(|input| {
            input.armed = armed;
            input.busy = busy;
            input.scanner_ips = scanner_ips;
            input.scan = armed.then_some(scanner_src::push::engine::PushScanSettings {
                dpi,
                region: (reg.x0, reg.y0, reg.x1, reg.y1),
                color,
            });
            input.scan_dir = scan_dir;
            input.ticked_at = Some(std::time::Instant::now());
        });

        let mut changed = false;
        if let Some(result) = engine.take_scan_done() {
            match result {
                Ok(path) => {
                    let meta = std::fs::metadata(&path).ok();
                    let name = path_display_name(&path);
                    let photo = ScannedPhoto {
                        directory: String::new(),
                        primary: ScannedFile {
                            backing: SourceBacking::Path(path),
                            name,
                            size: meta.as_ref().map_or(0, |m| m.len()),
                            modified: meta.and_then(|m| m.modified().ok()),
                        },
                        companion: None,
                    };
                    let pkey = photo.key();
                    self.import_state.photos.push(photo);
                    self.import_state.selected_keys.insert(pkey);
                    self.import_state.platen.status = "Scanner panel: scan added".to_owned();
                    self.sync_import_thumbnail_demand();
                }
                Err(err) => {
                    self.import_state.platen.status = format!("Scanner panel: push failed ({err})");
                }
            }
            self.sync_import_chrome()?;
            changed = true;
        } else if engine.output_snapshot().scan_active && !self.import_state.platen.job_running {
            let next = "Scanner panel: scanning…";
            if self.import_state.platen.status != next {
                self.import_state.platen.status = next.to_owned();
                self.sync_import_chrome()?;
                changed = true;
            }
        }
        Ok(changed)
    }

    fn enter_import_mode(&mut self) -> Result<()> {
        if self.story_studio.is_some() && !self.close_story_studio(false)? {
            self.sync_stories_chrome()?;
            self.update_header()?;
            return Ok(());
        }
        self.story_open_seq = self.story_open_seq.wrapping_add(1);
        self.story_create_seq = self.story_create_seq.wrapping_add(1);
        self.story_create_in_flight = false;
        if matches!(self.main_view, MainView::Image(_)) {
            let dir = self.selected_dir_path();
            self.main_view = MainView::Dir(dir, ImageSelection::default());
        }
        self.cancel_grid_hold_preview();
        self.directory_view_mode = DirectoryViewMode::Import;
        self.active_grid_tooltip = None;
        let _ = self.tooltip_popover.hide();
        let _ = self.map_popover.hide();
        self.scheduler.clear_scope(GRID_SCOPE);
        self.scheduler.clear_scope(NEAR_GRID_SCOPE);
        self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
        self.scheduler.clear_scope(PEOPLE_SCOPE);
        self.scheduler.clear_scope(STORY_PICKER_SCOPE);
        self.scheduler.clear_scope(STORY_STRIP_SCOPE);
        self.refresh_import_sources_list()?;
        self.sync_scanner_combos()?;
        self.sync_people_chrome()?;
        self.sync_stories_chrome()?;
        self.sync_import_chrome()?;
        self.update_header()?;
        self.refresh_import_sources_async();
        // Match master's IMPORT_SOURCE_POLL: poll quickly once (1.5 s) so a
        // fresh mDNS scanner sweep surfaces promptly, then every 3 s.
        self.schedule_import_source_poll(Duration::from_millis(1500));

        // Count library index files asynchronously for the right inspector summary
        let root = self.settings.root.clone();
        let scanner = self.directory_scanner.clone();
        let metadata_loader = self.metadata_loader.clone();
        let pref = self.settings.pair_preference.into();
        let hidden = self.hidden_subtrees.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let count = controller::collect_recursive_images(
                &scanner,
                &metadata_loader,
                root,
                pref,
                &hidden,
                cancel,
            )
            .map(|r| r.paths.len())
            .unwrap_or(0);
            AppMessage::ImportLibraryIndexCount(count)
        });
        Ok(())
    }

    fn exit_import_mode(&mut self) -> Result<()> {
        if let Some(flag) = self.import_state.cancel_flag.take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(flag) = self.import_state.platen.job_cancel.take() {
            flag.store(true, Ordering::Release);
        }
        self.import_state.platen.job_running = false;
        self.import_state.importing = false;
        self.disarm_push_engine();
        self.scheduler.clear_scope(IMPORT_SCOPE);
        self.directory_view_mode = DirectoryViewMode::Grid;
        let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
        self.sync_import_chrome()?;
        self.sync_people_chrome()?;
        self.sync_stories_chrome()?;
        self.sync_grid_chrome()?;
        self.update_header()?;
        Ok(())
    }

    fn refresh_import_sources_list(&mut self) -> Result<()> {
        self.import_sources_list.clear()?;
        self.import_state.row_to_source.clear();

        let volumes: Vec<usize> = self
            .import_state
            .sources
            .iter()
            .enumerate()
            .filter_map(|(i, s)| matches!(s, ImportSourceItem::Volume { .. }).then_some(i))
            .collect();
        let scanners: Vec<usize> = self
            .import_state
            .sources
            .iter()
            .enumerate()
            .filter_map(|(i, s)| matches!(s, ImportSourceItem::Scanner { .. }).then_some(i))
            .collect();
        let folders: Vec<usize> = self
            .import_state
            .sources
            .iter()
            .enumerate()
            .filter_map(|(i, s)| matches!(s, ImportSourceItem::Folder { .. }).then_some(i))
            .collect();

        let mut selected_row: Option<usize> = None;
        let mut push_group = |title: &str, indices: &[usize]| -> Result<()> {
            if indices.is_empty() {
                return Ok(());
            }
            self.import_sources_list
                .push_rich(&ListBoxItem::section_header(title))?;
            self.import_state.row_to_source.push(None);
            for &src_idx in indices {
                let item = self.import_state.sources[src_idx].to_rich_list_item();
                let row = self.import_state.row_to_source.len();
                self.import_sources_list.push_rich(&item)?;
                self.import_state.row_to_source.push(Some(src_idx));
                if self.import_state.active_source == Some(src_idx) {
                    selected_row = Some(row);
                }
            }
            Ok(())
        };

        push_group("Volumes", &volumes)?;
        push_group("Scanners", &scanners)?;
        push_group("Folders", &folders)?;

        if let Some(row) = selected_row {
            let _ = self.import_sources_list.set_selected(row, true);
        }
        Ok(())
    }

    fn sync_scanner_combos(&mut self) -> Result<()> {
        let dpis = self.import_state.platen.available_resolutions();
        let dpi_labels: Vec<String> = dpis.iter().map(|d| format!("{d} dpi")).collect();
        self.scan_dpi_combo.set_items(dpi_labels)?;
        let dpi_idx = dpis
            .iter()
            .position(|&d| d == self.import_state.platen.dpi)
            .unwrap_or(0);
        if !dpis.is_empty() {
            self.scan_dpi_combo.set_selection(dpi_idx)?;
        }

        let colors = self.import_state.platen.available_color_modes();
        let color_labels: Vec<&str> = colors.iter().map(|c| c.label()).collect();
        self.scan_color_combo.set_items(color_labels)?;
        let color_idx = colors
            .iter()
            .position(|&c| c == self.import_state.platen.color)
            .unwrap_or(0);
        if !colors.is_empty() {
            self.scan_color_combo.set_selection(color_idx)?;
        }
        Ok(())
    }

    fn start_scanner_caps_fetch(&mut self, key: String) {
        let endpoints: Vec<String> = {
            let map = scanner_src::discover::SCANNERS
                .lock()
                .expect("scanner registry lock");
            map.get(key.as_str())
                .map(|device| {
                    device
                        .endpoints
                        .iter()
                        .map(|ep| ep.base_url.clone())
                        .collect()
                })
                .unwrap_or_default()
        };
        self.import_state.platen.scanner_key = Some(key.clone());
        self.import_state.platen.endpoint = None;
        self.import_state.platen.caps = None;
        if endpoints.is_empty() {
            self.import_state.platen.caps_loading = false;
            self.import_state.platen.status = "Scanner offline".to_owned();
            return;
        }
        self.import_state.platen.caps_loading = true;
        self.import_state.platen.status = "Connecting…".to_owned();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let mut last_err = "Scanner unreachable".to_owned();
            for ep in &endpoints {
                let Ok(client) = escl::EsclClient::new(ep) else {
                    continue;
                };
                match client.capabilities() {
                    Ok(caps) => {
                        return AppMessage::ScannerCapsLoaded {
                            key,
                            endpoint: Some(ep.clone()),
                            result: Ok(Arc::new(caps)),
                        };
                    }
                    Err(escl::EsclError::Transport(msg)) => {
                        last_err = msg;
                    }
                    Err(err) => {
                        return AppMessage::ScannerCapsLoaded {
                            key,
                            endpoint: None,
                            result: Err(err.to_string()),
                        };
                    }
                }
            }
            AppMessage::ScannerCapsLoaded {
                key,
                endpoint: None,
                result: Err(last_err),
            }
        });
    }

    fn start_scanner_preview_job(&mut self) -> Result<()> {
        if self.import_state.platen.job_running {
            return Ok(());
        }
        let Some(key) = self.import_state.platen.scanner_key.clone().or_else(|| {
            self.import_state
                .active_source
                .and_then(|idx| self.import_state.sources.get(idx))
                .and_then(ImportSourceItem::scanner_key)
                .map(str::to_owned)
        }) else {
            self.import_state.platen.status = "No network scanner connected".to_owned();
            self.sync_import_chrome()?;
            return Ok(());
        };
        let (Some(endpoint), Some(caps)) = (
            self.import_state.platen.endpoint.clone(),
            self.import_state.platen.caps.clone(),
        ) else {
            self.start_scanner_caps_fetch(key);
            self.sync_import_chrome()?;
            return Ok(());
        };

        let preview_dir = self.settings.cache_root.join("scan-preview");
        if let Err(err) = std::fs::create_dir_all(&preview_dir) {
            self.import_state.platen.status = format!("Preview folder error: {err}");
            self.sync_import_chrome()?;
            return Ok(());
        }
        let destination = preview_dir.join(format!("{}.jpg", scanner_src::sanitize_key(&key)));
        let dpi = caps
            .resolutions
            .iter()
            .find(|&&r| r >= 150)
            .copied()
            .or_else(|| caps.resolutions.last().copied())
            .unwrap_or(150);
        let settings = escl::ScanSettings {
            region: escl::ScanRegion::full_platen(&caps.platen),
            color_mode: escl::ColorMode::Rgb24,
            document_format: "image/jpeg".to_owned(),
            resolution: dpi,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.import_state.platen.job_running = true;
        self.import_state.platen.job_cancel = Some(Arc::clone(&cancel));
        self.import_state.platen.status = "Scanning preview…".to_owned();
        self.import_state.platen.zoom = 1.0;
        self.import_state.platen.origin = (0.0, 0.0);
        self.sync_import_chrome()?;

        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let tracked = broker.track_task(
                TrackedTaskKind::Import,
                "Scanning preview from device",
                TaskPriority::Visible,
                TrackedTaskStatus::Running,
                Some(Arc::clone(&cancel)),
            );
            let client = match escl::EsclClient::new(&endpoint) {
                Ok(c) => c,
                Err(e) => return AppMessage::ScanPreviewFinished(Err(e.to_string())),
            };
            let timings = escl::ScanJobTimings::default();
            if let Err(err) = escl::run_scan_job(
                &client,
                &settings,
                &destination,
                &cancel,
                &timings,
                &mut |_| {},
            ) {
                return AppMessage::ScanPreviewFinished(Err(err.to_string()));
            }
            tracked.set_status(TrackedTaskStatus::Queued);
            let Some(_cpu) = broker.acquire(ResourceKind::Cpu, TaskPriority::Visible, &cancel)
            else {
                return AppMessage::ScanPreviewFinished(Err("Scan cancelled".to_owned()));
            };
            tracked.set_status(TrackedTaskStatus::Running);
            match image::open(&destination) {
                Ok(img) => AppMessage::ScanPreviewFinished(Ok(Arc::new(DecodedImage::new(img)))),
                Err(err) => {
                    AppMessage::ScanPreviewFinished(Err(format!("Preview decode failed: {err}")))
                }
            }
        });
        Ok(())
    }

    fn start_scanner_page_job(&mut self) -> Result<()> {
        if self.import_state.platen.job_running {
            if let Some(flag) = &self.import_state.platen.job_cancel {
                flag.store(true, Ordering::Release);
            }
            self.import_state.platen.status = "Cancelling scan…".to_owned();
            self.sync_import_chrome()?;
            return Ok(());
        }
        let Some(key) = self.import_state.platen.scanner_key.clone().or_else(|| {
            self.import_state
                .active_source
                .and_then(|idx| self.import_state.sources.get(idx))
                .and_then(ImportSourceItem::scanner_key)
                .map(str::to_owned)
        }) else {
            self.import_state.platen.status = "No network scanner connected".to_owned();
            self.sync_import_chrome()?;
            return Ok(());
        };
        let (Some(endpoint), Some(caps)) = (
            self.import_state.platen.endpoint.clone(),
            self.import_state.platen.caps.clone(),
        ) else {
            self.start_scanner_caps_fetch(key);
            self.sync_import_chrome()?;
            return Ok(());
        };
        let session_dir = scanner_src::session_scan_dir(&self.settings.cache_root, &key);
        if let Err(err) = scanner_src::prepare_session_dir(&session_dir) {
            self.import_state.platen.status = format!("Scan folder error: {err}");
            self.sync_import_chrome()?;
            return Ok(());
        }
        let destination = scanner_src::unique_scan_path(&session_dir);
        let reg = self.import_state.platen.active_region();
        let region = escl::region_from_fractions(&caps.platen, reg.x0, reg.y0, reg.x1, reg.y1);
        let settings = escl::ScanSettings {
            region,
            color_mode: self.import_state.platen.color.to_escl(),
            document_format: "image/jpeg".to_owned(),
            resolution: self.import_state.platen.dpi,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.import_state.platen.job_running = true;
        self.import_state.platen.job_cancel = Some(Arc::clone(&cancel));
        self.import_state.platen.status = "Scanning…".to_owned();
        self.sync_import_chrome()?;

        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let _tracked = broker.track_task(
                TrackedTaskKind::Import,
                "Scanning image from device",
                TaskPriority::Visible,
                TrackedTaskStatus::Running,
                Some(Arc::clone(&cancel)),
            );
            let client = match escl::EsclClient::new(&endpoint) {
                Ok(c) => c,
                Err(e) => return AppMessage::ScanPageFinished(Err(e.to_string())),
            };
            let timings = escl::ScanJobTimings::default();
            match escl::run_scan_job(
                &client,
                &settings,
                &destination,
                &cancel,
                &timings,
                &mut |_| {},
            ) {
                Ok(_) => AppMessage::ScanPageFinished(Ok(destination)),
                Err(err) => AppMessage::ScanPageFinished(Err(err.to_string())),
            }
        });
        Ok(())
    }

    fn sync_import_chrome(&mut self) -> Result<()> {
        let in_import = self.directory_view_mode == DirectoryViewMode::Import;
        let in_stories = self.directory_view_mode == DirectoryViewMode::Stories;
        let in_story_studio = in_stories && self.story_studio.is_some();
        let scanner = in_import && self.import_state.is_scanner_active();
        let photo_src = in_import && !scanner;

        // Full-window Import hides library sidebar and Develop Inspector so it
        // never overlaps the right-side Destination panel. Story Studio uses
        // `splitter.first()` for the Multi-Directory Story Picker Drawer.
        self.develop_inspector_canvas
            .set_visible(!in_import && !in_stories && self.show_develop_inspector)?;
        self.album_tree
            .set_visible(!in_import && !in_story_studio)?;
        self.tree_filter_edit
            .set_visible(!in_import && !in_story_studio)?;
        self.tree_scroll_to_btn
            .set_visible(!in_import && !in_story_studio)?;
        self.tree_collapse_all_btn
            .set_visible(!in_import && !in_story_studio)?;
        self.tree_import_btn
            .set_visible(!in_import && !in_story_studio)?;
        self.import_back_btn.set_visible(in_import)?;
        self.import_back_btn
            .set_text(if self.import_state.importing {
                "← Cancel import"
            } else {
                "← Back to library"
            })?;
        self.import_sources_heading.set_visible(in_import)?;
        self.import_refresh_btn.set_visible(in_import)?;
        self.import_sources_list.set_visible(in_import)?;
        self.import_browse_btn.set_visible(in_import)?;

        let active_title = self
            .import_state
            .active_source
            .and_then(|idx| self.import_state.sources.get(idx))
            .map(ImportSourceItem::title)
            .unwrap_or_else(|| "Select a source".to_owned());
        self.import_source_title.set_text(active_title)?;
        self.import_source_title.set_visible(in_import)?;

        self.import_sel_all_btn.set_visible(photo_src)?;
        self.import_sel_new_btn.set_visible(photo_src)?;
        self.import_sel_none_btn.set_visible(photo_src)?;

        // Scanner right-hand control column
        self.scan_status_label.set_visible(scanner)?;
        self.scan_status_label
            .set_text(self.import_state.platen.status_line())?;
        self.scan_region_label.set_visible(scanner)?;
        self.scan_region_label
            .set_text(self.import_state.platen.region_mm_label())?;
        self.scan_full_btn.set_visible(scanner)?;
        self.scan_dpi_combo.set_visible(scanner)?;
        self.scan_color_combo.set_visible(scanner)?;
        self.scan_preview_btn.set_visible(scanner)?;
        self.scan_preview_btn
            .set_enabled(!self.import_state.platen.job_running)?;
        self.scan_run_btn.set_visible(scanner)?;
        self.scan_run_btn
            .set_text(if self.import_state.platen.job_running {
                "Cancel"
            } else {
                "Scan"
            })?;
        self.scan_batch_label.set_visible(scanner)?;
        let batch_n = self.import_state.photos.len();
        self.scan_batch_label.set_text(format!(
            "Batch: {batch_n} {}",
            if batch_n == 1 { "scan" } else { "scans" }
        ))?;

        // Right-side Destination folder inspector (matches master!)
        let dest_picked = self.import_state.destination_base.is_some();
        self.import_dest_heading.set_visible(in_import)?;
        self.import_dest_status.set_visible(in_import)?;
        if let Some(dest) = &self.import_state.destination_base {
            let rel = dest
                .strip_prefix(&self.settings.root)
                .ok()
                .filter(|r| !r.as_os_str().is_empty())
                .map(|r| r.display().to_string())
                .unwrap_or_else(|| path_display_name(dest));
            self.import_dest_status.set_text(rel)?;
            self.import_dest_status.set_text_color(None)?;
            self.import_dest_btn.set_text("Change…")?;
        } else {
            self.import_dest_status.set_text("No destination picked")?;
            self.import_dest_status
                .set_text_color(Some(self.palette.error_text()))?;
            self.import_dest_btn.set_text("Choose folder…")?;
        }
        self.import_dest_btn.set_visible(in_import)?;
        self.import_layout_heading.set_visible(in_import)?;
        self.import_preset_combo.set_visible(in_import)?;
        self.import_dups_check.set_visible(in_import)?;
        self.import_index_label.set_visible(in_import)?;
        self.import_index_label.set_text(format!(
            "Library index: {} files",
            self.import_state.library_index_count
        ))?;

        let sel_count = self.import_state.selected_photos().len();
        let sel_bytes = self.import_state.selected_bytes();
        self.import_run_btn.set_visible(in_import)?;
        self.import_run_btn
            .set_text(if self.import_state.importing {
                "Cancel".to_owned()
            } else if sel_count == 0 {
                "Import 0 photos".to_owned()
            } else if !dest_picked {
                "Pick a destination folder".to_owned()
            } else {
                format!(
                    "Import {sel_count} {} ({}) →",
                    if sel_count == 1 { "photo" } else { "photos" },
                    format_bytes(sel_bytes)
                )
            })?;
        self.import_run_btn
            .set_enabled(self.import_state.importing || (sel_count > 0 && dest_picked))?;

        self.import_ready_label.set_visible(in_import)?;
        let ready_text = if self.import_state.importing {
            "Import running…".to_owned()
        } else if sel_count == 0 {
            "Nothing selected for import".to_owned()
        } else if !dest_picked {
            "Pick a destination folder to import".to_owned()
        } else {
            format!(
                "Ready: {sel_count} {} ({})",
                if sel_count == 1 { "photo" } else { "photos" },
                format_bytes(sel_bytes)
            )
        };
        self.import_ready_label.set_text(ready_text)?;

        self.import_progress
            .set_visible(in_import && self.import_state.importing)?;
        Ok(())
    }

    fn sync_import_scrollbar(&mut self, viewport: Size) -> Result<()> {
        let total_h = self.import_state.total_content_height(viewport);
        if total_h <= viewport.height + 1.0 {
            self.grid_scrollbar.set_visible(false)?;
            self.import_state.scroll_y = 0.0;
            return Ok(());
        }
        let max_scroll = (total_h - viewport.height).max(0.0);
        self.import_state.scroll_y = self.import_state.scroll_y.clamp(0.0, max_scroll);
        let total = total_h.ceil().max(1.0) as usize;
        let page = (viewport.height.floor().max(1.0) as usize).min(total);
        self.grid_scrollbar.set_minimum(0)?;
        self.grid_scrollbar.set_maximum(total)?;
        self.grid_scrollbar.set_page(page)?;
        self.grid_scrollbar
            .set_pos(self.import_state.scroll_y.round() as usize)?;
        self.grid_scrollbar.set_visible(true)?;
        Ok(())
    }

    fn scan_active_import_source(&mut self) {
        let Some(idx) = self.import_state.active_source else {
            return;
        };
        if let Some(ImportSourceItem::Scanner { key, .. }) =
            self.import_state.sources.get(idx).cloned()
        {
            self.import_state.photos.clear();
            self.import_state.selected_keys.clear();
            self.import_state.listing = ImportListing::Loaded;
            if let Some(device_key) = key {
                let session_dir =
                    scanner_src::session_scan_dir(&self.settings.cache_root, &device_key);
                let _ = scanner_src::prepare_session_dir(&session_dir);
                self.start_scanner_caps_fetch(device_key);
                self.schedule_scanner_push_poll();
            } else {
                self.disarm_push_engine();
                self.import_state.platen.scanner_key = None;
                self.import_state.platen.endpoint = None;
                self.import_state.platen.caps = None;
                self.import_state.platen.caps_loading = false;
                self.import_state.platen.status = "Ready".to_owned();
            }
            return;
        }
        self.disarm_push_engine();
        let Some(folder) = self
            .import_state
            .sources
            .get(idx)
            .and_then(ImportSourceItem::folder_path)
            .cloned()
        else {
            self.import_state.photos.clear();
            self.import_state.listing = ImportListing::Loaded;
            return;
        };
        self.import_state.listing = ImportListing::Loading;
        self.import_state.photos.clear();
        self.import_state.selected_keys.clear();
        let pref = self.settings.pair_preference.into();
        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = AtomicBool::new(false);
            let backing = SourceBacking::Path(folder);
            let res = import::scan_source_with_broker(
                &PathSource,
                &backing,
                pref,
                Some(&broker),
                &cancel,
                &mut |_| {},
            )
            .map(|out| out.photos)
            .map_err(|err| format!("{err:?}"));
            AppMessage::ImportScanFinished(res)
        });
    }

    fn sync_import_thumbnail_demand(&mut self) {
        if self.directory_view_mode != DirectoryViewMode::Import {
            self.scheduler.clear_scope(IMPORT_SCOPE);
            return;
        }
        let variant = RenderVariant::Thumbnail { width: 224 };
        let identity = RenderIdentity::default();
        let mut requests = HashMap::new();
        let mut demands = Vec::new();
        for (rank, photo) in self.import_state.photos.iter().take(48).enumerate() {
            let SourceBacking::Path(path) = &photo.primary.backing else {
                continue;
            };
            if !self.thumbnails.needs_work_for(path, variant, identity) {
                continue;
            }
            let subscribe = if let Some(req) = self.thumbnails.begin_for(path, variant, identity) {
                requests.insert((path.clone(), identity, variant), req);
                true
            } else {
                false
            };
            demands.push(JobDemand {
                key: JobKey {
                    path: path.clone(),
                    variant,
                    render_identity: identity,
                    recipe: None,
                },
                priority: JobPriority::visible(-(rank as i32)),
                subscribe,
            });
        }
        let subs = self.scheduler.replace_scope(IMPORT_SCOPE, demands);
        self.drain_evicted_textures();
        self.dispatch_subscriptions(subs, &requests);
    }

    fn format_tooltip_lines(&self, path: &Path) -> Vec<String> {
        let display_path = thumbnail_display_path_for(
            path,
            self.developed,
            self.recipes.as_ref(),
            &self.companions,
        );
        let identity =
            render_identity_for_path(&display_path, self.developed, self.recipes.as_ref());
        let resolution = match self.thumbnails.state_for(&display_path, identity) {
            PreviewState::Loaded(preview) => Some(format_tooltip_resolution(
                preview.metadata.source_dimensions,
            )),
            _ => None,
        };
        let file_size = std::fs::metadata(path).ok().map(|m| format_bytes(m.len()));
        let capture_time = self
            .capture_times
            .get(path)
            .map(|t| format_tooltip_capture_time(*t));
        let developed = has_develop_recipe(self.recipes.as_ref(), path);
        let data = ThumbnailTooltipData {
            filename: path_display_name(path),
            format: format_tooltip_format(path),
            resolution,
            capture_time,
            developed,
        };
        let mut lines = vec![data.filename];
        let mut meta = Vec::new();
        if let Some(fmt) = data.format {
            meta.push(fmt);
        }
        if let Some(res) = data.resolution {
            meta.push(res);
        }
        if let Some(sz) = file_size {
            meta.push(sz);
        }
        if !meta.is_empty() {
            lines.push(meta.join(" · "));
        }
        if let Some(time) = data.capture_time {
            lines.push(time);
        }
        if data.developed {
            lines.push("Develop edits available".to_owned());
        }
        if let Some(story_titles) = self.story_usage_by_path.get(path)
            && !story_titles.is_empty()
        {
            let noun = if story_titles.len() == 1 {
                "story"
            } else {
                "stories"
            };
            let preview: Vec<&str> = story_titles.iter().take(3).map(String::as_str).collect();
            let suffix = if story_titles.len() > 3 { ", …" } else { "" };
            lines.push(format!(
                "In {} {noun}: {}{suffix}",
                story_titles.len(),
                preview.join(", ")
            ));
        }
        lines
    }

    fn refresh_story_usage_async(&mut self) {
        if let Some(prev) = self.story_usage_cancel.take() {
            prev.store(true, Ordering::Release);
        }
        self.story_usage_seq = self.story_usage_seq.wrapping_add(1);
        let seq = self.story_usage_seq;
        let root = self.settings.root.clone();
        // Query all images in the loaded directory (or recursive view) so
        // switching Saved Selection chips within the same folder never drops tooltips.
        let paths: Vec<PathBuf> = if let Some(rec) = &self.recursive_images {
            rec.paths.clone()
        } else if matches!(self.selection_mode, GridSelectionMode::Viewer { .. }) {
            self.visible_grid_images()
        } else {
            self.model
                .loaded(self.selected)
                .map(|c| c.images.clone())
                .unwrap_or_default()
        };
        if paths.is_empty() {
            self.story_usage_by_path.clear();
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.story_usage_cancel = Some(Arc::clone(&cancel));
        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let Some(_permit) =
                broker.acquire(ResourceKind::DiskIo, TaskPriority::NearViewport, &cancel)
            else {
                return AppMessage::StoryUsageLoaded {
                    seq: 0,
                    root,
                    usage: HashMap::new(),
                };
            };
            if cancel.load(Ordering::Acquire) {
                return AppMessage::StoryUsageLoaded {
                    seq: 0,
                    root,
                    usage: HashMap::new(),
                };
            }
            let raw = catalog::stories::story_usage_by_path(&root, &paths).unwrap_or_default();
            let usage: HashMap<PathBuf, Vec<String>> = raw
                .into_iter()
                .map(|(p, stories)| (p, stories.into_iter().map(|(_, title)| title).collect()))
                .collect();
            AppMessage::StoryUsageLoaded { seq, root, usage }
        });
    }

    fn load_stories_index(&mut self) {
        self.story_index_load_seq = self.story_index_load_seq.wrapping_add(1);
        let seq = self.story_index_load_seq;
        let root = self.settings.root.clone();
        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = AtomicBool::new(false);
            let _io = broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
            let site_config = catalog::stories::load_site_config(&root).ok();
            let summaries = catalog::stories::list_story_summaries(&root).ok();
            let cover_paths = summaries
                .as_ref()
                .map(|list| {
                    let cover_ids: Vec<i64> =
                        list.iter().filter_map(|s| s.cover_asset_id).collect();
                    catalog::stories::resolve_asset_paths(&root, &cover_ids).unwrap_or_default()
                })
                .unwrap_or_default();
            AppMessage::StoriesIndexLoaded {
                seq,
                root,
                site_config,
                summaries,
                cover_paths,
            }
        });
    }

    #[cfg(feature = "screenshot-tour")]
    fn load_stories_index_sync(&mut self) {
        let root = &self.settings.root;
        if let Ok(cfg) = catalog::stories::load_site_config(root) {
            self.stories_index.site_config = cfg;
        }
        if let Ok(summaries) = catalog::stories::list_story_summaries(root) {
            let cover_ids: Vec<i64> = summaries.iter().filter_map(|s| s.cover_asset_id).collect();
            if let Ok(paths) = catalog::stories::resolve_asset_paths(root, &cover_ids) {
                self.stories_canvas.asset_paths = paths;
            }
            if self
                .stories_index
                .selected_story_id
                .is_none_or(|id| !summaries.iter().any(|s| s.id == id))
            {
                self.stories_index.selected_story_id = summaries.first().map(|s| s.id);
            }
            self.stories_index.summaries = summaries;
        }
    }

    fn sync_story_cover_demand(&mut self, paths: &[PathBuf]) {
        let variant = self.grid_thumbnail_variant();
        let mut requests = HashMap::new();
        let mut demands = Vec::new();
        for (rank, path) in paths.iter().enumerate() {
            let (display_path, identity) = self.resolve_grid_thumbnail(path);
            if !self
                .thumbnails
                .needs_work_for(&display_path, variant, identity)
            {
                continue;
            }
            let subscribe =
                if let Some(req) = self.thumbnails.begin_for(&display_path, variant, identity) {
                    requests.insert((display_path.clone(), identity, variant), req);
                    true
                } else {
                    false
                };
            let recipe = if self.developed {
                self.recipes
                    .as_ref()
                    .and_then(|map| map.get(&display_path))
                    .map(|entry| Arc::new(entry.recipe.clone()))
            } else {
                None
            };
            demands.push(JobDemand {
                key: JobKey {
                    path: display_path,
                    variant,
                    render_identity: identity,
                    recipe,
                },
                priority: JobPriority::visible(-(rank as i32)),
                subscribe,
            });
        }
        let subs = self.scheduler.replace_scope(STORY_STRIP_SCOPE, demands);
        self.drain_evicted_textures();
        self.dispatch_subscriptions(subs, &requests);
    }

    fn sync_story_studio_thumbnail_demand(&mut self, paths: &[PathBuf]) {
        let variant = self.grid_thumbnail_variant();
        let mut requests = HashMap::new();
        let mut demands = Vec::new();
        for (rank, path) in paths.iter().enumerate() {
            let (display_path, identity) = self.resolve_grid_thumbnail(path);
            if !self
                .thumbnails
                .needs_work_for(&display_path, variant, identity)
            {
                continue;
            }
            let subscribe =
                if let Some(req) = self.thumbnails.begin_for(&display_path, variant, identity) {
                    requests.insert((display_path.clone(), identity, variant), req);
                    true
                } else {
                    false
                };
            let recipe = if self.developed {
                self.recipes
                    .as_ref()
                    .and_then(|map| map.get(&display_path))
                    .map(|entry| Arc::new(entry.recipe.clone()))
            } else {
                None
            };
            demands.push(JobDemand {
                key: JobKey {
                    path: display_path,
                    variant,
                    render_identity: identity,
                    recipe,
                },
                priority: JobPriority::visible(-(rank as i32)),
                subscribe,
            });
        }
        let subs = self.scheduler.replace_scope(STORY_STRIP_SCOPE, demands);
        self.drain_evicted_textures();
        self.dispatch_subscriptions(subs, &requests);
    }

    fn has_pending_story_saves_for_root(&self, root: &Path) -> bool {
        self.in_flight_story_save
            .as_ref()
            .is_some_and(|s| s.root == root)
            || self.pending_story_save_queue.iter().any(|s| s.root == root)
    }

    fn has_pending_story_save_for_id(&self, root: &Path, story_id: i64) -> bool {
        self.in_flight_story_save
            .as_ref()
            .is_some_and(|s| s.root == root && s.story.id == Some(story_id))
            || self
                .pending_story_save_queue
                .iter()
                .any(|s| s.root == root && s.story.id == Some(story_id))
    }

    fn open_story_in_studio(&mut self, story_id: i64) -> Result<()> {
        self.story_open_seq = self.story_open_seq.wrapping_add(1);
        self.story_create_seq = self.story_create_seq.wrapping_add(1);
        self.story_create_in_flight = false;
        let seq = self.story_open_seq;
        let root = self.settings.root.clone();
        if self.has_pending_story_save_for_id(&root, story_id) {
            self.pending_after_story_saves
                .push(AppMessage::StoriesOpenDeferred {
                    seq,
                    root,
                    story_id,
                });
            return Ok(());
        }
        self.spawn_open_story_in_studio(seq, root, story_id);
        Ok(())
    }

    fn spawn_open_story_in_studio(&self, seq: u64, root: PathBuf, story_id: i64) {
        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = AtomicBool::new(false);
            let result = (|| -> Result<Option<LoadedStoryPayload>> {
                let _io = broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
                let Some(story) = catalog::stories::load_story(&root, story_id)? else {
                    return Ok(None);
                };
                let asset_ids: Vec<i64> = story
                    .referenced_asset_entries()
                    .into_iter()
                    .map(|(id, _, _)| id)
                    .collect();
                let paths =
                    catalog::stories::resolve_asset_paths(&root, &asset_ids).unwrap_or_default();
                Ok(Some((Box::new(story), paths)))
            })()
            .map_err(|e| format!("{e:#}"));
            AppMessage::StoryOpenLoaded { seq, root, result }
        });
    }

    #[cfg(feature = "screenshot-tour")]
    fn open_story_in_studio_sync(&mut self, story_id: i64) -> Result<()> {
        let Some(story) = catalog::stories::load_story(&self.settings.root, story_id)? else {
            self.stories_index.status_banner =
                Some("Story could not be found in catalog".to_owned());
            return Ok(());
        };
        let asset_ids: Vec<i64> = story
            .referenced_asset_entries()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        let paths = catalog::stories::resolve_asset_paths(&self.settings.root, &asset_ids)
            .unwrap_or_default();
        self.open_loaded_story_in_studio_with_assets(story, Some(paths))
    }

    #[cfg(feature = "screenshot-tour")]
    fn open_loaded_story_in_studio(&mut self, story: stories::Story) -> Result<()> {
        self.open_loaded_story_in_studio_with_assets(story, Some(HashMap::new()))
    }

    fn open_loaded_story_in_studio_with_assets(
        &mut self,
        story: stories::Story,
        preloaded_assets: Option<HashMap<i64, PathBuf>>,
    ) -> Result<()> {
        if !self.close_story_studio(false)? {
            return Ok(());
        }
        // Invalidate any earlier concurrent open/create requests so they cannot
        // hijack the newly opened Studio session.
        self.story_open_seq = self.story_open_seq.wrapping_add(1);
        self.story_create_seq = self.story_create_seq.wrapping_add(1);
        self.story_create_in_flight = false;
        self.stories_canvas.asset_paths = preloaded_assets.unwrap_or_default();
        self.stories_canvas.scroll_y = 0.0;
        self.stories_canvas.drag = None;
        self.story_preview_session = self.story_preview_session.wrapping_add(1);
        let session_id = self.story_preview_session;

        let initial_dimensions =
            self.cached_dimensions_for_assets(&self.stories_canvas.asset_paths);
        let initial_recipes: Option<HashMap<PathBuf, catalog::RecipeEntry>> =
            self.recipes.as_ref().map(|all| {
                self.stories_canvas
                    .asset_paths
                    .values()
                    .filter_map(|p| all.get(p).map(|e| (p.clone(), e.clone())))
                    .collect()
            });
        let initial_data = PreviewInitialData {
            asset_paths: self.stories_canvas.asset_paths.clone(),
            asset_dimensions: initial_dimensions,
            recipes: initial_recipes,
            map_cache_db: Some(self.settings.cache_root.join("map").join("ambient.sqlite3")),
        };

        let tx = self.async_bridge.sender();
        let preview_handle = PreviewServerHandle::start_on_compio(
            self.settings.root.clone(),
            self.render_pipeline.pipeline.clone(),
            self.stories_index.site_config.clone(),
            story.clone(),
            initial_data,
            Arc::new(move |action| {
                let _ = tx
                    .unbounded_send(AppMessage::StoryPreviewActionReceived { session_id, action });
            }),
        );
        match preview_handle {
            Ok(handle) => {
                let url = handle.story_url();
                let _ = self.story_webview.navigate(&url);
                self.story_preview_server = Some(handle);
                self.stories_index.status_banner = None;
            }
            Err(err) => {
                self.stories_index.status_banner =
                    Some(format!("Live preview server unavailable: {err:#}"));
            }
        }

        self.story_studio = Some(StoryStudioState::open(story));
        self.sync_story_picker_sources_and_load()?;
        self.sync_story_block_inspector()?;
        self.sync_stories_chrome()?;
        self.update_header()?;
        Ok(())
    }

    fn persist_active_story(&mut self) -> Result<()> {
        self.schedule_persist_active_story(false)
    }

    fn enqueue_story_save(&mut self, req: PendingStorySave) {
        if self.in_flight_story_save.is_some() {
            if let Some(back) = self.pending_story_save_queue.back_mut()
                && back.root == req.root
                && back.story.uuid == req.story.uuid
            {
                let reload = back.reload_index || req.reload_index;
                *back = PendingStorySave {
                    reload_index: reload,
                    ..req
                };
            } else {
                self.pending_story_save_queue.push_back(req);
            }
            return;
        }
        self.spawn_story_save(req);
    }

    fn spawn_story_save(&mut self, req: PendingStorySave) {
        self.story_save_seq = self.story_save_seq.wrapping_add(1);
        let seq = self.story_save_seq;
        let root = req.root.clone();
        let story_clone = req.story.clone();
        let saved_revision = req.revision;
        let session_id = req.session_id;
        let reload_index = req.reload_index;
        self.in_flight_story_save = Some(req);
        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = AtomicBool::new(false);
            let result = (|| -> Result<(Box<Story>, HashMap<i64, PathBuf>)> {
                let _io = broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
                let saved = catalog::stories::save_story(&root, &story_clone)?;
                let asset_ids: Vec<i64> = saved
                    .referenced_asset_entries()
                    .into_iter()
                    .map(|(id, _, _)| id)
                    .collect();
                let asset_paths =
                    catalog::stories::resolve_asset_paths(&root, &asset_ids).unwrap_or_default();
                Ok((Box::new(saved), asset_paths))
            })()
            .map_err(|e| format!("{e:#}"));
            AppMessage::StoryPersistFinished {
                seq,
                session_id,
                saved_revision,
                root,
                reload_index,
                result,
            }
        });
    }

    fn schedule_persist_active_story(&mut self, reload_index: bool) -> Result<()> {
        let Some(studio) = self.story_studio.as_ref() else {
            return Ok(());
        };
        if !studio.dirty || studio.transient {
            return Ok(());
        }
        #[cfg(feature = "screenshot-tour")]
        if super::screenshot_tour::real_suite_tour_active() {
            return Ok(());
        }
        // Validate in-memory synchronously (microseconds) so invalid edits
        // surface immediately without touching SQLite on the UI thread.
        studio.story.validate()?;

        let story_clone = studio.story.clone();
        let saved_revision = studio.revision;
        let session_id = self.story_preview_session;

        // Immediately push the latest in-memory story to the local preview server
        // so live preview updates with zero SQLite wait.
        let cached_dims = self.cached_dimensions_for_assets(&self.stories_canvas.asset_paths);
        if let Some(server) = &self.story_preview_server {
            server.seed_assets(
                &self.stories_canvas.asset_paths,
                &cached_dims,
                self.recipes.as_ref(),
            );
            server.update_story_async(self.stories_index.site_config.clone(), story_clone.clone());
        }
        self.recompute_story_picker_candidates();

        self.enqueue_story_save(PendingStorySave {
            root: self.settings.root.clone(),
            story: story_clone,
            revision: saved_revision,
            session_id,
            reload_index,
        });
        Ok(())
    }

    fn flush_and_close_stories_for_quit(&mut self) {
        self.cancel_ensure_thumbnails();
        if let Some(cancel) = self.story_build_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = self.story_raw_export_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = self.story_draft_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = self.story_map_job_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = self.story_video_job_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        let skip_persist = self.story_studio.as_ref().is_some_and(|s| s.transient);
        #[cfg(feature = "screenshot-tour")]
        let skip_persist = skip_persist || super::screenshot_tour::real_suite_tour_active();
        if !skip_persist {
            let _ = self.commit_pending_story_textbox_edit();
            while let Some(pending) = self.pending_story_save_queue.pop_front() {
                let _ = catalog::stories::save_story(&pending.root, &pending.story);
            }
            if let Some(studio) = self.story_studio.as_mut()
                && studio.dirty
                && studio.story.validate().is_ok()
            {
                let _ = catalog::stories::save_story(&self.settings.root, &studio.story);
                studio.dirty = false;
            }
        }
        let _ = self.close_story_studio(true);
    }

    fn cancel_story_drag(&mut self) -> bool {
        if self.stories_canvas.drag.take().is_some() {
            let _ = self.workspace_canvas.set_mouse_capture(false);
            let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
            true
        } else {
            false
        }
    }

    fn refresh_story_preview_and_save(&mut self) {
        if let Err(err) = self.persist_active_story() {
            if let (Some(studio), Some(server)) = (&self.story_studio, &self.story_preview_server) {
                server.update_story_async(
                    self.stories_index.site_config.clone(),
                    studio.story.clone(),
                );
            }
            self.stories_index.status_banner = Some(format!("Story save failed: {err}"));
        } else {
            self.stories_index.status_banner = None;
        }
    }

    fn sync_story_progress_visibility(&mut self) {
        let in_import = self.directory_view_mode == DirectoryViewMode::Import;
        let import_progress_active = in_import && self.import_state.importing;
        let story_busy = self.stories_index.build_in_progress || self.story_draft_cancel.is_some();
        if !story_busy {
            let _ = self.story_progress.set_indeterminate(false);
        }
        let _ = self
            .story_progress
            .set_visible(story_busy && !import_progress_active);
    }

    fn cleanup_orphaned_story_files(
        &self,
        root: PathBuf,
        story_uuid: String,
        rel_paths: Vec<String>,
    ) {
        if rel_paths.is_empty() {
            return;
        }
        let broker = self.broker.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = AtomicBool::new(false);
            let _io = broker.acquire(ResourceKind::DiskIo, TaskPriority::Maintenance, &cancel);
            if let Ok(attach_dir) = stories::story_attachments_dir(&root, &story_uuid) {
                for rel in rel_paths {
                    if stories::validate_story_relative_path(&rel).is_ok() {
                        let _ = std::fs::remove_file(attach_dir.join(rel));
                    }
                }
            }
            AppMessage::Redraw
        });
    }

    /// Commits any unapplied text sitting in `story_block_textbox` into the
    /// currently selected block before changing selection, mutating blocks, or
    /// leaving Story Studio.
    ///
    /// Returns `Ok(Ok(changed))` on success, or `Ok(Err(validation_message))`
    /// when the textbox contains invalid input (e.g. malformed video URL) so
    /// callers can keep Studio open or preserve the error banner.
    fn commit_pending_story_textbox_edit(&mut self) -> Result<std::result::Result<bool, String>> {
        if self.story_studio.is_none() || !self.story_block_textbox.is_visible()? {
            return Ok(Ok(false));
        }
        let text = self.story_block_textbox.text()?;
        let mut parse_error: Option<String> = None;
        let changed =
            if let Some(studio) = self.story_studio.as_mut()
                && let Some(id) = studio.selected_block_id.clone()
            {
                match studio.selected_block() {
                    Some(StoryBlock::Heading { .. } | StoryBlock::Text { .. }) => {
                        studio.update_heading_or_text(&id, text)
                    }
                    Some(StoryBlock::Map {
                        mode: stories::MapMode::RoadRoute { profile, .. },
                        ..
                    }) => {
                        let profile = *profile;
                        let stops: Vec<stories::MapStop> = text
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .map(|l| {
                                let coords = stories::routing::parse_direct_lat_lon(l);
                                stories::MapStop {
                                    label: l.to_owned(),
                                    lat: coords.map(|(la, _)| la),
                                    lon: coords.map(|(_, lo)| lo),
                                }
                            })
                            .collect();
                        studio.update_map_stops(&id, stops, profile)
                    }
                    Some(StoryBlock::Map {
                        mode: stories::MapMode::AreaPins { .. },
                        ..
                    }) => {
                        let pins: Vec<stories::MapStop> = text
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .map(|l| {
                                let coords = stories::routing::parse_direct_lat_lon(l);
                                stories::MapStop {
                                    label: l.to_owned(),
                                    lat: coords.map(|(la, _)| la),
                                    lon: coords.map(|(_, lo)| lo),
                                }
                            })
                            .collect();
                        studio.update_map_stops(&id, pins, stories::RouteProfile::Driving)
                    }
                    Some(StoryBlock::Video {
                        source:
                            stories::VideoSource::External {
                                url: current_url, ..
                            },
                        aspect_ratio,
                        ..
                    }) => {
                        let trimmed = text.trim();
                        if trimmed == current_url.trim() {
                            false
                        } else {
                            let ar = *aspect_ratio;
                            match stories::parse_external_video_url(trimmed) {
                                Ok((provider, video_id, canonical_url)) => studio
                                    .set_external_video(&id, canonical_url, provider, video_id, ar),
                                Err(err) => {
                                    parse_error = Some(format!("Invalid video URL: {err}"));
                                    false
                                }
                            }
                        }
                    }
                    _ => false,
                }
            } else {
                false
            };
        if let Some(err) = parse_error {
            self.stories_index.status_banner = Some(err.clone());
            return Ok(Err(err));
        }
        if changed {
            let cancelled = self.cancel_in_flight_story_map_job();
            self.refresh_story_preview_and_save();
            if cancelled {
                self.sync_stories_chrome()?;
            }
        }
        Ok(Ok(changed))
    }

    fn cancel_in_flight_story_map_job(&mut self) -> bool {
        if let Some(cancel) = self.story_map_job_cancel.take() {
            cancel.store(true, Ordering::Release);
            self.story_map_job_seq = self.story_map_job_seq.wrapping_add(1);
            true
        } else {
            false
        }
    }

    fn cancel_in_flight_story_video_job(&mut self) -> bool {
        if let Some(cancel) = self.story_video_job_cancel.take() {
            cancel.store(true, Ordering::Release);
            self.story_video_job_seq = self.story_video_job_seq.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Closes Story Studio. When `force` is `false`, returns `Ok(false)` and
    /// keeps Studio open with an error banner if validation or persisting a
    /// dirty story fails so user edits are never silently discarded.
    fn close_story_studio(&mut self, force: bool) -> Result<bool> {
        let skip_persist = self.story_studio.as_ref().is_some_and(|s| s.transient);
        #[cfg(feature = "screenshot-tour")]
        let skip_persist = skip_persist || super::screenshot_tour::real_suite_tour_active();
        if !skip_persist {
            if let Ok(Err(err)) = self.commit_pending_story_textbox_edit() {
                self.stories_index.status_banner = Some(format!("Cannot leave Studio — {err}"));
                if !force {
                    return Ok(false);
                }
            }
            if self.story_studio.is_some()
                && let Err(err) = self.schedule_persist_active_story(true)
            {
                self.stories_index.status_banner =
                    Some(format!("Cannot leave Studio — save failed: {err}"));
                if !force {
                    return Ok(false);
                }
            }
        }
        if let Some(cancel) = self.story_map_job_cancel.take() {
            cancel.store(true, Ordering::Release);
            self.story_map_job_seq = self.story_map_job_seq.wrapping_add(1);
        }
        if let Some(cancel) = self.story_video_job_cancel.take() {
            cancel.store(true, Ordering::Release);
            self.story_video_job_seq = self.story_video_job_seq.wrapping_add(1);
        }
        if let Some(server) = self.story_preview_server.take() {
            server.shutdown();
        }
        self.hide_story_layout_popover(false);
        let _ = self.story_webview.navigate("about:blank");
        self.story_preview_session = self.story_preview_session.wrapping_add(1);
        self.story_studio = None;
        self.cancel_story_drag();
        self.stories_canvas.scroll_y = 0.0;
        if let Some(cancel) = self.story_picker_cancel.take() {
            cancel.store(true, Ordering::Release);
            self.broker.notify_pool(ResourceKind::DiskIo);
        }
        self.story_picker_load_seq = self.story_picker_load_seq.wrapping_add(1);
        self.story_picker = StoryPickerCanvasState::default();
        self.story_picker_dirs.clear();
        self.story_picker_sel_names = vec![None];
        self.scheduler.clear_scope(STORY_PICKER_SCOPE);
        self.scheduler.clear_scope(STORY_STRIP_SCOPE);
        Ok(true)
    }

    // ─── Stage 4: Multi-Directory Story Picker & Auto-Draft Helpers ──────────

    fn sync_story_picker_sources_and_load(&mut self) -> Result<()> {
        let Some(studio) = &self.story_studio else {
            return Ok(());
        };
        let root = self.settings.root.clone();
        let current_tree_dir = self.selected_dir_path();

        let mut dirs: Vec<(PathBuf, String)> = Vec::new();
        let mut seen = HashSet::new();
        for src in &studio.story.sources {
            let abs = src.directory.clone();
            if seen.insert(abs.clone()) {
                let label = abs
                    .strip_prefix(&root)
                    .ok()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| format!("★ {}", p.display()))
                    .unwrap_or_else(|| "Library Root (Pinned)".to_owned());
                dirs.push((abs, label));
            }
        }
        if seen.insert(current_tree_dir.clone()) {
            let label = current_tree_dir
                .strip_prefix(&root)
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| format!("Active: {}", p.display()))
                .unwrap_or_else(|| "Active: Library Root".to_owned());
            dirs.push((current_tree_dir, label));
        }

        self.story_picker_source_combo.clear()?;
        self.story_picker_dirs.clear();
        for (abs, label) in dirs {
            self.story_picker_source_combo.push(label)?;
            self.story_picker_dirs.push(abs);
        }

        let target_dir = studio
            .picker_active_dir
            .as_ref()
            .filter(|abs| self.story_picker_dirs.contains(*abs))
            .cloned()
            .or_else(|| self.story_picker_dirs.first().cloned());

        let selected_idx = target_dir
            .as_ref()
            .and_then(|d| self.story_picker_dirs.iter().position(|x| x == d))
            .unwrap_or(0);
        if !self.story_picker_dirs.is_empty() {
            let _ = self.story_picker_source_combo.set_selection(selected_idx);
        }

        if let Some(dir) = target_dir {
            let needs_load = self.story_picker.active_dir.as_ref() != Some(&dir);
            self.story_picker.active_dir = Some(dir.clone());
            self.sync_story_picker_selections()?;
            if needs_load {
                self.load_story_picker_dir_async(dir);
            } else {
                self.recompute_story_picker_candidates();
            }
        }
        Ok(())
    }

    fn load_story_picker_dir_async(&mut self, dir: PathBuf) {
        if let Some(prev) = self.story_picker_cancel.take() {
            prev.store(true, Ordering::Release);
            self.broker.notify_pool(ResourceKind::DiskIo);
        }
        self.story_picker_load_seq = self.story_picker_load_seq.wrapping_add(1);
        let seq = self.story_picker_load_seq;
        let root = self.settings.root.clone();
        self.story_picker.dir_images.clear();
        self.story_picker.visible_candidates.clear();
        self.story_picker.selected_paths.clear();
        self.story_picker.collapsed_groups.clear();
        self.story_picker.scroll_y = 0.0;

        let dir_label = path_display_name(&dir);
        let scanner = self.directory_scanner.clone();
        let metadata_loader = self.metadata_loader.clone();
        let broker = self.broker.clone();
        let pref = self.settings.pair_preference.into();
        let hidden = self.hidden_subtrees.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.story_picker_cancel = Some(Arc::clone(&cancel));
        let dir_clone = dir.clone();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let _task = broker.track_task(
                TrackedTaskKind::RecursiveGrid,
                format!("Story picker: {dir_label}"),
                TaskPriority::Interactive,
                TrackedTaskStatus::Running,
                Some(Arc::clone(&cancel)),
            );
            let outcome = controller::collect_recursive_images_cached(
                &scanner,
                &metadata_loader,
                dir_clone.clone(),
                pref,
                &hidden,
                Arc::clone(&cancel),
            );
            let cancelled = cancel.load(Ordering::Acquire)
                || outcome
                    .as_ref()
                    .err()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::Interrupted);
            AppMessage::StoryPickerDirLoaded {
                seq,
                root,
                dir: dir_clone,
                cancelled,
                result: outcome
                    .map(|(rec, _missing)| (rec.paths, rec.companions))
                    .map_err(|e| e.to_string()),
            }
        });
    }

    fn sync_story_picker_selections(&mut self) -> Result<()> {
        self.story_picker_sel_combo.clear()?;
        self.story_picker_sel_names.clear();
        self.story_picker_sel_combo.push("All photos")?;
        self.story_picker_sel_names.push(None);

        let active_sel = self
            .story_studio
            .as_ref()
            .and_then(|s| s.picker_active_selection.clone());
        let mut selected_idx = 0usize;

        if let Some(dir) = self.story_picker.active_dir.clone() {
            // Collect selections from `dir` and all non-hidden nested subdirectories.
            let mut matching_dirs: Vec<PathBuf> = self
                .selections_by_dir
                .keys()
                .filter(|sub| {
                    sub.starts_with(&dir)
                        && !self
                            .hidden_subtrees
                            .iter()
                            .any(|hidden| sub.starts_with(hidden))
                })
                .cloned()
                .collect();
            matching_dirs.sort();
            for sub in matching_dirs {
                let Some(sels) = self.selections_by_dir.get(&sub) else {
                    continue;
                };
                let rel_prefix = sub
                    .strip_prefix(&dir)
                    .ok()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.display().to_string());
                for sel in sels {
                    let idx = self.story_picker_sel_names.len();
                    let encoded_key = match &rel_prefix {
                        Some(rel) => format!("{rel} / {}", sel.name),
                        None => sel.name.clone(),
                    };
                    self.story_picker_sel_combo
                        .push(format!("{encoded_key} ({})", sel.members.len()))?;
                    if active_sel.as_deref() == Some(encoded_key.as_str()) {
                        selected_idx = idx;
                    }
                    self.story_picker_sel_names.push(Some((
                        sub.clone(),
                        sel.name.clone(),
                        encoded_key,
                    )));
                }
            }
        }
        let _ = self.story_picker_sel_combo.set_selection(selected_idx);
        if selected_idx == 0
            && self.selections_loaded
            && let Some(studio) = self.story_studio.as_mut()
        {
            studio.picker_active_selection = None;
        }
        Ok(())
    }

    fn recompute_story_picker_candidates(&mut self) {
        let used_ids: HashSet<i64> = self
            .story_studio
            .as_ref()
            .map(StoryStudioState::used_asset_ids)
            .unwrap_or_default();
        self.story_picker.used_paths = self
            .stories_canvas
            .asset_paths
            .iter()
            .filter(|(id, _)| used_ids.contains(id))
            .map(|(_, path)| path.clone())
            .collect();
        let unused_only = self
            .story_studio
            .as_ref()
            .is_some_and(|s| s.picker_unused_only);
        let active_sel_members: Option<HashSet<PathBuf>> =
            self.story_picker.active_dir.as_ref().and_then(|dir| {
                let active_key = self
                    .story_studio
                    .as_ref()
                    .and_then(|s| s.picker_active_selection.as_deref())?;
                if let Some((sel_dir, sel_name, _)) = self
                    .story_picker_sel_names
                    .iter()
                    .flatten()
                    .find(|(_, _, key)| key == active_key)
                {
                    return self
                        .selections_by_dir
                        .get(sel_dir)?
                        .iter()
                        .find(|s| s.name == *sel_name)
                        .map(|s| s.members.iter().cloned().collect());
                }
                self.selections_by_dir
                    .get(dir)?
                    .iter()
                    .find(|s| s.name == active_key)
                    .map(|s| s.members.iter().cloned().collect())
            });

        self.story_picker.visible_candidates = self
            .story_picker
            .dir_images
            .iter()
            .filter(|p| active_sel_members.as_ref().is_none_or(|m| m.contains(*p)))
            .filter(|p| !unused_only || !self.story_picker.used_paths.contains(*p))
            .cloned()
            .collect();
        let vis_set: HashSet<&PathBuf> = self.story_picker.visible_candidates.iter().collect();
        self.story_picker
            .selected_paths
            .retain(|p| vis_set.contains(p));
    }

    fn sync_story_picker_thumbnail_demand(&mut self, paths: &[PathBuf]) {
        let variant = self.grid_thumbnail_variant();
        let mut requests = HashMap::new();
        let mut demands = Vec::new();
        for (rank, path) in paths.iter().enumerate() {
            let (display_path, identity) = self.resolve_grid_thumbnail(path);
            if !self
                .thumbnails
                .needs_work_for(&display_path, variant, identity)
            {
                continue;
            }
            let subscribe =
                if let Some(req) = self.thumbnails.begin_for(&display_path, variant, identity) {
                    requests.insert((display_path.clone(), identity, variant), req);
                    true
                } else {
                    false
                };
            let recipe = if self.developed {
                self.recipes
                    .as_ref()
                    .and_then(|map| map.get(&display_path))
                    .map(|entry| Arc::new(entry.recipe.clone()))
            } else {
                None
            };
            demands.push(JobDemand {
                key: JobKey {
                    path: display_path,
                    variant,
                    render_identity: identity,
                    recipe,
                },
                priority: JobPriority::visible(-(rank as i32)),
                subscribe,
            });
        }
        let subs = self.scheduler.replace_scope(STORY_PICKER_SCOPE, demands);
        self.drain_evicted_textures();
        self.dispatch_subscriptions(subs, &requests);
    }

    fn paint_story_picker_drawer(&mut self, sender: &ComponentSender<Self>) -> Result<()> {
        if self.directory_view_mode != DirectoryViewMode::Stories || self.story_studio.is_none() {
            return Ok(());
        }
        let size = self.story_picker_canvas.size()?;
        if size.width <= 1.0 || size.height <= 1.0 {
            return Ok(());
        }
        let thumb_variant = self.grid_thumbnail_variant();
        let developed = self.developed;
        let recipes_ref = self.recipes.as_ref();
        let companions_ref = &self.companions;
        let (device_lost, visible_paths) = {
            let mut ctx = self.story_picker_canvas.context()?;
            paint_story_picker_canvas(
                &mut ctx,
                size,
                &mut self.story_picker,
                &self.thumbnails,
                &mut self.canvas_image_cache,
                self.palette,
                thumb_variant,
                |p| {
                    let display =
                        thumbnail_display_path_for(p, developed, recipes_ref, companions_ref);
                    let id = render_identity_for_path(&display, developed, recipes_ref);
                    (display, id)
                },
            )?
        };
        if device_lost {
            self.canvas_image_cache.clear();
            sender.post(AppMessage::StoryPickerRedraw);
        }
        self.sync_story_picker_thumbnail_demand(&visible_paths);
        Ok(())
    }

    fn add_paths_to_active_story(
        &mut self,
        paths: &[PathBuf],
        clear_picker_selection: bool,
    ) -> Result<bool> {
        if paths.is_empty() || self.story_studio.is_none() {
            return Ok(false);
        }
        if self.commit_pending_story_textbox_edit()?.is_err() {
            return Ok(true);
        }
        let session_id = self.story_preview_session;
        let root = self.settings.root.clone();
        let broker = self.broker.clone();
        let paths_owned = paths.to_vec();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = Arc::new(AtomicBool::new(false));
            let _task = broker.track_task(
                TrackedTaskKind::StoryBuild,
                "Registering story photos",
                TaskPriority::Visible,
                TrackedTaskStatus::Running,
                Some(Arc::clone(&cancel)),
            );
            let result = (|| -> Result<HashMap<PathBuf, i64>> {
                let _io = broker
                    .acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel)
                    .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
                if cancel.load(Ordering::Acquire) {
                    anyhow::bail!("cancelled");
                }
                catalog::stories::ensure_asset_ids_best_effort(&root, &paths_owned)
            })()
            .map_err(|e| format!("{e:#}"));
            AppMessage::StoryAddPathsResolved {
                session_id,
                root,
                paths: paths_owned,
                clear_picker_selection,
                result,
            }
        });
        Ok(true)
    }

    fn set_cover_from_path(&mut self, path: &Path) -> Result<bool> {
        if self.story_studio.is_none() {
            return Ok(false);
        }
        if self.commit_pending_story_textbox_edit()?.is_err() {
            return Ok(true);
        }
        self.story_cover_op_seq = self.story_cover_op_seq.wrapping_add(1);
        let seq = self.story_cover_op_seq;
        let session_id = self.story_preview_session;
        let root = self.settings.root.clone();
        let broker = self.broker.clone();
        let path_owned = path.to_path_buf();
        spawn_blocking_msg(self.async_bridge.sender(), move || {
            let cancel = AtomicBool::new(false);
            let result = {
                let _io = broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
                catalog::stories::ensure_asset_ids(&root, std::slice::from_ref(&path_owned))
            }
            .map_err(|e| format!("{e:#}"));
            AppMessage::StorySetCoverResolved {
                seq,
                session_id,
                root,
                path: path_owned,
                result,
            }
        });
        Ok(true)
    }

    async fn launch_story_draft_dialog(
        &mut self,
        paths: Vec<PathBuf>,
        scan_dir_if_empty: Option<PathBuf>,
        default_title: String,
        sources: Vec<stories::StorySource>,
    ) -> Result<bool> {
        if paths.is_empty() && scan_dir_if_empty.is_none() {
            let msg = "No photos available in the active folder/selection to draft a story";
            self.stories_index.status_banner = Some(msg.to_owned());
            self.update_header()?;
            return Ok(true);
        }
        if self.story_draft_cancel.is_some() || self.stories_index.build_in_progress {
            let msg = if self.stories_index.build_in_progress {
                "Wait for the current story export/build to finish before auto-drafting"
            } else {
                "Story auto-draft is already running"
            };
            self.stories_index.status_banner = Some(msg.to_owned());
            self.update_header()?;
            return Ok(true);
        }
        let init = StoryDraftDialogInit {
            owner: self.window.as_window(),
            default_title,
            photo_count: if paths.is_empty() && scan_dir_if_empty.is_some() {
                None
            } else {
                Some(paths.len())
            },
        };
        if let StoryDraftDialogResult::Draft {
            title,
            theme,
            include_daily_maps,
        } = StoryDraftDialog::run_until_event(init).await?
        {
            self.story_draft_seq = self.story_draft_seq.wrapping_add(1);
            let seq = self.story_draft_seq;
            let lib_root = self.settings.root.clone();
            let progress_root = lib_root.clone();
            let broker = self.broker.clone();
            let scanner = self.directory_scanner.clone();
            let pref = self.settings.pair_preference.into();
            let cancel = Arc::new(AtomicBool::new(false));
            self.story_draft_cancel = Some(Arc::clone(&cancel));
            let thumb_variant = self.grid_thumbnail_variant();
            let mut preloaded: HashMap<PathBuf, stories::draft::DraftPreloadedMeta> =
                HashMap::with_capacity(paths.len());
            for p in &paths {
                let capture_time = self.capture_times.get(p).copied();
                let gps = self.photo_coordinates.get(p).copied();
                let (display_path, identity) = self.resolve_grid_thumbnail(p);
                let dimensions =
                    match self
                        .thumbnails
                        .state_for_variant(&display_path, identity, thumb_variant)
                    {
                        PreviewState::Loaded(preview) => {
                            let (w, h) = preview.metadata.effective_full_dimensions();
                            (w > 0 && h > 0).then_some((w, h))
                        }
                        _ => None,
                    };
                if capture_time.is_some() || gps.is_some() || dimensions.is_some() {
                    preloaded.insert(
                        p.clone(),
                        stories::draft::DraftPreloadedMeta {
                            capture_time,
                            gps,
                            dimensions,
                        },
                    );
                }
            }
            let work_id = self.work.start(format!("Drafting story: {title}"));
            self.stories_index.status_banner = Some(format!("Drafting \"{title}\"…"));
            self.active_export_status = Some(format!("Drafting \"{title}\"…"));
            let _ = self.story_progress.set_indeterminate(true);
            let _ = self.story_progress.set_visible(true);
            self.sync_stories_chrome()?;
            self.update_header()?;
            let tx = self.async_bridge.sender();
            let progress_tx = tx.clone();
            spawn_blocking_msg(tx, move || {
                let res = (|| -> Result<Box<DraftStoryFinishedPayload>> {
                    if cancel.load(Ordering::Acquire) {
                        anyhow::bail!("story draft cancelled");
                    }
                    let input_paths = if paths.is_empty() {
                        if let Some(dir) = scan_dir_if_empty {
                            scanner
                                .scan_with_priority(
                                    &dir,
                                    pref,
                                    rekesz::discovery::DirectoryScanPriority::Interactive,
                                )
                                .map(|(scan, _)| scan.images)?
                        } else {
                            Vec::new()
                        }
                    } else {
                        paths
                    };
                    let rt = stories::draft::DraftStoryRuntime {
                        library_root: &lib_root,
                        broker: &broker,
                        cancel: &cancel,
                    };
                    let (drafted, asset_paths) =
                        stories::draft::draft_story_from_paths_with_progress(
                            &rt,
                            &input_paths,
                            sources,
                            stories::draft::DraftStoryOptions {
                                title,
                                theme,
                                include_daily_maps,
                                ..Default::default()
                            },
                            &preloaded,
                            |completed, total, label| {
                                let _ =
                                    progress_tx.unbounded_send(AppMessage::StoriesDraftProgress {
                                        seq,
                                        root: progress_root.clone(),
                                        label: label.to_owned(),
                                        completed,
                                        total,
                                    });
                            },
                        )?;
                    let _io = broker
                        .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, &cancel)
                        .ok_or_else(|| anyhow::anyhow!("story draft cancelled"))?;
                    let saved = catalog::stories::save_story(&lib_root, &drafted)?;
                    let summaries =
                        catalog::stories::list_story_summaries(&lib_root).unwrap_or_default();
                    let site_cfg = catalog::stories::load_site_config(&lib_root).ok();
                    Ok(Box::new(DraftStoryFinishedPayload {
                        story: saved,
                        asset_paths,
                        summaries,
                        site_cfg,
                    }))
                })()
                .map_err(|e| format!("{e:#}"));
                AppMessage::StoriesDraftFinished {
                    work_id,
                    seq,
                    root: lib_root,
                    result: res,
                }
            });
            return Ok(true);
        }
        Ok(false)
    }

    fn sync_story_block_inspector(&mut self) -> Result<()> {
        let Some(studio) = &self.story_studio else {
            return Ok(());
        };
        let selected = studio.selected_block().cloned();
        let selected_id = selected.as_ref().map(|b| b.id().to_owned());
        if self.story_layout_popover_state.target_block_id.is_some()
            && (!matches!(selected, Some(StoryBlock::PhotoGroup { .. }))
                || self.story_layout_popover_state.target_block_id != selected_id)
        {
            self.hide_story_layout_popover(true);
        }
        match selected {
            Some(StoryBlock::Heading { text, .. }) => {
                self.story_block_textbox.set_text(text)?;
                self.story_block_apply_btn.set_text("Apply Heading")?;
            }
            Some(StoryBlock::Text { markdown, .. }) => {
                self.story_block_textbox.set_text(markdown)?;
                self.story_block_apply_btn.set_text("Apply Text")?;
            }
            Some(StoryBlock::PhotoGroup { layout, .. }) => {
                self.story_group_layout_btn
                    .set_text(format!("Layout: {} ▾", layout.short_label()))?;
            }
            Some(StoryBlock::Map { mode, .. }) => match mode {
                stories::MapMode::RoadRoute { stops, profile } => {
                    let prof_idx = stories::RouteProfile::ALL
                        .iter()
                        .position(|p| *p == profile)
                        .unwrap_or(0);
                    let _ = self.story_map_profile_combo.set_selection(prof_idx);
                    let text = stops
                        .iter()
                        .map(|s| s.label.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.story_block_textbox.set_text(text)?;
                    self.story_block_apply_btn.set_text("Update Stops")?;
                    self.story_map_compute_btn.set_text("Compute Route")?;
                    self.story_map_area_btn.set_text("Area / Pins")?;
                }
                stories::MapMode::AreaPins { pins, .. } => {
                    let text = pins
                        .iter()
                        .map(|s| s.label.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.story_block_textbox.set_text(text)?;
                    self.story_block_apply_btn.set_text("Update Pins")?;
                    self.story_map_compute_btn.set_text("Render Map")?;
                    self.story_map_area_btn.set_text("Road Route")?;
                }
                stories::MapMode::GpxTrack { .. } => {
                    self.story_map_area_btn.set_text("Area / Pins")?;
                }
            },
            Some(StoryBlock::Video { source, .. }) => match source {
                stories::VideoSource::External { url, .. } => {
                    self.story_block_textbox.set_text(url)?;
                    self.story_block_apply_btn.set_text("Apply Video")?;
                }
                stories::VideoSource::Local {
                    transcode_for_web, ..
                } => {
                    self.story_video_transcode_check
                        .set_checked(transcode_for_web)?;
                }
            },
            None => {
                self.story_block_textbox.set_text("")?;
            }
        }
        Ok(())
    }

    fn selected_photo_group_layout(&self) -> Option<(String, stories::PhotoGroupLayout)> {
        let studio = self.story_studio.as_ref()?;
        match studio.selected_block() {
            Some(StoryBlock::PhotoGroup { id, layout, .. }) => Some((id.clone(), *layout)),
            _ => None,
        }
    }

    fn open_story_layout_popover(&mut self) -> Result<()> {
        let Some((block_id, _layout)) = self.selected_photo_group_layout() else {
            return Ok(());
        };
        let pop_size = STORY_LAYOUT_POPOVER_SIZE;
        self.story_layout_popover_state.target_block_id = Some(block_id);
        self.story_layout_popover_state.hovered_layout = None;
        self.story_layout_popover_state.previewed_layout = None;
        let mut pop_layout = layout! {
            Grid::from_str("1*", "1*").unwrap(),
            self.story_layout_pop_canvas => {
                column: 0,
                row: 0,
                halign: HAlign::Stretch,
                valign: VAlign::Stretch,
            },
        };
        pop_layout.set_size(pop_size)?;
        let btn_size = self.story_group_layout_btn.size()?;
        self.story_layout_popover.show_anchored(
            &self.story_group_layout_btn,
            Rect::new(Point::zero(), btn_size),
            PopoverEdge::Bottom,
            pop_size,
        )?;
        // Paint once immediately so hit-test rects exist before the first hover/click.
        self.paint_story_layout_popover_canvas()?;
        Ok(())
    }

    fn hide_story_layout_popover(&mut self, revert_preview: bool) {
        let had_preview = self
            .story_layout_popover_state
            .previewed_layout
            .take()
            .is_some();
        self.story_layout_popover_state.hovered_layout = None;
        self.story_layout_popover_state.target_block_id = None;
        self.story_layout_popover_state.hits.clear();
        let _ = self.story_layout_popover.hide();
        if revert_preview
            && had_preview
            && let (Some(studio), Some(server)) = (&self.story_studio, &self.story_preview_server)
        {
            server.update_story_async(self.stories_index.site_config.clone(), studio.story.clone());
        }
    }

    fn apply_story_layout_hover_preview(&mut self, hovered: Option<stories::PhotoGroupLayout>) {
        let Some(studio) = &self.story_studio else {
            self.story_layout_popover_state.previewed_layout = None;
            return;
        };
        let Some(target_id) = self
            .story_layout_popover_state
            .target_block_id
            .as_deref()
            .or(studio.selected_block_id.as_deref())
        else {
            self.story_layout_popover_state.previewed_layout = None;
            return;
        };
        let committed = studio.story.blocks.iter().find_map(|b| match b {
            StoryBlock::PhotoGroup { id, layout, .. } if id == target_id => Some(*layout),
            _ => None,
        });
        let Some(committed) = committed else {
            self.story_layout_popover_state.previewed_layout = None;
            return;
        };

        let desired = hovered.filter(|&layout| layout != committed);
        if self.story_layout_popover_state.previewed_layout == desired {
            return;
        }
        self.story_layout_popover_state.previewed_layout = desired;

        let Some(server) = &self.story_preview_server else {
            return;
        };
        let mut preview_story = studio.story.clone();
        if let Some(preview_layout) = desired {
            for block in &mut preview_story.blocks {
                if let StoryBlock::PhotoGroup { id, layout, .. } = block
                    && id == target_id
                {
                    *layout = preview_layout;
                    break;
                }
            }
        }
        server.update_story_async(self.stories_index.site_config.clone(), preview_story);
    }

    fn paint_story_layout_popover_canvas(&mut self) -> Result<()> {
        if !self.story_layout_popover.is_shown().unwrap_or(false) {
            if self.story_layout_popover_state.previewed_layout.is_some()
                || self.story_layout_popover_state.target_block_id.is_some()
            {
                self.hide_story_layout_popover(true);
            }
            return Ok(());
        }
        let Some((_, current_layout)) = self.selected_photo_group_layout() else {
            self.hide_story_layout_popover(true);
            return Ok(());
        };
        let size = self.story_layout_pop_canvas.size()?;
        if size.width < 10.0 || size.height < 10.0 {
            return Ok(());
        }
        let mut ctx = self.story_layout_pop_canvas.context()?;
        paint_story_layout_popover(
            &mut ctx,
            size,
            current_layout,
            &mut self.story_layout_popover_state,
            self.palette,
        )?;
        Ok(())
    }

    fn sync_stories_chrome(&mut self) -> Result<()> {
        let in_stories = self.directory_view_mode == DirectoryViewMode::Stories;
        let in_studio = in_stories && self.story_studio.is_some();
        let in_index = in_stories && !in_studio;

        self.stories_new_btn.set_visible(in_index)?;
        self.stories_draft_btn.set_visible(in_index)?;
        self.stories_draft_btn.set_enabled(
            !self.stories_index.build_in_progress && self.story_draft_cancel.is_none(),
        )?;
        self.stories_open_btn.set_visible(in_index)?;
        self.stories_open_btn
            .set_enabled(self.stories_index.selected_story_id.is_some())?;
        self.stories_delete_btn.set_visible(in_index)?;
        self.stories_delete_btn
            .set_enabled(self.stories_index.selected_story_id.is_some())?;
        self.stories_site_settings_btn.set_visible(in_index)?;
        self.stories_build_btn.set_visible(in_stories)?;
        self.stories_build_btn.set_enabled(
            self.stories_index.build_in_progress || self.story_draft_cancel.is_none(),
        )?;
        self.stories_build_btn
            .set_text(if self.stories_index.build_in_progress {
                if in_studio {
                    "Cancel Export"
                } else {
                    "Cancel Build"
                }
            } else if in_studio {
                "Export HTML…"
            } else {
                "Build Site"
            })?;
        let in_import = self.directory_view_mode == DirectoryViewMode::Import;
        let import_progress_active = in_import && self.import_state.importing;
        let story_busy = self.stories_index.build_in_progress || self.story_draft_cancel.is_some();
        self.story_progress
            .set_visible(story_busy && !import_progress_active)?;

        self.story_back_btn.set_visible(in_studio)?;
        self.story_meta_btn.set_visible(in_studio)?;
        self.story_view_combo.set_visible(in_studio)?;
        self.story_theme_combo.set_visible(in_studio)?;
        self.story_viewport_btn.set_visible(in_studio)?;
        self.story_browser_btn.set_visible(in_studio)?;
        self.story_raw_export_btn.set_visible(in_studio)?;

        let show_editor = in_studio
            && self
                .story_studio
                .as_ref()
                .is_some_and(|s| s.view_mode != StudioViewMode::Preview);
        let show_preview = in_studio
            && self
                .story_studio
                .as_ref()
                .is_some_and(|s| s.view_mode != StudioViewMode::Edit);

        if let Some(studio) = &self.story_studio {
            let vm_idx = match studio.view_mode {
                StudioViewMode::Edit => 0,
                StudioViewMode::Split => 1,
                StudioViewMode::Preview => 2,
            };
            let _ = self.story_view_combo.set_selection(vm_idx);
            let th_idx = match studio.story.theme {
                None => 0,
                Some(StoryTheme::Dark) => 1,
                Some(StoryTheme::Light) => 2,
            };
            let _ = self.story_theme_combo.set_selection(th_idx);
            self.story_viewport_btn
                .set_checked(studio.viewport == PreviewViewport::Mobile)?;
            self.story_viewport_btn.set_text(studio.viewport.label())?;
        }

        self.story_add_heading_btn.set_visible(show_editor)?;
        self.story_add_text_btn.set_visible(show_editor)?;
        self.story_add_photos_btn.set_visible(show_editor)?;
        self.story_add_map_btn.set_visible(show_editor)?;
        self.story_add_video_btn.set_visible(show_editor)?;
        self.story_block_up_btn.set_visible(show_editor)?;
        self.story_block_down_btn.set_visible(show_editor)?;
        self.story_block_delete_btn.set_visible(show_editor)?;

        let selected_block = self.story_studio.as_ref().and_then(|s| s.selected_block());
        let is_photo_group = matches!(selected_block, Some(StoryBlock::PhotoGroup { .. }));
        let is_map = matches!(selected_block, Some(StoryBlock::Map { .. }));
        let is_road_map = matches!(
            selected_block,
            Some(StoryBlock::Map {
                mode: stories::MapMode::RoadRoute { .. },
                ..
            })
        );
        let is_area_map = matches!(
            selected_block,
            Some(StoryBlock::Map {
                mode: stories::MapMode::AreaPins { .. },
                ..
            })
        );
        let is_video = matches!(selected_block, Some(StoryBlock::Video { .. }));
        let is_local_video = matches!(
            selected_block,
            Some(StoryBlock::Video {
                source: stories::VideoSource::Local { .. },
                ..
            })
        );
        let has_text_editor = matches!(
            selected_block,
            Some(
                StoryBlock::Heading { .. }
                    | StoryBlock::Text { .. }
                    | StoryBlock::Map {
                        mode: stories::MapMode::RoadRoute { .. }
                            | stories::MapMode::AreaPins { .. },
                        ..
                    }
                    | StoryBlock::Video {
                        source: stories::VideoSource::External { .. },
                        ..
                    }
            )
        );
        let map_idle = self.story_map_job_cancel.is_none();
        let video_idle = self.story_video_job_cancel.is_none();
        let can_balance_group = matches!(
            selected_block,
            Some(StoryBlock::PhotoGroup {
                layout: stories::PhotoGroupLayout::Justified,
                items,
                ..
            }) if items.len() > 2
        );
        self.story_group_layout_btn
            .set_visible(show_editor && is_photo_group)?;
        if !(show_editor && is_photo_group) {
            self.hide_story_layout_popover(true);
        }
        self.story_group_balance_btn
            .set_visible(show_editor && is_photo_group)?;
        self.story_group_balance_btn
            .set_enabled(can_balance_group)?;
        self.story_map_profile_combo
            .set_visible(show_editor && is_road_map)?;
        self.story_map_profile_combo.set_enabled(map_idle)?;
        self.story_map_compute_btn
            .set_visible(show_editor && (is_road_map || is_area_map))?;
        self.story_map_compute_btn.set_enabled(map_idle)?;
        self.story_map_gpx_btn.set_visible(show_editor && is_map)?;
        self.story_map_gpx_btn.set_enabled(map_idle)?;
        self.story_map_seed_btn
            .set_visible(show_editor && (is_road_map || is_area_map))?;
        self.story_map_seed_btn.set_enabled(map_idle)?;
        self.story_map_area_btn.set_visible(show_editor && is_map)?;
        self.story_map_area_btn.set_enabled(map_idle)?;
        self.story_video_local_btn
            .set_visible(show_editor && is_video)?;
        self.story_video_local_btn.set_enabled(video_idle)?;
        self.story_video_external_btn
            .set_visible(show_editor && is_local_video)?;
        self.story_video_external_btn.set_enabled(video_idle)?;
        self.story_video_transcode_check
            .set_visible(show_editor && is_local_video)?;
        self.story_video_transcode_check
            .set_enabled(self.ffmpeg_available && video_idle)?;
        self.story_video_transcode_check
            .set_text(if self.ffmpeg_available {
                "Transcode 1080p"
            } else {
                "Transcode 1080p (no ffmpeg)"
            })?;
        self.story_block_textbox
            .set_visible(show_editor && has_text_editor)?;
        self.story_block_apply_btn
            .set_visible(show_editor && has_text_editor)?;
        self.story_webview.set_visible(show_preview)?;
        self.workspace_canvas
            .set_visible(!(in_studio && !show_editor))?;

        // Multi-directory Story Picker Drawer replaces album_tree in `splitter.first()`.
        self.story_picker_heading.set_visible(in_studio)?;
        self.story_picker_source_combo.set_visible(in_studio)?;
        self.story_picker_pin_btn.set_visible(in_studio)?;
        self.story_picker_unpin_btn.set_visible(in_studio)?;
        self.story_picker_sel_combo.set_visible(in_studio)?;
        self.story_picker_unused_check.set_visible(in_studio)?;
        self.story_picker_add_btn.set_visible(in_studio)?;
        self.story_picker_cover_btn.set_visible(in_studio)?;
        self.story_picker_canvas.set_visible(in_studio)?;
        if let Some(studio) = &self.story_studio {
            self.story_picker_unused_check
                .set_checked(studio.picker_unused_only)?;
            let is_pinned = self
                .story_picker
                .active_dir
                .as_ref()
                .is_some_and(|dir| studio.story.sources.iter().any(|s| &s.directory == dir));
            self.story_picker_unpin_btn.set_enabled(is_pinned)?;
            let sel_count = self.story_picker.selected_paths.len();
            self.story_picker_add_btn.set_enabled(sel_count > 0)?;
            self.story_picker_add_btn.set_text(if sel_count > 0 {
                format!("+ Add ({sel_count})")
            } else {
                "+ Add".to_owned()
            })?;
            self.story_picker_cover_btn.set_enabled(sel_count == 1)?;
        }
        let in_import = self.directory_view_mode == DirectoryViewMode::Import;
        self.album_tree.set_visible(!in_import && !in_studio)?;
        self.tree_filter_edit
            .set_visible(!in_import && !in_studio)?;
        self.tree_scroll_to_btn
            .set_visible(!in_import && !in_studio)?;
        self.tree_collapse_all_btn
            .set_visible(!in_import && !in_studio)?;
        self.tree_import_btn.set_visible(!in_import && !in_studio)?;

        if in_stories {
            self.develop_inspector_canvas.set_visible(false)?;
        } else if !in_import {
            self.develop_inspector_canvas
                .set_visible(self.show_develop_inspector)?;
        }
        Ok(())
    }

    fn paint_workspace_canvas(&mut self, sender: &ComponentSender<Self>) -> Result<()> {
        let size = self.workspace_canvas.size()?;
        self.grid_last_viewport = size;

        if self.is_grid_dir_view() {
            let images = self.visible_grid_images();
            let selection = match &self.main_view {
                MainView::Dir(_, sel) => sel.clone(),
                MainView::Image(_) => ImageSelection::default(),
            };
            let active_members = self.active_selection_members();
            let has_subfolders = self.recursive_images.is_none()
                && matches!(
                    self.selection_mode,
                    GridSelectionMode::Default | GridSelectionMode::Editor { .. }
                )
                && self.person_filter.is_none()
                && self.selected_dir_has_subfolders();
            let empty_message = if self.model.loaded(self.selected).is_none() {
                "Scanning folder…"
            } else if matches!(self.selection_mode, GridSelectionMode::Viewer { .. }) {
                "No photos in this selection."
            } else if self.person_filter.is_some() {
                "No photos for this person in this folder."
            } else if has_subfolders {
                "No images directly in this directory"
            } else {
                "No photos in this folder."
            };
            let empty_action_label =
                has_subfolders.then_some("Show images from all subdirectories");

            let hold_preview_data = if images.is_empty() {
                None
            } else {
                self.active_grid_hold_preview().map(|press| {
                    let display_path = thumbnail_display_path_for(
                        &press.path,
                        self.developed,
                        self.recipes.as_ref(),
                        &self.companions,
                    );
                    let identity = render_identity_for_path(
                        &display_path,
                        self.developed,
                        self.recipes.as_ref(),
                    );
                    let preview_variant =
                        quick_preview_variant(size.width, size.height, self.scale_factor);
                    let is_selected_member = active_members.contains(&press.path);
                    (
                        press.path.clone(),
                        display_path,
                        identity,
                        preview_variant,
                        is_selected_member,
                    )
                })
            };

            let mut params = GridPaintContext {
                images: &images,
                selection: &selection,
                hovered_index: self.hovered_tile_index,
                scroll_y: self.grid_scroll_y,
                thumbnail_width: DEFAULT_THUMBNAIL_WIDTH,
                developed: self.developed,
                recipes: self.recipes.as_ref(),
                companions: &self.companions,
                capture_times: &self.capture_times,
                selection_mode: &self.selection_mode,
                active_selection_members: &active_members,
                thumbnails: &self.thumbnails,
                image_cache: &mut self.canvas_image_cache,
                palette: self.palette,
                empty_message,
                empty_action_label,
                empty_action_rect: None,
                hover_tooltip: if hold_preview_data.is_some() {
                    None
                } else {
                    self.active_grid_tooltip
                        .as_ref()
                        .map(|(rect, lines)| (*rect, lines.as_slice()))
                },
                hold_preview: hold_preview_data.as_ref().map(
                    |(path, display_path, identity, preview_variant, is_selected_member)| {
                        GridHoldPreview {
                            path: path.as_path(),
                            display_path: display_path.as_path(),
                            identity: *identity,
                            preview_variant: *preview_variant,
                            previews: &self.previews,
                            is_selected_member: *is_selected_member,
                        }
                    },
                ),
            };

            let (metrics, visible_rows, device_lost) = {
                let mut ctx = self.workspace_canvas.context()?;
                paint_thumbnail_grid(&mut ctx, size, &mut params)?
            };
            self.grid_empty_action_rect = params.empty_action_rect;
            if device_lost {
                self.canvas_image_cache.clear();
                sender.post(AppMessage::Redraw);
            }
            self.grid_last_metrics = Some(metrics);
            self.sync_grid_scrollbar(metrics, size.height)?;
            self.sync_grid_demand(visible_rows, metrics);
            if let Some((path, _, _, _, _)) = hold_preview_data {
                self.sync_quick_preview_demand(&path, size);
            }
            return Ok(());
        }

        if self.directory_view_mode == DirectoryViewMode::Grid
            && let MainView::Image(state) = &self.main_view
        {
            self.grid_scrollbar.set_visible(false)?;
            let state_snapshot = state.clone();
            let identity = render_identity_for_path(
                &state_snapshot.path,
                self.developed,
                self.recipes.as_ref(),
            );
            let preview = self.previews.state_for_variant(
                &state_snapshot.path,
                identity,
                RenderVariant::Full,
            );
            let mut params = ViewerPaintParams {
                state: &state_snapshot,
                preview: &preview,
                image_cache: &mut self.canvas_image_cache,
                palette: self.palette,
                show_faces: self.show_face_overlays,
                faces: &self.viewer_faces,
                draw_face_rect: self.viewer_draw_face_rect,
                scale_factor: self.scale_factor,
            };
            let (rendered_rect, device_lost) = {
                let mut ctx = self.workspace_canvas.context()?;
                paint_image_viewer(&mut ctx, size, &mut params)?
            };
            self.viewer_rendered_rect = rendered_rect;
            if device_lost {
                self.canvas_image_cache.clear();
                sender.post(AppMessage::Redraw);
            }
            self.sync_viewer_demand(&state_snapshot.path);
            return Ok(());
        }

        if self.directory_view_mode == DirectoryViewMode::Map {
            self.grid_scrollbar.set_visible(false)?;
            let device_lost = {
                let mut ctx = self.workspace_canvas.context()?;
                paint_map_view(
                    &mut ctx,
                    size,
                    &mut self.map_state,
                    &mut self.canvas_image_cache,
                    self.palette,
                    self.settings.online_map_permission,
                )?
            };
            if device_lost {
                self.canvas_image_cache.clear();
                sender.post(AppMessage::Redraw);
            }
            if self.map_state.rendered_image.is_none() && !self.map_state.loading {
                self.schedule_map_render();
            }
            return Ok(());
        }

        if self.directory_view_mode == DirectoryViewMode::People {
            self.grid_scrollbar.set_visible(false)?;
            let device_lost = {
                let mut ctx = self.workspace_canvas.context()?;
                paint_people_view(
                    &mut ctx,
                    size,
                    &mut self.people_state,
                    &self.thumbnails,
                    &mut self.canvas_image_cache,
                    self.palette,
                )?
            };
            if device_lost {
                self.canvas_image_cache.clear();
                sender.post(AppMessage::Redraw);
            }
            self.sync_people_face_demand();
            self.sync_people_accessibility();
            return Ok(());
        }

        if self.directory_view_mode == DirectoryViewMode::Stories {
            self.grid_scrollbar.set_visible(false)?;
            let thumb_variant = self.grid_thumbnail_variant();
            let developed = self.developed;
            let recipes_ref = self.recipes.as_ref();
            let companions_ref = &self.companions;
            if let Some(studio) = &self.story_studio {
                if studio.view_mode == StudioViewMode::Preview
                    || size.width <= 1.0
                    || size.height <= 1.0
                {
                    self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                    return Ok(());
                }
                let banner = self.stories_index.status_banner.as_deref();
                let (device_lost, visible_paths) = {
                    let mut ctx = self.workspace_canvas.context()?;
                    paint_story_editor_canvas(
                        &mut ctx,
                        size,
                        studio,
                        banner,
                        &mut self.stories_canvas,
                        &self.thumbnails,
                        &mut self.canvas_image_cache,
                        self.palette,
                        thumb_variant,
                        |p| {
                            let display = thumbnail_display_path_for(
                                p,
                                developed,
                                recipes_ref,
                                companions_ref,
                            );
                            let id = render_identity_for_path(&display, developed, recipes_ref);
                            (display, id)
                        },
                    )?
                };
                if device_lost {
                    self.canvas_image_cache.clear();
                    sender.post(AppMessage::Redraw);
                }
                self.sync_story_studio_thumbnail_demand(&visible_paths);
            } else {
                if size.width <= 1.0 || size.height <= 1.0 {
                    self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                    return Ok(());
                }
                let (device_lost, visible_covers) = {
                    let mut ctx = self.workspace_canvas.context()?;
                    paint_stories_index(
                        &mut ctx,
                        size,
                        &self.stories_index,
                        &mut self.stories_canvas,
                        &self.thumbnails,
                        &mut self.canvas_image_cache,
                        self.palette,
                        thumb_variant,
                        |p| {
                            let display = thumbnail_display_path_for(
                                p,
                                developed,
                                recipes_ref,
                                companions_ref,
                            );
                            let id = render_identity_for_path(&display, developed, recipes_ref);
                            (display, id)
                        },
                    )?
                };
                if device_lost {
                    self.canvas_image_cache.clear();
                    sender.post(AppMessage::Redraw);
                }
                self.sync_story_cover_demand(&visible_covers);
            }
            return Ok(());
        }

        if self.directory_view_mode == DirectoryViewMode::Import {
            self.sync_import_scrollbar(size)?;
            let device_lost = {
                let mut ctx = self.workspace_canvas.context()?;
                paint_import_canvas(
                    &mut ctx,
                    size,
                    &mut self.import_state,
                    &self.thumbnails,
                    &mut self.canvas_image_cache,
                    self.palette,
                )?
            };
            if device_lost {
                self.canvas_image_cache.clear();
                sender.post(AppMessage::Redraw);
            }
            self.sync_import_thumbnail_demand();
            return Ok(());
        }

        self.grid_scrollbar.set_visible(false)?;
        let mut ctx = self.workspace_canvas.context()?;
        ctx.clear(self.palette.photo_canvas_bg())?;
        Ok(())
    }

    #[cfg(feature = "screenshot-tour")]
    async fn capture_all_dialogs_to(&self, dir: &Path) -> Result<()> {
        use futures::StreamExt;
        use std::pin::pin;

        async fn grab_dlg<C: Component<Error = anyhow::Error>>(
            init: C::Init<'_>,
            out_path: &Path,
        ) -> Result<()> {
            let mut root = Root::<C>::init(init).await?;
            let mut stream = pin!(root.run());
            let mut timer = pin!(compio::time::sleep(Duration::from_millis(160)));
            while let futures::future::Either::Left((Some(_), _)) =
                futures::future::select(stream.next(), timer.as_mut()).await
            {}
            let ok = App::grab_active_dialog_png(out_path).unwrap_or(false);
            eprintln!(
                "[grab] {} -> {}",
                out_path.file_name().unwrap_or_default().to_string_lossy(),
                if ok { "ok" } else { "miss" }
            );
            Ok(())
        }

        let _ = std::fs::create_dir_all(dir);
        let root = self.settings.root.clone();
        let sample_album = {
            let candidate = root.join("Empty Album");
            if candidate.is_dir() {
                candidate
            } else {
                root.clone()
            }
        };
        let sources: Vec<(PathBuf, Option<SystemTime>)> = self
            .visible_grid_images()
            .into_iter()
            .take(4)
            .map(|p| (p, None))
            .collect();

        grab_dlg::<ExportDialog>(
            ExportDialogInit {
                owner: self.window.as_window(),
                sources,
                scope_label: "4 selected photos".to_owned(),
                settings: self.settings.export.clone(),
            },
            &dir.join("dialog-export.png"),
        )
        .await?;

        grab_dlg::<SettingsDialog>(
            SettingsDialogInit {
                owner: self.window.as_window(),
                settings: self.settings.clone(),
                initial_category: Some("library"),
                notice: None,
            },
            &dir.join("dialog-settings.png"),
        )
        .await?;

        grab_dlg::<SettingsDialog>(
            SettingsDialogInit {
                owner: self.window.as_window(),
                settings: self.settings.clone(),
                initial_category: Some("performance"),
                notice: None,
            },
            &dir.join("dialog-settings-performance.png"),
        )
        .await?;

        grab_dlg::<SettingsDialog>(
            SettingsDialogInit {
                owner: self.window.as_window(),
                settings: self.settings.clone(),
                initial_category: Some("faces"),
                notice: None,
            },
            &dir.join("dialog-settings-faces.png"),
        )
        .await?;

        grab_dlg::<CacheStatsDialog>(
            CacheStatsInit {
                owner: self.window.as_window(),
                cache_root: self.settings.cache_root.clone(),
                map_cache_capacity: self.settings.map_cache_bytes,
                renderer: self.render_pipeline.clone(),
            },
            &dir.join("dialog-cache-statistics.png"),
        )
        .await?;

        grab_dlg::<LightroomImportDialog>(
            LightroomDialogInit {
                owner: self.window.as_window(),
                library_root: root.clone(),
            },
            &dir.join("dialog-lightroom-import.png"),
        )
        .await?;

        grab_dlg::<SelectionCrudDialog>(
            SelectionCrudInit {
                owner: self.window.as_window(),
                mode: SelectionCrudMode::Create {
                    suggested_name: "Favorites".to_owned(),
                },
                existing: Vec::new(),
            },
            &dir.join("dialog-selection-create.png"),
        )
        .await?;

        grab_dlg::<AlbumMoveConfirmDialog>(
            AlbumMoveConfirmInit {
                owner: self.window.as_window(),
                title: "Move Album".to_owned(),
                body: "Move “Empty Album” into “Imported”?".to_owned(),
                confirm_label: "Move".to_owned(),
                show_cancel: true,
            },
            &dir.join("dialog-album-move-confirm.png"),
        )
        .await?;

        grab_dlg::<AlbumMovePickerDialog>(
            AlbumMovePickerInit {
                owner: self.window.as_window(),
                root: root.clone(),
                album: sample_album.clone(),
            },
            &dir.join("dialog-album-move-picker.png"),
        )
        .await?;

        grab_dlg::<AlbumRenameDialog>(
            AlbumRenameInit {
                owner: self.window.as_window(),
                root: root.clone(),
                album: sample_album,
            },
            &dir.join("dialog-album-rename.png"),
        )
        .await?;

        grab_dlg::<PeopleNameDialog>(
            PeopleNameInit {
                owner: self.window.as_window(),
                mode: PeopleNameMode::Rename {
                    current_name: "Alice".to_owned(),
                },
            },
            &dir.join("people-rename-dialog.png"),
        )
        .await?;

        grab_dlg::<PeopleTargetDialog>(
            PeopleTargetInit {
                owner: self.window.as_window(),
                library_root: root.clone(),
                mode: PeopleTargetMode::Merge {
                    source_person_id: 1,
                    source_name: "Alice".to_owned(),
                },
                people: vec![
                    catalog_people::PersonSummary {
                        id: 2,
                        name: "Bob".to_owned(),
                        confirmed_faces: 4,
                        suggested_faces: 1,
                        representative_face_id: None,
                        representative: None,
                    },
                    catalog_people::PersonSummary {
                        id: 3,
                        name: "Carol".to_owned(),
                        confirmed_faces: 2,
                        suggested_faces: 0,
                        representative_face_id: None,
                        representative: None,
                    },
                ],
            },
            &dir.join("people-merge-dialog.png"),
        )
        .await?;

        grab_dlg::<ImportDestinationDialog>(
            ImportDestInit {
                owner: self.window.as_window(),
                library_root: root.clone(),
                current: root.clone(),
            },
            &dir.join("import-destination-picker.png"),
        )
        .await?;

        grab_dlg::<ImportReportDialog>(
            ImportReportInit {
                owner: self.window.as_window(),
                report: ImportReport {
                    copied_files: 4,
                    copied_bytes: 16 * 1024 * 1024,
                    renamed_files: 0,
                    directories: vec![root],
                    failed: Vec::new(),
                },
                cancelled: false,
            },
            &dir.join("import-report.png"),
        )
        .await?;

        grab_dlg::<OnlineMapConsentDialog>(
            OnlineMapConsentInit {
                owner: self.window.as_window(),
            },
            &dir.join("map-permission-overlay.png"),
        )
        .await?;

        grab_dlg::<SiteSettingsDialog>(
            SiteSettingsDialogInit {
                owner: self.window.as_window(),
                config: self.stories_index.site_config.clone(),
            },
            &dir.join("dialog-story-site-settings.png"),
        )
        .await?;

        grab_dlg::<StoryMetaDialog>(
            StoryMetaDialogInit {
                owner: self.window.as_window(),
                story: stories::Story::new_draft("Alpine Passes"),
                taken_slugs: vec!["existing-story".to_owned()],
            },
            &dir.join("dialog-story-meta.png"),
        )
        .await?;

        grab_dlg::<StoryRawExportDialog>(
            StoryRawExportDialogInit {
                owner: self.window.as_window(),
                story_title: "Alpine Passes".to_owned(),
                default_dir: None,
            },
            &dir.join("dialog-story-raw-export.png"),
        )
        .await?;

        grab_dlg::<StoryDraftDialog>(
            StoryDraftDialogInit {
                owner: self.window.as_window(),
                default_title: "Alpine Passes".to_owned(),
                photo_count: Some(24),
            },
            &dir.join("dialog-story-draft.png"),
        )
        .await?;

        grab_dlg::<StoryPickDialog>(
            StoryPickDialogInit {
                owner: self.window.as_window(),
                stories: vec![
                    (1, "Alpine Passes".to_owned()),
                    (2, "Coastal Drive".to_owned()),
                ],
                photo_count: 4,
            },
            &dir.join("dialog-story-pick.png"),
        )
        .await?;

        Ok(())
    }
}

impl Component for AppWindow {
    type Error = anyhow::Error;
    type Event = AppEvent;
    type Init<'a> = Config;
    type Message = AppMessage;

    async fn init(config: Self::Init<'_>, sender: &ComponentSender<Self>) -> Result<Self> {
        let settings = config.settings;
        let settings_path = config.settings_path;
        rekesz::scheduler::configure_shared_compute_pool(settings.job_parallelism.max(1));
        let broker = ResourceBroker::for_parallelism(
            settings.job_parallelism.max(1),
            settings.raw_parallelism.max(1),
        );
        let directory_scanner = DirectoryScanner::new(broker.clone());
        let metadata_parallelism = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(2)
            .max(settings.job_parallelism);
        let metadata_loader = MetadataLoader::new(
            settings.cache_root.clone(),
            metadata_parallelism,
            broker.clone(),
        );
        let render_pipeline = PreviewRenderer::with_broker_and_disk_cache_limit(
            settings.cache_root.clone(),
            broker.clone(),
            settings.image_cache_size.clamp(4, 32),
            settings.render_cache_bytes,
        );
        let pipeline_for_scheduler = render_pipeline.clone();
        let pipeline_for_probe = render_pipeline.clone();
        let scheduler = RenderScheduler::new_with_promotion_and_probe(
            settings.job_parallelism.max(1),
            broker.clone(),
            Arc::new(move |job, priority, promotion, cancelled| {
                pipeline_for_scheduler.render_with_recipe_promotable(
                    rekesz::rendering::pipeline::RenderInvocation {
                        path: job.path.clone(),
                        variant: job.variant,
                        render_identity: job.render_identity,
                        recipe: job.recipe.as_deref(),
                        priority: TaskPriority::from(priority.class),
                        durable_cache_write: true,
                    },
                    Some(promotion),
                    cancelled,
                )
            }),
            Arc::new(move |job| {
                pipeline_for_probe.has_disk_cache(&job.path, job.variant, job.render_identity)
            }),
        );
        let maintenance_admission = MaintenanceAdmission::new();
        let previews = PreviewCache::new(settings.image_cache_size.max(1));
        let raw_previews = PreviewCache::new(settings.image_cache_size.max(1));
        let thumbnails = PreviewCache::new(settings.image_cache_size.saturating_mul(16).max(64));

        let root_path = settings.root.clone();
        let model = DirectoryModel::new(root_path.clone());
        let root_node = model.root();
        let expanded = HashSet::from([root_node]);
        let palette = ThemePalette::current();

        init! {
            window: Window = (()) => {
                text: "Rekesz",
                size: Size::new(1100.0, 720.0),
                loc: {
                    let monitors = Monitor::all().unwrap_or_default();
                    if let Some(monitor) = monitors.first() {
                        let region = monitor.client_scaled();
                        let win_size = Size::new(1100.0, 720.0);
                        region.origin + region.size / 2.0 - win_size / 2.0
                    } else {
                        Point::zero()
                    }
                },
            },
            menu_bar: RekeszMenuBar = (window.as_window()),

            // Left-pane tree toolbar (above album_tree in the 32px top row)
            tree_filter_edit: Edit = (&window) => {
                text: "",
                hint: "Filter…",
                visible: true,
            },
            tree_scroll_to_btn: Button = (&window) => {
                text: "",
                visible: true,
            },
            tree_collapse_all_btn: Button = (&window) => {
                text: "",
                visible: true,
            },
            tree_import_btn: Button = (&window) => {
                text: "",
                visible: true,
            },

            // Full-width top header controls (horizontally aligned with the right pane)
            viewer_back_btn: Button = (&window) => {
                text: "← Back",
                visible: false,
            },
            viewer_faces_btn: ToggleButton = (&window) => {
                text: "Faces (F)",
                checked: false,
                visible: false,
            },
            viewer_zoom_btn: Button = (&window) => {
                text: "Zoom 1:1",
                visible: false,
            },
            breadcrumbs_label: Label = (&window) => {
                text: path_display_name(&root_path),
            },
            count_label: Label = (&window) => {
                text: "0 photos",
            },
            sel_count_label: Label = (&window) => {
                text: "",
                visible: false,
            },
            mode_grid: ToggleButton = (&window) => {
                text: "Grid",
                checked: true,
            },
            mode_map: ToggleButton = (&window) => {
                text: "Map",
                checked: false,
            },
            mode_people: ToggleButton = (&window) => {
                text: "People",
                checked: false,
            },
            mode_stories: ToggleButton = (&window) => {
                text: "Stories",
                checked: false,
            },
            mode_switcher: RadioGroup<ToggleButton> = ([mode_grid, mode_map, mode_people, mode_stories]),
            sel_new_btn: Button = (&window) => {
                text: "+",
                visible: true,
            },
            sel_quick_btn: Button = (&window) => {
                text: "Quick +",
                visible: true,
            },
            developed_btn: ToggleButton = (&window) => {
                text: "Developed",
                checked: true,
            },

            splitter: Splitter = ((&window, Orient::Horizontal)),
            album_tree: TreeView = (splitter.first()),
            import_back_btn: Button = (splitter.first()) => {
                text: "← Back to library",
                visible: false,
            },
            import_sources_heading: Label = (splitter.first()) => {
                text: "Sources",
                visible: false,
            },
            import_refresh_btn: Button = (splitter.first()) => {
                text: "Refresh",
                visible: false,
            },
            import_sources_list: ListBox = (splitter.first()) => {
                visible: false,
            },
            import_browse_btn: Button = (splitter.first()) => {
                text: "Browse for Folder…",
                visible: false,
            },

            // Right-pane Grid-only banner + Selections bar + Canvas + ScrollBar
            grid_banner_label: Label = (splitter.second()) => {
                text: "",
                visible: false,
            },
            grid_banner_capture_order_btn: Button = (splitter.second()) => {
                text: "Order by capture time",
                visible: false,
            },
            grid_banner_action_btn: Button = (splitter.second()) => {
                text: "",
                visible: false,
            },
            sel_all_btn: ToggleButton = (splitter.second()) => {
                text: "All",
                checked: true,
                visible: true,
            },
            sel_chip_0: ToggleButton = (splitter.second()) => {
                text: "",
                checked: false,
                visible: false,
            },
            sel_chip_1: ToggleButton = (splitter.second()) => {
                text: "",
                checked: false,
                visible: false,
            },
            sel_chip_2: ToggleButton = (splitter.second()) => {
                text: "",
                checked: false,
                visible: false,
            },
            sel_more_btn: Button = (splitter.second()) => {
                text: "Manage ▾",
                visible: false,
            },
            sel_edit_btn: ToggleButton = (splitter.second()) => {
                text: "Edit",
                checked: false,
                visible: false,
            },
            people_back_btn: Button = (splitter.second()) => {
                text: "← Overview",
                visible: false,
            },
            people_search_edit: Edit = (splitter.second()) => {
                text: "",
                hint: "Search people…",
                visible: false,
            },
            people_sort_combo: ComboBox = (splitter.second()) => {
                visible: false,
            },
            people_whole_lib_check: CheckBox = (splitter.second()) => {
                text: "Whole library",
                checked: true,
                visible: false,
            },
            people_triage_btn: Button = (splitter.second()) => {
                text: "Triage",
                visible: false,
            },
            people_rename_btn: Button = (splitter.second()) => {
                text: "Rename…",
                visible: false,
            },
            people_merge_btn: Button = (splitter.second()) => {
                text: "Merge…",
                visible: false,
            },
            people_delete_btn: Button = (splitter.second()) => {
                text: "Delete",
                visible: false,
            },
            import_source_title: Label = (splitter.second()) => {
                text: "Select a source",
                visible: false,
            },
            import_sel_all_btn: Button = (splitter.second()) => {
                text: "Select all",
                visible: false,
            },
            import_sel_new_btn: Button = (splitter.second()) => {
                text: "Select new",
                visible: false,
            },
            import_sel_none_btn: Button = (splitter.second()) => {
                text: "None",
                visible: false,
            },
            import_dest_heading: Label = (splitter.second()) => {
                text: "Destination folder",
                visible: false,
            },
            import_dest_status: Label = (splitter.second()) => {
                text: "No destination picked",
                visible: false,
            },
            import_dest_btn: Button = (splitter.second()) => {
                text: "Choose folder…",
                visible: false,
            },
            import_layout_heading: Label = (splitter.second()) => {
                text: "Folder layout",
                visible: false,
            },
            import_preset_combo: ComboBox = (splitter.second()) => {
                visible: false,
            },
            import_dups_check: CheckBox = (splitter.second()) => {
                text: "Import duplicates",
                checked: settings.import_include_duplicates,
                visible: false,
            },
            import_index_label: Label = (splitter.second()) => {
                text: "Library index: 0 files",
                visible: false,
            },
            import_ready_label: Label = (splitter.second()) => {
                text: "Pick a destination folder to import",
                word_wrap: true,
                visible: false,
            },
            import_run_btn: Button = (splitter.second()) => {
                text: "Import 0 photos",
                visible: false,
            },
            import_progress: Progress = (splitter.second()) => {
                minimum: 0,
                maximum: 100,
                pos: 0,
                visible: false,
            },
            scan_status_label: Label = (splitter.second()) => {
                text: "Ready · 300 dpi · Color",
                word_wrap: true,
                visible: false,
            },
            scan_region_label: Label = (splitter.second()) => {
                text: "region 176×249 mm",
                visible: false,
            },
            scan_full_btn: Button = (splitter.second()) => {
                text: "Full area",
                visible: false,
            },
            scan_dpi_combo: ComboBox = (splitter.second()) => {
                visible: false,
            },
            scan_color_combo: ComboBox = (splitter.second()) => {
                visible: false,
            },
            scan_preview_btn: Button = (splitter.second()) => {
                text: "Preview",
                visible: false,
            },
            scan_run_btn: Button = (splitter.second()) => {
                text: "Scan",
                visible: false,
            },
            scan_batch_label: Label = (splitter.second()) => {
                text: "Batch: 0 scans",
                visible: false,
            },
            stories_new_btn: Button = (splitter.second()) => {
                text: "+ New Story",
                visible: false,
            },
            stories_draft_btn: Button = (splitter.second()) => {
                text: "Auto-Draft…",
                visible: false,
            },
            stories_open_btn: Button = (splitter.second()) => {
                text: "Open",
                visible: false,
            },
            stories_delete_btn: Button = (splitter.second()) => {
                text: "Delete",
                visible: false,
            },
            stories_site_settings_btn: Button = (splitter.second()) => {
                text: "Site Settings…",
                visible: false,
            },
            stories_build_btn: Button = (splitter.second()) => {
                text: "Build Site",
                visible: false,
            },
            story_progress: Progress = (splitter.second()) => {
                minimum: 0,
                maximum: 100,
                pos: 0,
                visible: false,
            },
            story_picker_heading: Label = (splitter.first()) => {
                text: "Story Picker",
                visible: false,
            },
            story_picker_source_combo: ComboBox = (splitter.first()) => {
                visible: false,
            },
            story_picker_pin_btn: Button = (splitter.first()) => {
                text: "+ Pin…",
                visible: false,
            },
            story_picker_unpin_btn: Button = (splitter.first()) => {
                text: "Unpin",
                visible: false,
            },
            story_picker_sel_combo: ComboBox = (splitter.first()) => {
                visible: false,
            },
            story_picker_unused_check: CheckBox = (splitter.first()) => {
                text: "Unused only",
                checked: false,
                visible: false,
            },
            story_picker_add_btn: Button = (splitter.first()) => {
                text: "+ Add",
                visible: false,
            },
            story_picker_cover_btn: Button = (splitter.first()) => {
                text: "Set Cover",
                visible: false,
            },
            story_back_btn: Button = (splitter.second()) => {
                text: "← Stories",
                visible: false,
            },
            story_meta_btn: Button = (splitter.second()) => {
                text: "Details…",
                visible: false,
            },
            story_view_combo: ComboBox = (splitter.second()) => {
                visible: false,
            },
            story_theme_combo: ComboBox = (splitter.second()) => {
                visible: false,
            },
            story_viewport_btn: ToggleButton = (splitter.second()) => {
                text: "Desktop",
                checked: false,
                visible: false,
            },
            story_browser_btn: Button = (splitter.second()) => {
                text: "Browser",
                visible: false,
            },
            story_raw_export_btn: Button = (splitter.second()) => {
                text: "Raw Export…",
                visible: false,
            },
            story_add_heading_btn: Button = (splitter.second()) => {
                text: "+ H2",
                visible: false,
            },
            story_add_text_btn: Button = (splitter.second()) => {
                text: "+ Text",
                visible: false,
            },
            story_add_photos_btn: Button = (splitter.second()) => {
                text: "+ Photos",
                visible: false,
            },
            story_add_map_btn: Button = (splitter.second()) => {
                text: "+ Map",
                visible: false,
            },
            story_add_video_btn: Button = (splitter.second()) => {
                text: "+ Video",
                visible: false,
            },
            story_block_up_btn: Button = (splitter.second()) => {
                text: "↑",
                visible: false,
            },
            story_block_down_btn: Button = (splitter.second()) => {
                text: "↓",
                visible: false,
            },
            story_block_delete_btn: Button = (splitter.second()) => {
                text: "Delete",
                visible: false,
            },
            story_group_layout_btn: Button = (splitter.second()) => {
                text: "Layout: Justified ▾",
                visible: false,
            },
            story_group_balance_btn: Button = (splitter.second()) => {
                text: "Balance Grid",
                visible: false,
            },
            story_map_profile_combo: ComboBox = (splitter.second()) => {
                visible: false,
            },
            story_map_compute_btn: Button = (splitter.second()) => {
                text: "Compute Route",
                visible: false,
            },
            story_map_gpx_btn: Button = (splitter.second()) => {
                text: "GPX…",
                visible: false,
            },
            story_map_seed_btn: Button = (splitter.second()) => {
                text: "Seed GPS",
                visible: false,
            },
            story_map_area_btn: Button = (splitter.second()) => {
                text: "Area / Pins",
                visible: false,
            },
            story_video_local_btn: Button = (splitter.second()) => {
                text: "Local Video…",
                visible: false,
            },
            story_video_external_btn: Button = (splitter.second()) => {
                text: "Use Embed URL",
                visible: false,
            },
            story_video_transcode_check: CheckBox = (splitter.second()) => {
                text: "Transcode 1080p",
                visible: false,
            },
            story_block_textbox: TextBox = (splitter.second()) => {
                visible: false,
            },
            story_block_apply_btn: Button = (splitter.second()) => {
                text: "Apply",
                visible: false,
            },
            story_webview: WebView = (splitter.second()) => {
                visible: false,
            },
            workspace_canvas: Canvas = (splitter.second()),
            grid_scrollbar: ScrollBar = (splitter.second()) => {
                orient: Orient::Vertical,
                visible: false,
            },
            develop_inspector_canvas: Canvas = (splitter.second()) => {
                visible: false,
            },

            // Activity popup canvas created BEFORE its header controls so Qt
            // Z-order stacks the native header label and buttons cleanly on top.
            activity_canvas: Canvas = (&window) => {
                visible: false,
            },
            activity_title_label: Label = (&window) => {
                text: "Activity",
                visible: false,
            },
            activity_pause_btn: ToggleButton = (&window) => {
                text: "Pause",
                checked: false,
                visible: false,
            },
            activity_cancel_btn: Button = (&window) => {
                text: "Cancel Tasks",
                visible: false,
            },

            status_label: Label = (&window) => {
                text: "No background tasks",
            },
            job_queue_btn: ToggleButton = (&window) => {
                text: "Activity",
                checked: false,
            },

            tree_context_menu: PopupMenu = (()),
            ctx_copy_path: MenuItem = (&tree_context_menu) => {
                text: "Copy Absolute Path",
            },
            ctx_sep_1: SeparatorMenuItem = (&tree_context_menu),
            ctx_rename: MenuItem = (&tree_context_menu) => {
                text: "Rename…",
            },
            ctx_move_to: MenuItem = (&tree_context_menu) => {
                text: "Move to…",
            },
            ctx_toggle_hide: MenuItem = (&tree_context_menu) => {
                text: "Hide Folder",
            },
            ctx_sep_2: SeparatorMenuItem = (&tree_context_menu),
            ctx_ensure_thumbnails: MenuItem = (&tree_context_menu) => {
                text: "Ensure Thumbnails",
            },
            ctx_export: MenuItem = (&tree_context_menu) => {
                text: "Export…",
            },
            ctx_draft_story: MenuItem = (&tree_context_menu) => {
                text: "Create Story from Album…",
            },

            grid_context_menu: PopupMenu = (()),
            grid_ctx_open: MenuItem = (&grid_context_menu) => {
                text: "Open Photo",
            },
            grid_ctx_copy_path: MenuItem = (&grid_context_menu) => {
                text: "Copy Absolute Path",
            },
            grid_ctx_toggle_sel: MenuItem = (&grid_context_menu) => {
                text: "Toggle in Selection",
                enabled: false,
            },
            grid_ctx_sep: SeparatorMenuItem = (&grid_context_menu),
            grid_ctx_export: MenuItem = (&grid_context_menu) => {
                text: "Export…",
            },
            grid_ctx_add_to_story: MenuItem = (&grid_context_menu) => {
                text: "Add to Story…",
            },
            grid_ctx_draft_story: MenuItem = (&grid_context_menu) => {
                text: "Create Story from Selection…",
            },

            tooltip_popover: Popover = (window.as_window()),
            tooltip_label: Label = (&tooltip_popover) => {
                text: "",
                word_wrap: true,
            },

            sel_popover: Popover = (window.as_window()),
            sel_popover_list: ListBox = (&sel_popover),
            sel_popover_filter_btn: Button = (&sel_popover) => {
                text: "Filter",
            },
            sel_popover_edit_btn: Button = (&sel_popover) => {
                text: "Edit",
            },
            sel_popover_rename_btn: Button = (&sel_popover) => {
                text: "Rename…",
            },
            sel_popover_delete_btn: Button = (&sel_popover) => {
                text: "Delete…",
            },

            map_popover: Popover = (window.as_window()),
            map_pop_title: Label = (&map_popover) => {
                text: "",
            },
            map_pop_canvas: Canvas = (&map_popover),
            story_picker_canvas: Canvas = (splitter.first()) => {
                visible: false,
            },
            map_pop_prev_btn: Button = (&map_popover) => {
                text: "◀ Prev",
            },
            map_pop_next_btn: Button = (&map_popover) => {
                text: "Next ▶",
            },
            map_pop_close_btn: Button = (&map_popover) => {
                text: "×",
            },
            map_pop_zoom_btn: Button = (&map_popover) => {
                text: "Zoom",
            },

            story_layout_popover: Popover = (window.as_window()),
            story_layout_pop_canvas: Canvas = (&story_layout_popover),
        }

        let _ = map_pop_title.set_font(ui::canvas_font(12.5, FontWeight::SemiBold));
        let _ = map_pop_prev_btn.set_style(ButtonStyle::Tool);
        let _ = map_pop_next_btn.set_style(ButtonStyle::Tool);
        let _ = map_pop_close_btn.set_style(ButtonStyle::Tool);
        let _ = map_pop_zoom_btn.set_style(ButtonStyle::Tool);

        // Native toolbar & segmented control styling (compact 24px height, flat
        // auto-raise KDE Breeze QToolButton appearance on toolbars/status bar,
        // connected segmented control for Grid | Map | People).
        let _ = mode_switcher[0].set_style(ButtonStyle::SegmentLeft);
        let _ = mode_switcher[1].set_style(ButtonStyle::SegmentMiddle);
        let _ = mode_switcher[2].set_style(ButtonStyle::SegmentMiddle);
        let _ = mode_switcher[3].set_style(ButtonStyle::SegmentRight);
        for mode in StudioViewMode::ALL {
            let _ = story_view_combo.push(mode.label());
        }
        let _ = story_view_combo.set_selection(1);
        let _ = story_theme_combo.push("Site default");
        let _ = story_theme_combo.push("Dark");
        let _ = story_theme_combo.push("Light");
        let _ = story_theme_combo.set_selection(0);
        for profile in stories::RouteProfile::ALL {
            let _ = story_map_profile_combo.push(profile.label());
        }
        let _ = story_map_profile_combo.set_selection(0);
        let _ = stories_new_btn.set_style(ButtonStyle::Compact);
        let _ = stories_draft_btn.set_style(ButtonStyle::Tool);
        let _ = stories_open_btn.set_style(ButtonStyle::Tool);
        let _ = stories_delete_btn.set_style(ButtonStyle::Tool);
        let _ = stories_site_settings_btn.set_style(ButtonStyle::Tool);
        let _ = stories_build_btn.set_style(ButtonStyle::Compact);
        let _ = story_back_btn.set_style(ButtonStyle::Tool);
        let _ = story_meta_btn.set_style(ButtonStyle::Tool);
        let _ = story_viewport_btn.set_style(ButtonStyle::Compact);
        let _ = story_browser_btn.set_style(ButtonStyle::Tool);
        let _ = story_raw_export_btn.set_style(ButtonStyle::Tool);
        let _ = story_add_heading_btn.set_style(ButtonStyle::Tool);
        let _ = story_add_text_btn.set_style(ButtonStyle::Tool);
        let _ = story_add_photos_btn.set_style(ButtonStyle::Tool);
        let _ = story_add_map_btn.set_style(ButtonStyle::Tool);
        let _ = story_add_video_btn.set_style(ButtonStyle::Tool);
        let _ = story_block_up_btn.set_style(ButtonStyle::Tool);
        let _ = story_block_down_btn.set_style(ButtonStyle::Tool);
        let _ = story_block_delete_btn.set_style(ButtonStyle::Tool);
        let _ = story_group_layout_btn.set_style(ButtonStyle::Compact);
        let _ = story_group_balance_btn.set_style(ButtonStyle::Tool);
        let _ = story_block_apply_btn.set_style(ButtonStyle::Compact);
        let _ = story_picker_heading.set_trimming(TextTrimming::EndEllipsis);
        let _ = story_picker_heading.set_font(ui::canvas_font(12.0, FontWeight::SemiBold));
        let _ = story_picker_pin_btn.set_style(ButtonStyle::Tool);
        let _ = story_picker_unpin_btn.set_style(ButtonStyle::Tool);
        let _ = story_picker_add_btn.set_style(ButtonStyle::Compact);
        let _ = story_picker_cover_btn.set_style(ButtonStyle::Tool);
        let _ = story_map_compute_btn.set_style(ButtonStyle::Compact);
        let _ = story_map_gpx_btn.set_style(ButtonStyle::Tool);
        let _ = story_map_seed_btn.set_style(ButtonStyle::Tool);
        let _ = story_map_area_btn.set_style(ButtonStyle::Tool);
        let _ = story_video_local_btn.set_style(ButtonStyle::Compact);
        let _ = story_video_external_btn.set_style(ButtonStyle::Tool);
        let _ = tree_filter_edit.set_tooltip("Filter folders by name or path");
        let _ = tree_scroll_to_btn.set_style(ButtonStyle::Tool);
        let _ = tree_scroll_to_btn.set_tooltip("Scroll to selected folder");
        if let Some(icon) = scroll_to_icon(palette.system.text) {
            let _ = tree_scroll_to_btn.set_icon(Some(&icon));
        }
        let _ = tree_collapse_all_btn.set_style(ButtonStyle::Tool);
        let _ = tree_collapse_all_btn.set_tooltip("Collapse all folders");
        if let Some(icon) = collapse_all_icon(palette.system.text) {
            let _ = tree_collapse_all_btn.set_icon(Some(&icon));
        }
        let _ = tree_import_btn.set_style(ButtonStyle::Tool);
        let _ = tree_import_btn.set_tooltip("Import photos…");
        if let Some(icon) = import_icon(palette.system.text) {
            let _ = tree_import_btn.set_icon(Some(&icon));
        }
        let _ = viewer_back_btn.set_style(ButtonStyle::Tool);
        let _ = viewer_faces_btn.set_style(ButtonStyle::Tool);
        let _ = viewer_zoom_btn.set_style(ButtonStyle::Tool);
        let _ = sel_new_btn.set_style(ButtonStyle::Tool);
        let _ = sel_quick_btn.set_style(ButtonStyle::Tool);
        let _ = developed_btn.set_style(ButtonStyle::Compact);
        let _ = grid_banner_capture_order_btn.set_style(ButtonStyle::Compact);
        let _ = grid_banner_action_btn.set_style(ButtonStyle::Compact);
        let _ = sel_all_btn.set_style(ButtonStyle::Compact);
        let _ = sel_chip_0.set_style(ButtonStyle::Compact);
        let _ = sel_chip_1.set_style(ButtonStyle::Compact);
        let _ = sel_chip_2.set_style(ButtonStyle::Compact);
        let _ = sel_more_btn.set_style(ButtonStyle::Tool);
        let _ = sel_edit_btn.set_style(ButtonStyle::Compact);
        let _ = job_queue_btn.set_style(ButtonStyle::Tool);
        let _ = activity_pause_btn.set_style(ButtonStyle::Tool);
        let _ = activity_cancel_btn.set_style(ButtonStyle::Tool);
        let _ = people_back_btn.set_style(ButtonStyle::Tool);
        let _ = people_triage_btn.set_style(ButtonStyle::Tool);
        let _ = people_rename_btn.set_style(ButtonStyle::Tool);
        let _ = people_merge_btn.set_style(ButtonStyle::Tool);
        let _ = people_delete_btn.set_style(ButtonStyle::Tool);
        let _ = import_back_btn.set_style(ButtonStyle::Compact);
        let _ = import_refresh_btn.set_style(ButtonStyle::Tool);
        let _ = import_sel_all_btn.set_style(ButtonStyle::Tool);
        let _ = import_sel_new_btn.set_style(ButtonStyle::Tool);
        let _ = import_sel_none_btn.set_style(ButtonStyle::Tool);
        let _ = scan_full_btn.set_style(ButtonStyle::Tool);

        let _ = breadcrumbs_label.set_trimming(TextTrimming::EndEllipsis);
        let _ = breadcrumbs_label.set_font(ui::canvas_font(13.0, FontWeight::SemiBold));
        let _ = count_label.set_text_color(Some(palette.dim_text()));
        let _ = count_label.set_font(ui::canvas_font(11.5, FontWeight::Normal));
        let _ = sel_count_label.set_text_color(Some(palette.accent()));
        let _ = sel_count_label.set_font(ui::canvas_font(11.5, FontWeight::SemiBold));
        let _ = activity_title_label.set_font(ui::canvas_font(12.5, FontWeight::SemiBold));
        let _ = sel_new_btn.set_tooltip("Create a new named selection");
        let _ = sel_quick_btn.set_tooltip("Quickly create a selection and start picking photos");
        let _ = status_label.set_trimming(TextTrimming::EndEllipsis);
        let _ = status_label.set_text_color(Some(palette.dim_text()));
        let _ = grid_banner_label.set_trimming(TextTrimming::EndEllipsis);
        for sort_label in [
            "Most photos",
            "Name (A–Z)",
            "Needs review",
            "Recently changed",
        ] {
            people_sort_combo.push(sort_label)?;
        }
        people_sort_combo.set_selection(0)?;
        for (_, label) in ALL_PRESETS {
            import_preset_combo.push(label)?;
        }
        let preset_idx = ALL_PRESETS
            .iter()
            .position(|(p, _)| *p == settings.import_destination_preset)
            .unwrap_or(0);
        import_preset_combo.set_selection(preset_idx)?;
        let _ = import_sources_heading.set_font(ui::canvas_font(13.0, FontWeight::SemiBold));
        let _ = import_source_title.set_font(ui::canvas_font(13.0, FontWeight::SemiBold));
        let _ = import_source_title.set_trimming(TextTrimming::EndEllipsis);
        let _ = import_dest_heading.set_font(ui::canvas_font(12.5, FontWeight::SemiBold));
        let _ = import_layout_heading.set_font(ui::canvas_font(12.5, FontWeight::SemiBold));
        let _ = import_index_label.set_text_color(Some(palette.dim_text()));
        let _ = import_index_label.set_font(ui::canvas_font(11.0, FontWeight::Normal));
        let _ = import_ready_label.set_text_color(Some(palette.dim_text()));
        let _ = import_ready_label.set_font(ui::canvas_font(11.0, FontWeight::Normal));
        let _ = scan_region_label.set_trimming(TextTrimming::EndEllipsis);
        let _ = scan_region_label.set_text_color(Some(palette.dim_text()));
        let _ = scan_region_label.set_font(ui::canvas_font(11.0, FontWeight::Normal));
        let _ = scan_batch_label.set_text_color(Some(palette.dim_text()));
        let _ = scan_batch_label.set_font(ui::canvas_font(11.5, FontWeight::Medium));
        #[cfg(not(test))]
        if scanner_src::daemon_enabled() {
            scanner_src::discover::ensure_daemon();
        }

        let import_state = ImportViewState::new(
            &settings.import_recent_sources,
            settings.import_destination_preset,
            settings.import_include_duplicates,
        );
        splitter.set_min_sizes(180.0, 480.0)?;
        splitter.set_split_pos(240.0)?;

        mode_switcher
            .selection_prop()?
            .bind(sender, AppMessage::ModeSelected);

        let tree_lookup = Rc::new(RefCell::new(TreeLookup {
            root: root_path.clone(),
            ..TreeLookup::default()
        }));
        album_tree.set_drag_enabled(true)?;
        {
            let drag_lookup = Rc::clone(&tree_lookup);
            album_tree.set_can_drag(move |id| drag_lookup.borrow().can_drag(id));
        }
        {
            let drop_lookup = Rc::clone(&tree_lookup);
            album_tree.set_can_drop(move |proposal| drop_lookup.borrow().can_drop(proposal));
        }

        let scale_factor = window.scale_factor().unwrap_or(1.0);
        window.show()?;

        let mut app = Self {
            settings,
            settings_path,
            model,
            selected: root_node,
            expanded,
            hidden_subtrees: HashSet::new(),
            directory_view_mode: DirectoryViewMode::Grid,
            main_view: MainView::Dir(root_path.clone(), ImageSelection::default()),
            developed: true,
            show_job_queue: false,
            show_develop_inspector: false,
            sidebar_width: 240.0,
            scale_factor,
            palette,
            work: WorkProgress::default(),
            tree_lookup,
            context_target_node: None,
            album_move_in_flight: false,
            pending_expand_paths: HashSet::new(),
            pending_target: None,
            tree_filter_query: String::new(),
            tree_dir_index: None,
            tree_dir_index_loading: false,
            tree_dir_index_gen: 0,
            tree_dir_index_cancel: Arc::new(AtomicBool::new(false)),
            recipes: None,
            companions: HashMap::new(),
            capture_times: HashMap::new(),
            photo_coordinates: HashMap::new(),
            selections_by_dir: BTreeMap::new(),
            selections_load_seq: 1,
            selections_loaded: false,
            selection_mode: GridSelectionMode::Default,
            person_filter: None,
            grid_scroll_y: 0.0,
            grid_last_metrics: None,
            grid_last_viewport: Size::new(800.0, 600.0),
            hovered_tile_index: None,
            hover_tooltip_gen: 0,
            active_grid_tooltip: None,
            grid_hold_press: None,
            grid_hold_gen: 0,
            last_banner_state: None,
            last_banner_layout: None,
            grid_context_target: None,
            grid_empty_action_rect: None,
            recursive_images: None,
            recursive_gen: 0,
            recursive_cancel: None,
            recursive_in_flight: false,
            selection_viewer_order: None,
            selection_viewer_missing: HashSet::new(),
            selection_members_gen: 0,
            selection_members_cancel: None,
            canvas_image_cache: CanvasImageCache::new(512),
            show_face_overlays: false,
            viewer_faces: Vec::new(),
            viewer_rendered_rect: None,
            viewer_pan_drag: None,
            viewer_wheel_delta_y: 0.0,
            viewer_draw_face_start: None,
            viewer_draw_face_rect: None,
            maintenance_pause_guard: None,
            active_export_status: None,
            ensure_thumbnails_seq: 0,
            ensure_thumbnails_scan: None,
            ensure_thumbnails_job: None,
            map_state: MapViewState::default(),
            people_state: PeopleViewState::default(),
            people_a11y_enabled: false,
            people_a11y_snapshot: None,
            people_batch_seq: 0,
            import_state,
            stories_index: StoriesIndexState::default(),
            story_studio: None,
            stories_canvas: StoriesCanvasState::default(),
            story_layout_popover_state: StoryLayoutPopoverState::default(),
            story_picker: StoryPickerCanvasState::default(),
            story_picker_dirs: Vec::new(),
            story_picker_sel_names: vec![None],
            story_picker_load_seq: 0,
            story_picker_cancel: None,
            story_usage_by_path: HashMap::new(),
            story_usage_seq: 0,
            story_usage_cancel: None,
            story_draft_seq: 0,
            story_preview_server: None,
            story_preview_session: 0,
            story_index_load_seq: 0,
            story_open_seq: 0,
            story_save_seq: 0,
            in_flight_story_save: None,
            pending_story_save_queue: VecDeque::new(),
            pending_after_story_saves: Vec::new(),
            story_cover_op_seq: 0,
            story_create_in_flight: false,
            story_create_seq: 0,
            story_meta_seq: 0,
            story_pin_seq: 0,
            story_grid_add_seq: 0,
            story_site_config_seq: 0,
            story_build_cancel: None,
            story_build_seq: 0,
            story_raw_export_cancel: None,
            story_raw_export_seq: 0,
            story_draft_cancel: None,
            story_map_job_cancel: None,
            story_map_job_seq: 0,
            story_video_job_cancel: None,
            story_video_job_seq: 0,
            ffmpeg_available: false,
            last_story_card_click: None,
            #[cfg(feature = "screenshot-tour")]
            tour_runner: super::screenshot_tour::tour_enabled()
                .then(super::screenshot_tour::TourRunner::new),
            broker,
            directory_scanner,
            metadata_loader,
            render_pipeline,
            scheduler,
            maintenance_admission,
            previews,
            raw_previews,
            thumbnails,
            async_bridge: UiAsyncBridge::new(),
            menu_bar,
            tree_filter_edit,
            tree_scroll_to_btn,
            tree_collapse_all_btn,
            tree_import_btn,
            viewer_back_btn,
            viewer_faces_btn,
            viewer_zoom_btn,
            breadcrumbs_label,
            count_label,
            sel_count_label,
            mode_switcher,
            sel_new_btn,
            sel_quick_btn,
            developed_btn,
            ctx_copy_path,
            ctx_sep_1,
            ctx_rename,
            ctx_move_to,
            ctx_toggle_hide,
            ctx_sep_2,
            ctx_ensure_thumbnails,
            ctx_export,
            ctx_draft_story,
            tree_context_menu,
            grid_ctx_open,
            grid_ctx_copy_path,
            grid_ctx_toggle_sel,
            grid_ctx_sep,
            grid_ctx_export,
            grid_ctx_add_to_story,
            grid_ctx_draft_story,
            grid_context_menu,
            tooltip_label,
            tooltip_popover,
            sel_popover_list,
            sel_popover_filter_btn,
            sel_popover_edit_btn,
            sel_popover_rename_btn,
            sel_popover_delete_btn,
            sel_popover,
            map_pop_title,
            map_pop_canvas,
            map_pop_prev_btn,
            map_pop_next_btn,
            map_pop_close_btn,
            map_pop_zoom_btn,
            map_popover,
            story_layout_pop_canvas,
            story_layout_popover,
            album_tree,
            import_back_btn,
            import_sources_heading,
            import_refresh_btn,
            import_sources_list,
            import_browse_btn,
            grid_banner_label,
            grid_banner_capture_order_btn,
            grid_banner_action_btn,
            sel_all_btn,
            sel_chip_0,
            sel_chip_1,
            sel_chip_2,
            sel_more_btn,
            sel_edit_btn,
            people_back_btn,
            people_search_edit,
            people_sort_combo,
            people_whole_lib_check,
            people_triage_btn,
            people_rename_btn,
            people_merge_btn,
            people_delete_btn,
            import_source_title,
            import_sel_all_btn,
            import_sel_new_btn,
            import_sel_none_btn,
            import_dest_heading,
            import_dest_status,
            import_dest_btn,
            import_layout_heading,
            import_preset_combo,
            import_dups_check,
            import_index_label,
            import_ready_label,
            import_run_btn,
            import_progress,
            scan_status_label,
            scan_region_label,
            scan_full_btn,
            scan_dpi_combo,
            scan_color_combo,
            scan_preview_btn,
            scan_run_btn,
            scan_batch_label,
            stories_new_btn,
            stories_draft_btn,
            stories_open_btn,
            stories_delete_btn,
            stories_site_settings_btn,
            stories_build_btn,
            story_progress,
            story_picker_heading,
            story_picker_source_combo,
            story_picker_pin_btn,
            story_picker_unpin_btn,
            story_picker_sel_combo,
            story_picker_unused_check,
            story_picker_add_btn,
            story_picker_cover_btn,
            story_picker_canvas,
            story_back_btn,
            story_meta_btn,
            story_view_combo,
            story_theme_combo,
            story_viewport_btn,
            story_browser_btn,
            story_raw_export_btn,
            story_add_heading_btn,
            story_add_text_btn,
            story_add_photos_btn,
            story_add_map_btn,
            story_add_video_btn,
            story_block_up_btn,
            story_block_down_btn,
            story_block_delete_btn,
            story_group_layout_btn,
            story_group_balance_btn,
            story_map_profile_combo,
            story_map_compute_btn,
            story_map_gpx_btn,
            story_map_seed_btn,
            story_map_area_btn,
            story_video_local_btn,
            story_video_external_btn,
            story_video_transcode_check,
            story_block_textbox,
            story_block_apply_btn,
            story_webview,
            workspace_canvas,
            grid_scrollbar,
            develop_inspector_canvas,
            splitter,
            activity_title_label,
            activity_pause_btn,
            activity_cancel_btn,
            activity_canvas,
            status_label,
            job_queue_btn,
            window,
        };

        // Raise the floating Activity overlay above the workspace splitter on
        // Win32 without reversing Tab order for the rest of the window. Raise
        // Cancel before Pause so keyboard Tab traverses Pause -> Cancel.
        App::raise_widget(&*app.activity_canvas);
        App::raise_widget(&*app.activity_cancel_btn);
        App::raise_widget(&*app.activity_pause_btn);
        App::raise_widget(&*app.activity_title_label);

        app.rebuild_tree()?;
        app.request_directory_load(root_node);

        // Load catalog metadata asynchronously without blocking UI startup.
        let hidden_root = app.settings.root.clone();
        spawn_blocking_msg(app.async_bridge.sender(), move || {
            let hidden = catalog::load_hidden_subtrees(&hidden_root).unwrap_or_default();
            AppMessage::HiddenSubtreesLoaded(hidden)
        });
        let recipes_root = app.settings.root.clone();
        spawn_blocking_msg(app.async_bridge.sender(), move || {
            let recipes = catalog::load_recipes(&recipes_root).unwrap_or_default();
            AppMessage::RecipesLoaded(recipes)
        });
        let selections_root = app.settings.root.clone();
        let selections_seq = app.selections_load_seq;
        let selections_broker = app.broker.clone();
        let selections_cancel = Arc::new(AtomicBool::new(false));
        spawn_blocking_msg(app.async_bridge.sender(), move || {
            let _permit = selections_broker.acquire(
                ResourceKind::DiskIo,
                TaskPriority::Visible,
                selections_cancel.as_ref(),
            );
            let selections =
                catalog::selections::load_album_selections(&selections_root).unwrap_or_default();
            AppMessage::SelectionsLoaded {
                root: selections_root,
                seq: selections_seq,
                selections,
            }
        });
        app.refresh_story_usage_async();
        spawn_blocking_msg(app.async_bridge.sender(), || {
            AppMessage::FfmpegAvailabilityProbed(stories::media::ffmpeg_available())
        });

        app.update_header()?;
        #[cfg(feature = "screenshot-tour")]
        if let Some(runner) = &app.tour_runner {
            let delay = if runner.capture_dir.is_some() {
                Duration::from_millis(800)
            } else {
                Duration::from_millis(2500)
            };
            super::screenshot_tour::schedule_after(
                app.async_bridge.sender(),
                delay,
                AppMessage::TourAdvance,
            );
        }
        Ok(app)
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        let ui_fut = async {
            start! {
                sender,
                self.window => {
                    WindowEvent::Resize => AppMessage::Redraw,
                    WindowEvent::Close => AppMessage::CloseRequested,
                    WindowEvent::ThemeChanged => AppMessage::ThemeChanged,
                    WindowEvent::ScaleFactorChanged(sf) => AppMessage::ScaleFactorChanged(sf),
                },
                self.menu_bar => {
                    ev => AppMessage::MenuEvent(ev),
                },
                self.tree_filter_edit => {
                    EditEvent::Change => AppMessage::TreeFilterChanged,
                },
                self.tree_scroll_to_btn => {
                    ButtonEvent::Click => AppMessage::TreeScrollToSelected,
                },
                self.tree_collapse_all_btn => {
                    ButtonEvent::Click => AppMessage::TreeCollapseAll,
                },
                self.tree_import_btn => {
                    ButtonEvent::Click => AppMessage::TreeImportClicked,
                },
                self.viewer_back_btn => {
                    ButtonEvent::Click => AppMessage::ViewerBack,
                },
                self.viewer_faces_btn => {
                    ToggleButtonEvent::Click => AppMessage::ViewerToggleFaces,
                },
                self.viewer_zoom_btn => {
                    ButtonEvent::Click => AppMessage::ViewerToggleZoom,
                },
                self.breadcrumbs_label => {},
                self.count_label => {},
                self.sel_count_label => {},
                self.mode_switcher => {},
                self.sel_new_btn => {
                    ButtonEvent::Click => AppMessage::SelNewClicked,
                },
                self.sel_quick_btn => {
                    ButtonEvent::Click => AppMessage::QuickAddSelection,
                },
                self.developed_btn => {
                    ToggleButtonEvent::Click => AppMessage::ToggleDeveloped,
                },
                self.splitter => {
                    SplitterEvent::Moved(pos) => AppMessage::SplitterMoved(pos),
                },
                self.album_tree => {
                    TreeViewEvent::Select(id) => AppMessage::TreeSelect(id),
                    TreeViewEvent::Expand(id) => AppMessage::TreeExpand(id),
                    TreeViewEvent::Collapse(id) => AppMessage::TreeCollapse(id),
                    TreeViewEvent::ContextMenu(id, pos) => AppMessage::TreeContextMenu(id, pos),
                    TreeViewEvent::Drop(proposal) => AppMessage::TreeDrop(proposal),
                    TreeViewEvent::KeyDown(ev) => AppMessage::TreeKeyDown(ev),
                },
                self.grid_banner_label => {},
                self.grid_banner_capture_order_btn => {
                    ButtonEvent::Click => AppMessage::GridApplyCaptureOrder,
                },
                self.grid_banner_action_btn => {
                    ButtonEvent::Click => AppMessage::GridBannerAction,
                },
                self.sel_all_btn => {
                    ToggleButtonEvent::Click => AppMessage::SelAllClicked,
                },
                self.sel_chip_0 => {
                    ToggleButtonEvent::Click => AppMessage::SelChipClicked(0),
                },
                self.sel_chip_1 => {
                    ToggleButtonEvent::Click => AppMessage::SelChipClicked(1),
                },
                self.sel_chip_2 => {
                    ToggleButtonEvent::Click => AppMessage::SelChipClicked(2),
                },
                self.sel_more_btn => {
                    ButtonEvent::Click => AppMessage::SelMoreClicked,
                },
                self.sel_edit_btn => {
                    ToggleButtonEvent::Click => AppMessage::SelEditToggled,
                },
                self.people_back_btn => {
                    ButtonEvent::Click => AppMessage::PeopleBack,
                },
                self.people_search_edit => {
                    EditEvent::Change => AppMessage::PeopleSearchChanged,
                },
                self.people_sort_combo => {
                    ComboBoxEvent::Select => AppMessage::PeopleSortChanged,
                },
                self.people_whole_lib_check => {
                    CheckBoxEvent::Click => AppMessage::PeopleWholeLibToggled,
                },
                self.people_triage_btn => {
                    ButtonEvent::Click => AppMessage::PeopleStartTriage,
                },
                self.people_rename_btn => {
                    ButtonEvent::Click => AppMessage::PeopleRename,
                },
                self.people_merge_btn => {
                    ButtonEvent::Click => AppMessage::PeopleMerge,
                },
                self.people_delete_btn => {
                    ButtonEvent::Click => AppMessage::PeopleDelete,
                },
                self.import_back_btn => {
                    ButtonEvent::Click => AppMessage::ImportBack,
                },
                self.import_sources_heading => {},
                self.import_refresh_btn => {
                    ButtonEvent::Click => AppMessage::ImportRefreshSources,
                },
                self.import_sources_list => {
                    ListBoxEvent::Select => AppMessage::ImportSourceSelected,
                },
                self.import_browse_btn => {
                    ButtonEvent::Click => AppMessage::ImportBrowseFolder,
                },
                self.import_source_title => {},
                self.import_sel_all_btn => {
                    ButtonEvent::Click => AppMessage::ImportSelectAll,
                },
                self.import_sel_new_btn => {
                    ButtonEvent::Click => AppMessage::ImportSelectNew,
                },
                self.import_sel_none_btn => {
                    ButtonEvent::Click => AppMessage::ImportSelectNone,
                },
                self.import_dest_heading => {},
                self.import_dest_status => {},
                self.import_dest_btn => {
                    ButtonEvent::Click => AppMessage::ImportPickDestination,
                },
                self.import_layout_heading => {},
                self.import_preset_combo => {
                    ComboBoxEvent::Select => AppMessage::ImportPresetChanged,
                },
                self.import_dups_check => {
                    CheckBoxEvent::Click => AppMessage::ImportDupsToggled,
                },
                self.import_index_label => {},
                self.import_ready_label => {},
                self.import_run_btn => {
                    ButtonEvent::Click => AppMessage::ImportRunOrCancel,
                },
                self.import_progress => {},
                self.scan_status_label => {},
                self.scan_region_label => {},
                self.scan_full_btn => {
                    ButtonEvent::Click => AppMessage::ScanFullArea,
                },
                self.scan_dpi_combo => {
                    ComboBoxEvent::Select => AppMessage::ScanDpiChanged,
                },
                self.scan_color_combo => {
                    ComboBoxEvent::Select => AppMessage::ScanColorChanged,
                },
                self.scan_preview_btn => {
                    ButtonEvent::Click => AppMessage::ScanPreview,
                },
                self.scan_run_btn => {
                    ButtonEvent::Click => AppMessage::ScanRun,
                },
                self.scan_batch_label => {},
                self.stories_new_btn => {
                    ButtonEvent::Click => AppMessage::StoriesNew,
                },
                self.stories_draft_btn => {
                    ButtonEvent::Click => AppMessage::StoriesAutoDraft,
                },
                self.stories_open_btn => {
                    ButtonEvent::Click => AppMessage::StoriesOpenSelected,
                },
                self.stories_delete_btn => {
                    ButtonEvent::Click => AppMessage::StoriesDeleteSelected,
                },
                self.stories_site_settings_btn => {
                    ButtonEvent::Click => AppMessage::StoriesSiteSettings,
                },
                self.stories_build_btn => {
                    ButtonEvent::Click => AppMessage::StoriesBuildSite,
                },
                self.story_progress => {},
                self.story_picker_heading => {},
                self.story_picker_source_combo => {
                    ComboBoxEvent::Select => AppMessage::StoryPickerSourceChanged,
                },
                self.story_picker_pin_btn => {
                    ButtonEvent::Click => AppMessage::StoryPickerPinFolder,
                },
                self.story_picker_unpin_btn => {
                    ButtonEvent::Click => AppMessage::StoryPickerUnpinFolder,
                },
                self.story_picker_sel_combo => {
                    ComboBoxEvent::Select => AppMessage::StoryPickerSelectionChanged,
                },
                self.story_picker_unused_check => {
                    CheckBoxEvent::Click => AppMessage::StoryPickerUnusedToggled,
                },
                self.story_picker_add_btn => {
                    ButtonEvent::Click => AppMessage::StoryPickerAddSelected,
                },
                self.story_picker_cover_btn => {
                    ButtonEvent::Click => AppMessage::StoryPickerSetCover,
                },
                self.story_picker_canvas => {
                    CanvasEvent::MouseDown(ev) => AppMessage::StoryPickerMouseDown(ev),
                    CanvasEvent::MouseWheel(ev) => AppMessage::StoryPickerMouseWheel(ev),
                },
                self.story_back_btn => {
                    ButtonEvent::Click => AppMessage::StoryStudioBack,
                },
                self.story_meta_btn => {
                    ButtonEvent::Click => AppMessage::StoryStudioMeta,
                },
                self.story_view_combo => {
                    ComboBoxEvent::Select => AppMessage::StoryStudioViewModeChanged,
                },
                self.story_theme_combo => {
                    ComboBoxEvent::Select => AppMessage::StoryStudioThemeChanged,
                },
                self.story_viewport_btn => {
                    ToggleButtonEvent::Click => AppMessage::StoryStudioViewportToggled,
                },
                self.story_browser_btn => {
                    ButtonEvent::Click => AppMessage::StoryStudioOpenBrowser,
                },
                self.story_raw_export_btn => {
                    ButtonEvent::Click => AppMessage::StoryStudioRawExport,
                },
                self.story_add_heading_btn => {
                    ButtonEvent::Click => AppMessage::StoryAddHeading,
                },
                self.story_add_text_btn => {
                    ButtonEvent::Click => AppMessage::StoryAddText,
                },
                self.story_add_photos_btn => {
                    ButtonEvent::Click => AppMessage::StoryAddPhotoGroup,
                },
                self.story_add_map_btn => {
                    ButtonEvent::Click => AppMessage::StoryAddMap,
                },
                self.story_add_video_btn => {
                    ButtonEvent::Click => AppMessage::StoryAddVideo,
                },
                self.story_block_up_btn => {
                    ButtonEvent::Click => AppMessage::StoryBlockMoveUp,
                },
                self.story_block_down_btn => {
                    ButtonEvent::Click => AppMessage::StoryBlockMoveDown,
                },
                self.story_block_delete_btn => {
                    ButtonEvent::Click => AppMessage::StoryBlockDelete,
                },
                self.story_group_layout_btn => {
                    ButtonEvent::Click => AppMessage::StoryGroupLayoutToggle,
                },
                self.story_group_balance_btn => {
                    ButtonEvent::Click => AppMessage::StoryGroupBalance,
                },
                self.story_map_profile_combo => {
                    ComboBoxEvent::Select => AppMessage::StoryMapProfileChanged,
                },
                self.story_map_compute_btn => {
                    ButtonEvent::Click => AppMessage::StoryMapComputeRoute,
                },
                self.story_map_gpx_btn => {
                    ButtonEvent::Click => AppMessage::StoryMapImportGpx,
                },
                self.story_map_seed_btn => {
                    ButtonEvent::Click => AppMessage::StoryMapSeedFromPhotos,
                },
                self.story_map_area_btn => {
                    ButtonEvent::Click => AppMessage::StoryMapToggleAreaMode,
                },
                self.story_video_local_btn => {
                    ButtonEvent::Click => AppMessage::StoryVideoPickLocal,
                },
                self.story_video_external_btn => {
                    ButtonEvent::Click => AppMessage::StoryVideoUseExternal,
                },
                self.story_video_transcode_check => {
                    CheckBoxEvent::Click => AppMessage::StoryVideoTranscodeToggled,
                },
                self.story_block_textbox => {},
                self.story_block_apply_btn => {
                    ButtonEvent::Click => AppMessage::StoryBlockApplyEdit,
                },
                self.story_webview => {},
                self.workspace_canvas => {
                    CanvasEvent::MouseDown(ev) => AppMessage::CanvasMouseDown(ev),
                    CanvasEvent::MouseMove(ev) => AppMessage::CanvasMouseMove(ev),
                    CanvasEvent::MouseUp(ev) => AppMessage::CanvasMouseUp(ev),
                    CanvasEvent::MouseLeave => AppMessage::CanvasMouseLeave,
                    CanvasEvent::FocusOut => AppMessage::CanvasFocusOut,
                    CanvasEvent::MouseWheel(ev) => AppMessage::CanvasMouseWheel(ev),
                    CanvasEvent::KeyDown(ev) => AppMessage::CanvasKeyDown(ev),
                    CanvasEvent::ContextMenu(pos) => AppMessage::CanvasContextMenu(pos),
                    CanvasEvent::AccessibilityAction(req) => AppMessage::CanvasA11yAction(req),
                },
                self.grid_scrollbar => {
                    ScrollBarEvent::Change => AppMessage::GridScrollBarChanged,
                },
                self.develop_inspector_canvas => {},
                self.activity_title_label => {},
                self.activity_pause_btn => {
                    ToggleButtonEvent::Click => AppMessage::ActivityPauseToggled,
                },
                self.activity_cancel_btn => {
                    ButtonEvent::Click => AppMessage::ActivityCancelTasks,
                },
                self.activity_canvas => {},
                self.status_label => {},
                self.job_queue_btn => {
                    ToggleButtonEvent::Click => AppMessage::ToggleJobQueue,
                },
                self.tree_context_menu => {},
                self.ctx_copy_path => {
                    MenuItemEvent::Click => AppMessage::CtxCopyPath,
                },
                self.ctx_rename => {
                    MenuItemEvent::Click => AppMessage::CtxRename,
                },
                self.ctx_move_to => {
                    MenuItemEvent::Click => AppMessage::CtxMoveTo,
                },
                self.ctx_toggle_hide => {
                    MenuItemEvent::Click => AppMessage::CtxToggleHide,
                },
                self.ctx_ensure_thumbnails => {
                    MenuItemEvent::Click => AppMessage::CtxEnsureThumbnails,
                },
                self.ctx_export => {
                    MenuItemEvent::Click => AppMessage::CtxExport,
                },
                self.ctx_draft_story => {
                    MenuItemEvent::Click => AppMessage::CtxDraftStory,
                },
                self.grid_context_menu => {},
                self.grid_ctx_open => {
                    MenuItemEvent::Click => AppMessage::GridCtxOpen,
                },
                self.grid_ctx_copy_path => {
                    MenuItemEvent::Click => AppMessage::GridCtxCopyPath,
                },
                self.grid_ctx_toggle_sel => {
                    MenuItemEvent::Click => AppMessage::GridCtxToggleSelection,
                },
                self.grid_ctx_export => {
                    MenuItemEvent::Click => AppMessage::GridCtxExport,
                },
                self.grid_ctx_add_to_story => {
                    MenuItemEvent::Click => AppMessage::GridCtxAddToStory,
                },
                self.grid_ctx_draft_story => {
                    MenuItemEvent::Click => AppMessage::GridCtxDraftStory,
                },
                self.tooltip_popover => {},
                self.tooltip_label => {},
                self.sel_popover => {},
                self.sel_popover_list => {},
                self.sel_popover_filter_btn => {
                    ButtonEvent::Click => AppMessage::SelPopoverFilter,
                },
                self.sel_popover_edit_btn => {
                    ButtonEvent::Click => AppMessage::SelPopoverEdit,
                },
                self.sel_popover_rename_btn => {
                    ButtonEvent::Click => AppMessage::SelPopoverRename,
                },
                self.sel_popover_delete_btn => {
                    ButtonEvent::Click => AppMessage::SelPopoverDelete,
                },
                self.map_popover => {},
                self.map_pop_title => {},
                self.map_pop_canvas => {
                    CanvasEvent::MouseDown(ev) => AppMessage::MapPopCanvasClick(ev.pos),
                    CanvasEvent::MouseMove(ev) => AppMessage::MapPopCanvasHover(Some(ev.pos)),
                    CanvasEvent::MouseLeave => AppMessage::MapPopCanvasHover(None),
                },
                self.map_pop_prev_btn => {
                    ButtonEvent::Click => AppMessage::MapPopPrev,
                },
                self.map_pop_next_btn => {
                    ButtonEvent::Click => AppMessage::MapPopNext,
                },
                self.map_pop_close_btn => {
                    ButtonEvent::Click => AppMessage::MapPopClose,
                },
                self.map_pop_zoom_btn => {
                    ButtonEvent::Click => AppMessage::MapPopZoom,
                },
                self.story_layout_popover => {},
                self.story_layout_pop_canvas => {
                    CanvasEvent::MouseMove(ev) => AppMessage::StoryLayoutPopHover(Some(ev.pos)),
                    CanvasEvent::MouseLeave => AppMessage::StoryLayoutPopHover(None),
                    CanvasEvent::MouseDown(ev) => AppMessage::StoryLayoutPopClick(ev.pos),
                    CanvasEvent::KeyDown(ev) => AppMessage::StoryLayoutPopKeyDown(ev),
                },
            }
        };
        let quit_fut = async {
            loop {
                App::wait_quit_requested().await;
                sender.post(AppMessage::QuitRequested);
            }
        };
        let bridge_fut = self.async_bridge.drive(sender);
        futures::future::join3(ui_fut, quit_fut, bridge_fut).await;
        unreachable!()
    }

    async fn update_children(&mut self) -> Result<bool> {
        let a: Result<bool> = update_children!(
            self.window,
            self.menu_bar,
            self.tree_filter_edit,
            self.tree_scroll_to_btn,
            self.tree_collapse_all_btn,
            self.tree_import_btn,
            self.breadcrumbs_label,
            self.count_label,
            self.sel_count_label,
            self.mode_switcher,
            self.sel_new_btn,
            self.sel_quick_btn,
            self.developed_btn,
            self.splitter,
            self.album_tree,
            self.grid_banner_label,
            self.grid_banner_capture_order_btn,
            self.grid_banner_action_btn,
            self.sel_all_btn,
            self.sel_chip_0,
            self.sel_chip_1,
            self.sel_chip_2,
            self.sel_more_btn,
            self.sel_edit_btn,
            self.workspace_canvas,
            self.grid_scrollbar,
            self.develop_inspector_canvas,
            self.activity_title_label,
            self.activity_pause_btn,
            self.activity_cancel_btn,
            self.activity_canvas,
            self.status_label
        );
        let b: Result<bool> = update_children!(
            self.job_queue_btn,
            self.people_back_btn,
            self.people_search_edit,
            self.people_sort_combo,
            self.people_whole_lib_check,
            self.people_triage_btn,
            self.people_rename_btn,
            self.people_merge_btn,
            self.people_delete_btn,
            self.tree_context_menu,
            self.ctx_copy_path,
            self.ctx_rename,
            self.ctx_move_to,
            self.ctx_toggle_hide,
            self.ctx_ensure_thumbnails,
            self.ctx_export,
            self.ctx_draft_story,
            self.grid_context_menu,
            self.grid_ctx_open,
            self.grid_ctx_copy_path,
            self.grid_ctx_toggle_sel,
            self.grid_ctx_export,
            self.grid_ctx_add_to_story,
            self.grid_ctx_draft_story,
            self.tooltip_popover,
            self.tooltip_label,
            self.sel_popover,
            self.sel_popover_list,
            self.sel_popover_filter_btn,
            self.sel_popover_edit_btn,
            self.sel_popover_rename_btn,
            self.sel_popover_delete_btn
        );
        let c: Result<bool> = update_children!(
            self.viewer_back_btn,
            self.viewer_faces_btn,
            self.viewer_zoom_btn,
            self.map_popover,
            self.map_pop_title,
            self.map_pop_canvas,
            self.map_pop_prev_btn,
            self.map_pop_next_btn,
            self.map_pop_close_btn,
            self.map_pop_zoom_btn,
            self.import_back_btn,
            self.import_sources_heading,
            self.import_refresh_btn,
            self.import_sources_list,
            self.import_browse_btn,
            self.import_source_title,
            self.import_sel_all_btn,
            self.import_sel_new_btn,
            self.import_sel_none_btn
        );
        let d: Result<bool> = update_children!(
            self.import_dest_heading,
            self.import_dest_status,
            self.import_dest_btn,
            self.import_layout_heading,
            self.import_preset_combo,
            self.import_dups_check,
            self.import_index_label,
            self.import_ready_label,
            self.import_run_btn,
            self.import_progress,
            self.scan_status_label,
            self.scan_region_label,
            self.scan_full_btn,
            self.scan_dpi_combo,
            self.scan_color_combo,
            self.scan_preview_btn,
            self.scan_run_btn,
            self.scan_batch_label
        );
        let e: Result<bool> = update_children!(
            self.stories_new_btn,
            self.stories_draft_btn,
            self.stories_open_btn,
            self.stories_delete_btn,
            self.stories_site_settings_btn,
            self.stories_build_btn,
            self.story_back_btn,
            self.story_meta_btn,
            self.story_view_combo,
            self.story_theme_combo,
            self.story_viewport_btn,
            self.story_browser_btn,
            self.story_raw_export_btn,
            self.story_add_heading_btn,
            self.story_add_text_btn,
            self.story_add_photos_btn,
            self.story_add_map_btn,
            self.story_add_video_btn,
            self.story_block_up_btn,
            self.story_block_down_btn,
            self.story_block_delete_btn,
            self.story_group_layout_btn,
            self.story_block_textbox,
            self.story_block_apply_btn,
            self.story_webview
        );
        let f: Result<bool> = update_children!(
            self.story_picker_heading,
            self.story_picker_source_combo,
            self.story_picker_pin_btn,
            self.story_picker_unpin_btn,
            self.story_picker_sel_combo,
            self.story_picker_unused_check,
            self.story_picker_add_btn,
            self.story_picker_cover_btn,
            self.story_picker_canvas,
            self.story_group_balance_btn,
            self.story_progress,
            self.story_map_profile_combo,
            self.story_map_compute_btn,
            self.story_map_gpx_btn,
            self.story_map_seed_btn,
            self.story_map_area_btn,
            self.story_video_local_btn,
            self.story_video_external_btn,
            self.story_video_transcode_check,
            self.story_layout_popover,
            self.story_layout_pop_canvas
        );
        Ok(a? || b? || c? || d? || e? || f?)
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            AppMessage::Redraw => Ok(true),
            AppMessage::CloseRequested => {
                if self.can_quit() {
                    self.flush_and_close_stories_for_quit();
                    sender.output(AppEvent::Closed);
                }
                Ok(false)
            }
            AppMessage::QuitRequested => {
                let allow = self.can_quit();
                if allow {
                    self.flush_and_close_stories_for_quit();
                }
                App::reply_quit(allow);
                if allow {
                    sender.output(AppEvent::Closed);
                }
                Ok(false)
            }
            AppMessage::ThemeChanged => {
                self.palette = ThemePalette::current();
                if let Some(icon) = scroll_to_icon(self.palette.system.text) {
                    let _ = self.tree_scroll_to_btn.set_icon(Some(&icon));
                }
                if let Some(icon) = collapse_all_icon(self.palette.system.text) {
                    let _ = self.tree_collapse_all_btn.set_icon(Some(&icon));
                }
                if let Some(icon) = import_icon(self.palette.system.text) {
                    let _ = self.tree_import_btn.set_icon(Some(&icon));
                }
                Ok(true)
            }
            AppMessage::ScaleFactorChanged(sf) => {
                if (self.scale_factor - sf).abs() > f64::EPSILON {
                    self.scale_factor = sf;
                    self.cancel_ensure_thumbnails();
                }
                Ok(true)
            }
            AppMessage::MenuEvent(ev) => match ev {
                RekeszMenuEvent::Quit => {
                    if self.can_quit() {
                        self.flush_and_close_stories_for_quit();
                        sender.output(AppEvent::Closed);
                    }
                    Ok(false)
                }
                RekeszMenuEvent::ToggleDeveloped => {
                    self.developed = !self.developed;
                    self.cancel_ensure_thumbnails();
                    self.developed_btn.set_checked(self.developed)?;
                    self.menu_bar
                        .emit(RekeszMenuMessage::SetDevelopedChecked(self.developed))
                        .await?;
                    Ok(true)
                }
                RekeszMenuEvent::ToggleJobQueue => {
                    self.show_job_queue = !self.show_job_queue;
                    self.job_queue_btn.set_checked(self.show_job_queue)?;
                    self.activity_title_label.set_visible(self.show_job_queue)?;
                    self.activity_pause_btn.set_visible(self.show_job_queue)?;
                    self.activity_cancel_btn.set_visible(self.show_job_queue)?;
                    self.activity_canvas.set_visible(self.show_job_queue)?;
                    self.menu_bar
                        .emit(RekeszMenuMessage::SetJobQueueChecked(self.show_job_queue))
                        .await?;
                    Ok(true)
                }
                RekeszMenuEvent::ToggleDevelopInspector => {
                    self.show_develop_inspector = !self.show_develop_inspector;
                    let allow_inspector = !matches!(
                        self.directory_view_mode,
                        DirectoryViewMode::Import | DirectoryViewMode::Stories
                    );
                    self.develop_inspector_canvas
                        .set_visible(self.show_develop_inspector && allow_inspector)?;
                    self.menu_bar
                        .emit(RekeszMenuMessage::SetDevelopInspectorChecked(
                            self.show_develop_inspector,
                        ))
                        .await?;
                    Ok(true)
                }
                RekeszMenuEvent::ImportPhotos => {
                    self.enter_import_mode()?;
                    Ok(true)
                }
                RekeszMenuEvent::ExportPhotos => {
                    let (sources, label) = self.export_sources_for_current_context();
                    self.launch_export_dialog(sources, label).await
                }
                RekeszMenuEvent::ImportLightroom => self.launch_lightroom_dialog().await,
                RekeszMenuEvent::OpenCacheStatistics => self.launch_cache_stats_dialog().await,
                RekeszMenuEvent::OpenSettings => self.launch_settings_dialog().await,
            },
            AppMessage::ViewerBack => {
                self.close_image_viewer()?;
                Ok(true)
            }
            AppMessage::ViewerToggleFaces => {
                self.show_face_overlays = self.viewer_faces_btn.is_checked()?;
                Ok(true)
            }
            AppMessage::ViewerToggleZoom => {
                let changed = self.toggle_viewer_zoom()?;
                if changed {
                    self.update_header()?;
                }
                Ok(changed)
            }
            AppMessage::RecursiveLoaded {
                generation,
                node,
                work_id,
                cancelled,
                result,
            } => {
                self.work.finish(work_id);
                if generation != self.recursive_gen || node != self.selected {
                    let status = self.status_text();
                    self.status_label.set_text(status)?;
                    return Ok(false);
                }
                let is_cancelled = cancelled
                    || self
                        .recursive_cancel
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::Acquire));
                if is_cancelled {
                    self.recursive_in_flight = false;
                    self.recursive_cancel = None;
                    let status = self.status_text();
                    self.status_label.set_text(status)?;
                    return Ok(false);
                }
                let (images, missing) = match result {
                    Ok(pair) => pair,
                    Err(err) => {
                        self.recursive_in_flight = false;
                        self.recursive_cancel = None;
                        self.status_label
                            .set_text(format!("Could not scan subfolders: {err}"))?;
                        return Ok(false);
                    }
                };
                self.cancel_grid_hold_preview();
                self.clear_selection_members_state();
                self.hovered_tile_index = None;
                self.active_grid_tooltip = None;
                let _ = self.tooltip_popover.hide();
                let old_visible = self.visible_grid_images();
                self.companions.extend(images.companions.clone());
                self.capture_times.extend(images.capture_times.clone());
                self.photo_coordinates.extend(images.coordinates.clone());
                self.recursive_images = Some(images);
                let new_visible = self.visible_grid_images();
                if let MainView::Dir(_, sel) = &mut self.main_view {
                    *sel = remap_image_selection_to_paths(sel, &old_visible, &new_visible);
                }
                self.grid_scroll_y = 0.0;
                self.refresh_story_usage_async();
                if !missing.is_empty() {
                    let loader = self.metadata_loader.clone();
                    let broker = self.broker.clone();
                    let dir_label = path_display_name(&self.selected_dir_path());
                    let cancel = self
                        .recursive_cancel
                        .clone()
                        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
                    let enrich_work = self.work.start("Reading capture times…");
                    spawn_blocking_msg(self.async_bridge.sender(), move || {
                        let _task = broker.track_task(
                            TrackedTaskKind::Metadata,
                            format!("Capture times in {dir_label}"),
                            TaskPriority::NearViewport,
                            TrackedTaskStatus::Running,
                            Some(Arc::clone(&cancel)),
                        );
                        let metadata = loader.load_directory(missing, Arc::clone(&cancel));
                        let cancelled = cancel.load(Ordering::Acquire);
                        AppMessage::RecursiveMetadataLoaded {
                            generation,
                            node,
                            work_id: enrich_work,
                            cancelled,
                            metadata,
                        }
                    });
                } else {
                    self.recursive_in_flight = false;
                    self.recursive_cancel = None;
                }
                if self.directory_view_mode == DirectoryViewMode::Map {
                    self.sync_map_photos();
                    self.schedule_map_render();
                }
                self.update_header()?;
                Ok(true)
            }
            AppMessage::RecursiveMetadataLoaded {
                generation,
                node,
                work_id,
                cancelled,
                metadata,
            } => {
                self.work.finish(work_id);
                if generation != self.recursive_gen || node != self.selected {
                    let status = self.status_text();
                    self.status_label.set_text(status)?;
                    return Ok(false);
                }
                self.recursive_in_flight = false;
                let is_cancelled = cancelled
                    || self
                        .recursive_cancel
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::Acquire));
                self.recursive_cancel = None;
                if is_cancelled {
                    let status = self.status_text();
                    self.status_label.set_text(status)?;
                    return Ok(false);
                }
                for entry in &metadata {
                    if let Some(time) = entry.capture_time.or(entry.fallback_time) {
                        self.capture_times.insert(entry.path.clone(), time);
                    }
                    if let Some(coord) = entry.coordinate {
                        self.photo_coordinates.insert(entry.path.clone(), coord);
                    }
                }
                if let Some(rec) = &mut self.recursive_images {
                    controller::apply_recursive_metadata_enrichment(rec, &metadata);
                }
                if self.directory_view_mode == DirectoryViewMode::Map {
                    self.sync_map_photos();
                    self.schedule_map_render();
                }
                self.update_header()?;
                Ok(true)
            }
            AppMessage::SelectionMembersLoaded {
                generation,
                node,
                dir,
                selection_name,
                cancelled,
                resolution,
            } => {
                if generation != self.selection_members_gen || node != self.selected {
                    return Ok(false);
                }
                let is_cancelled = cancelled
                    || self
                        .selection_members_cancel
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::Acquire));
                self.selection_members_cancel = None;
                if is_cancelled {
                    return Ok(false);
                }
                let Some(res) = resolution else {
                    return Ok(false);
                };
                let old_visible = self.visible_grid_images();
                self.companions.extend(res.companions);
                for entry in &res.metadata {
                    if let Some(time) = entry.capture_time.or(entry.fallback_time) {
                        self.capture_times.insert(entry.path.clone(), time);
                    }
                    if let Some(coord) = entry.coordinate {
                        self.photo_coordinates.insert(entry.path.clone(), coord);
                    }
                }
                self.selection_viewer_missing = res.missing;
                self.selection_viewer_order = Some((dir, selection_name, res.ordered_paths));
                let new_visible = self.visible_grid_images();
                if let MainView::Dir(_, sel) = &mut self.main_view {
                    *sel = remap_image_selection_to_paths(sel, &old_visible, &new_visible);
                }
                self.refresh_story_usage_async();
                if self.directory_view_mode == DirectoryViewMode::Map {
                    self.sync_map_photos();
                    self.schedule_map_render();
                }
                self.update_header()?;
                Ok(true)
            }
            AppMessage::ModeSelected(selection) => {
                let Some(idx) = selection else {
                    return Ok(false);
                };
                let next_mode = match idx {
                    1 => DirectoryViewMode::Map,
                    2 => DirectoryViewMode::People,
                    3 => DirectoryViewMode::Stories,
                    _ => DirectoryViewMode::Grid,
                };
                if next_mode == self.directory_view_mode {
                    return Ok(false);
                }
                if self.directory_view_mode == DirectoryViewMode::Stories
                    && next_mode != DirectoryViewMode::Stories
                {
                    if !self.close_story_studio(false)? {
                        self.sync_stories_chrome()?;
                        self.update_header()?;
                        return Ok(true);
                    }
                    self.story_open_seq = self.story_open_seq.wrapping_add(1);
                    self.story_create_seq = self.story_create_seq.wrapping_add(1);
                    self.story_create_in_flight = false;
                    self.scheduler.clear_scope(STORY_PICKER_SCOPE);
                    self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                }
                self.directory_view_mode = next_mode;
                if matches!(self.main_view, MainView::Image(_)) {
                    let dir = self.selected_dir_path();
                    self.main_view = MainView::Dir(dir, ImageSelection::default());
                }
                let _ = self.tooltip_popover.hide();
                let _ = self.map_popover.hide();
                if self.directory_view_mode == DirectoryViewMode::Map {
                    self.sync_map_photos();
                    self.schedule_map_render();
                    let _ = self.workspace_canvas.set_cursor(CursorShape::OpenHand);
                } else {
                    self.map_state.cancel_in_flight();
                    self.scheduler.clear_scope(controller::MAP_CARD_SCOPE);
                    let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
                }
                if self.directory_view_mode != DirectoryViewMode::Grid {
                    self.cancel_grid_hold_preview();
                    self.scheduler.clear_scope(GRID_SCOPE);
                    self.scheduler.clear_scope(NEAR_GRID_SCOPE);
                    self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
                    self.scheduler
                        .clear_scope(controller::FOCUSED_PREFETCH_SCOPE);
                    self.scheduler.clear_scope(controller::TRIAGE_SCOPE);
                }
                if self.directory_view_mode == DirectoryViewMode::People {
                    self.load_people_overview();
                    self.sync_people_accessibility();
                } else {
                    self.scheduler.clear_scope(PEOPLE_SCOPE);
                }
                if self.directory_view_mode == DirectoryViewMode::Stories {
                    self.load_stories_index();
                } else {
                    self.scheduler.clear_scope(STORY_PICKER_SCOPE);
                    self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                }
                self.update_header()?;
                self.sync_people_chrome()?;
                self.sync_import_chrome()?;
                self.sync_stories_chrome()?;
                Ok(true)
            }
            AppMessage::ToggleDeveloped => {
                self.developed = self.developed_btn.is_checked()?;
                self.cancel_ensure_thumbnails();
                self.menu_bar
                    .emit(RekeszMenuMessage::SetDevelopedChecked(self.developed))
                    .await?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::QuickAddSelection => {
                let dir = self.selected_dir_path();
                let existing = self.current_dir_selections().to_vec();
                let name = auto_selection_name(&existing);
                let images = self.visible_grid_images();
                let members: Vec<PathBuf> = match &self.main_view {
                    MainView::Dir(_, sel) => sel
                        .indices
                        .iter()
                        .filter_map(|&idx| images.get(idx).cloned())
                        .collect(),
                    MainView::Image(_) => Vec::new(),
                };
                let created_at = chrono::Utc::now().to_rfc3339();
                self.selections_by_dir
                    .entry(dir)
                    .or_default()
                    .push(AlbumSelection {
                        name: name.clone(),
                        members,
                        created_at,
                    });
                self.cancel_grid_hold_preview();
                self.selection_mode = GridSelectionMode::Editor { name };
                self.persist_current_dir_selections();
                self.sync_grid_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::ToggleJobQueue => {
                self.show_job_queue = self.job_queue_btn.is_checked()?;
                self.activity_title_label.set_visible(self.show_job_queue)?;
                self.activity_pause_btn.set_visible(self.show_job_queue)?;
                self.activity_cancel_btn.set_visible(self.show_job_queue)?;
                self.activity_canvas.set_visible(self.show_job_queue)?;
                self.menu_bar
                    .emit(RekeszMenuMessage::SetJobQueueChecked(self.show_job_queue))
                    .await?;
                Ok(true)
            }
            AppMessage::ActivityPauseToggled => {
                let paused = self.activity_pause_btn.is_checked()?;
                if paused {
                    if self.maintenance_pause_guard.is_none() {
                        self.maintenance_pause_guard =
                            Some(self.maintenance_admission.begin_foreground_activity());
                    }
                    self.activity_pause_btn.set_text("Resume")?;
                } else {
                    self.maintenance_pause_guard = None;
                    self.activity_pause_btn.set_text("Pause")?;
                }
                Ok(true)
            }
            AppMessage::ActivityCancelTasks => {
                if self.tree_dir_index_loading {
                    self.invalidate_tree_dir_index();
                }
                if self.recursive_in_flight {
                    self.recursive_gen = self.recursive_gen.wrapping_add(1);
                    if let Some(prev) = self.recursive_cancel.take() {
                        prev.store(true, Ordering::Release);
                        self.broker.notify_pool(ResourceKind::DiskIo);
                    }
                    self.recursive_in_flight = false;
                }
                if self.selection_members_cancel.is_some() {
                    self.selection_members_gen = self.selection_members_gen.wrapping_add(1);
                    if let Some(prev) = self.selection_members_cancel.take() {
                        prev.store(true, Ordering::Release);
                        self.broker.notify_pool(ResourceKind::DiskIo);
                    }
                }
                if self.story_picker_cancel.is_some() {
                    self.story_picker_load_seq = self.story_picker_load_seq.wrapping_add(1);
                    if let Some(prev) = self.story_picker_cancel.take() {
                        prev.store(true, Ordering::Release);
                        self.broker.notify_pool(ResourceKind::DiskIo);
                    }
                }
                if self.ensure_thumbnails_scan.is_some() || self.ensure_thumbnails_job.is_some() {
                    self.cancel_ensure_thumbnails();
                    self.status_label.set_text("Thumbnail caching cancelled.")?;
                }
                for task in self.broker.tracked_tasks() {
                    if task.cancellable && !task.cancelled {
                        self.broker.cancel_tracked_task(task.id);
                    }
                }
                Ok(true)
            }
            AppMessage::SplitterMoved(pos) => {
                self.sidebar_width = pos;
                Ok(true)
            }
            AppMessage::TreeFilterChanged => {
                let next = self.tree_filter_edit.text()?;
                if next == self.tree_filter_query {
                    return Ok(false);
                }
                let was_filtered = !self.tree_filter_query.trim().is_empty();
                let now_filtered = !next.trim().is_empty();
                self.tree_filter_query = next;
                if now_filtered {
                    self.request_tree_dir_index();
                }
                self.rebuild_tree()?;
                // If the user opened a deeply nested folder while filtered and
                // then cleared the filter, reveal it cleanly in the full tree.
                if was_filtered
                    && !now_filtered
                    && !self
                        .tree_lookup
                        .borrow()
                        .node_to_tree
                        .contains_key(&self.selected)
                {
                    self.scroll_to_selected_tree_node()?;
                }
                Ok(false)
            }
            AppMessage::TreeDirIndexLoaded {
                generation,
                dirs,
                cancelled,
            } => {
                if generation == self.tree_dir_index_gen {
                    self.tree_dir_index_loading = false;
                    if !cancelled {
                        self.tree_dir_index = Some(dirs);
                        if !self.tree_filter_query.trim().is_empty() {
                            self.rebuild_tree()?;
                        }
                    }
                }
                Ok(false)
            }
            AppMessage::TreeScrollToSelected => {
                self.scroll_to_selected_tree_node()?;
                Ok(false)
            }
            AppMessage::TreeImportClicked => {
                self.enter_import_mode()?;
                Ok(true)
            }
            AppMessage::TreeCollapseAll => {
                let root = self.model.root();
                if !self.tree_filter_query.trim().is_empty() {
                    // While filtered, collapse visible sub-branches without
                    // wiping the user's saved unfiltered expansion set.
                    let to_collapse: Vec<TreeNodeId> = {
                        let lookup = self.tree_lookup.borrow();
                        let root_tid = lookup.node_to_tree.get(&root).copied();
                        lookup
                            .tree_expandable
                            .iter()
                            .filter(|&(&tid, &exp)| exp && Some(tid) != root_tid)
                            .map(|(&tid, _)| tid)
                            .collect()
                    };
                    for tid in to_collapse {
                        let _ = self.album_tree.collapse(tid);
                    }
                    return Ok(false);
                }
                let to_collapse: Vec<TreeNodeId> = {
                    let lookup = self.tree_lookup.borrow();
                    let mut ids: Vec<TreeNodeId> = self
                        .expanded
                        .iter()
                        .filter(|&&node| node != root && node != HIDDEN_NODE)
                        .filter_map(|node| lookup.node_to_tree.get(node).copied())
                        .collect();
                    if self.expanded.contains(&HIDDEN_NODE)
                        && let Some(hidden_tid) = lookup.hidden_container
                    {
                        ids.push(hidden_tid);
                    }
                    ids
                };
                self.expanded.retain(|&node| node == root);
                self.pending_expand_paths.clear();
                for tid in to_collapse {
                    let _ = self.album_tree.collapse(tid);
                }
                Ok(false)
            }
            AppMessage::TreeSelect(tree_id) => {
                let node = tree_id
                    .and_then(|id| self.tree_lookup.borrow().tree_to_node.get(&id).copied())
                    .filter(|n| *n != HIDDEN_NODE);
                if let Some(node) = node {
                    self.pending_target = None;
                    self.selected = node;
                    let path = self.model.node(node).path.to_path_buf();
                    self.cancel_grid_hold_preview();
                    self.selection_mode = GridSelectionMode::Default;
                    self.clear_recursive_grid();
                    self.clear_selection_members_state();
                    self.grid_scroll_y = 0.0;
                    self.hovered_tile_index = None;
                    let _ = self.tooltip_popover.hide();
                    self.main_view = MainView::Dir(path, ImageSelection::default());
                    if self.model.loaded(node).is_none() {
                        self.request_directory_load(node);
                    } else {
                        self.refresh_story_usage_async();
                    }
                    self.update_header()?;
                }
                Ok(true)
            }
            AppMessage::TreeExpand(tree_id) => {
                if !self.tree_filter_query.trim().is_empty() {
                    return Ok(false);
                }
                let node = self
                    .tree_lookup
                    .borrow()
                    .tree_to_node
                    .get(&tree_id)
                    .copied();
                if let Some(node) = node {
                    self.expanded.insert(node);
                    if node != HIDDEN_NODE && self.model.loaded(node).is_none() {
                        self.request_directory_load(node);
                    }
                }
                Ok(true)
            }
            AppMessage::TreeCollapse(tree_id) => {
                if !self.tree_filter_query.trim().is_empty() {
                    return Ok(false);
                }
                let node = self
                    .tree_lookup
                    .borrow()
                    .tree_to_node
                    .get(&tree_id)
                    .copied();
                if let Some(node) = node {
                    self.expanded.remove(&node);
                    if node != HIDDEN_NODE {
                        let collapsed_path = self.model.node(node).path.to_path_buf();
                        self.pending_expand_paths
                            .retain(|p| !p.starts_with(&collapsed_path));
                        if self
                            .pending_target
                            .as_ref()
                            .is_some_and(|t| t.path.starts_with(&collapsed_path))
                        {
                            self.pending_target = None;
                        }
                    }
                }
                Ok(false)
            }
            AppMessage::TreeContextMenu(tree_id, pos) => {
                let node = tree_id
                    .and_then(|id| self.tree_lookup.borrow().tree_to_node.get(&id).copied())
                    .filter(|n| *n != HIDDEN_NODE);
                self.context_target_node = node;
                if let Some(node) = node {
                    let is_root = node == self.model.root();
                    let path = self.model.node(node).path.to_path_buf();
                    let is_hidden = self.hidden_subtrees.contains(&path);
                    self.ctx_rename
                        .set_enabled(!is_root && !is_hidden && !self.album_move_in_flight)?;
                    self.ctx_move_to
                        .set_enabled(!is_root && !is_hidden && !self.album_move_in_flight)?;
                    self.ctx_toggle_hide.set_enabled(!is_root)?;
                    self.ctx_toggle_hide.set_text(if is_hidden {
                        "Show Folder"
                    } else {
                        "Hide Folder"
                    })?;
                    self.ctx_ensure_thumbnails
                        .set_enabled(!self.album_move_in_flight)?;
                    self.tree_context_menu
                        .popup_on_widget(&self.album_tree, pos)?;
                }
                Ok(false)
            }
            AppMessage::TreeDrop(proposal) => {
                let (source_path, new_parent) = {
                    let lookup = self.tree_lookup.borrow();
                    let Some(src) = lookup.tree_to_path.get(&proposal.source).cloned() else {
                        return Ok(false);
                    };
                    let Some(target_id) = proposal.target else {
                        return Ok(false);
                    };
                    let Some(target_path) = lookup.tree_to_path.get(&target_id).cloned() else {
                        return Ok(false);
                    };
                    let parent = match proposal.position {
                        DropPosition::Into => target_path,
                        DropPosition::Before | DropPosition::After => {
                            target_path.parent().unwrap_or(&lookup.root).to_path_buf()
                        }
                    };
                    (src, parent)
                };
                self.confirm_and_move_album(source_path, new_parent).await
            }
            AppMessage::TreeKeyDown(ev) => {
                if ev.code == KeyCode::F(2) && ev.modifiers.is_empty() {
                    let album = self.selected_dir_path();
                    return self.prompt_and_rename_album(album).await;
                }
                Ok(false)
            }
            AppMessage::CtxCopyPath => {
                if let Some(node) = self.context_target_node {
                    let path = self.model.node(node).path.to_string_lossy().into_owned();
                    let _ = Clipboard::set_text(&path).await;
                }
                Ok(false)
            }
            AppMessage::CtxRename => {
                if let Some(node) = self.context_target_node {
                    let album = self.model.node(node).path.to_path_buf();
                    return self.prompt_and_rename_album(album).await;
                }
                Ok(false)
            }
            AppMessage::CtxMoveTo => {
                if let Some(node) = self.context_target_node {
                    let album = self.model.node(node).path.to_path_buf();
                    return self.prompt_and_pick_move_destination(album).await;
                }
                Ok(false)
            }
            AppMessage::CtxToggleHide => {
                if let Some(node) = self.context_target_node
                    && node != self.model.root()
                {
                    let path = self.model.node(node).path.to_path_buf();
                    if !self.hidden_subtrees.remove(&path) {
                        self.hidden_subtrees.insert(path);
                    }
                    let root = self.settings.root.clone();
                    let to_save = self.hidden_subtrees.clone();
                    spawn_blocking_msg(self.async_bridge.sender(), move || {
                        let _ = catalog::save_hidden_subtrees(&root, &to_save);
                        AppMessage::Redraw
                    });
                    self.rebuild_tree()?;
                }
                Ok(true)
            }
            AppMessage::CtxEnsureThumbnails => {
                if let Some(node) = self.context_target_node {
                    let dir = self.model.node(node).path.to_path_buf();
                    self.start_ensure_thumbnails(dir);
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::EnsureThumbnailsProgress { seq, label } => {
                if seq != self.ensure_thumbnails_seq {
                    return Ok(false);
                }
                if let Some(scan) = self.ensure_thumbnails_scan.as_ref() {
                    scan.task_guard.set_label(label.clone());
                    self.work.activities.insert(scan.work_id, label.clone());
                    self.status_label.set_text(label)?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::EnsureThumbnailsPlanned { seq, result } => {
                if seq != self.ensure_thumbnails_seq {
                    return Ok(false);
                }
                let Some(scan) = self.ensure_thumbnails_scan.take() else {
                    return Ok(false);
                };
                if scan.cancelled.load(Ordering::Acquire) {
                    self.work.finish(scan.work_id);
                    self.status_label.set_text("Thumbnail caching cancelled.")?;
                    return Ok(true);
                }
                match result {
                    Err(err) => {
                        self.work.finish(scan.work_id);
                        self.status_label.set_text(format!(
                            "Could not scan “{}” for thumbnails: {err}",
                            scan.folder_name
                        ))?;
                        Ok(true)
                    }
                    Ok(plan) => {
                        if self.render_pipeline.disk_cache_clear_count() != plan.initial_clears {
                            self.work.finish(scan.work_id);
                            self.status_label.set_text(
                                "Thumbnail caching stopped because the render cache was cleared.",
                            )?;
                            return Ok(true);
                        }
                        // Re-evaluate against the live cache limit in case the
                        // user opened Settings while scanning was in flight.
                        let assessment = plan
                            .assessment
                            .with_cache_limit(self.render_pipeline.disk_cache_max_bytes());
                        if assessment.total_images == 0 {
                            self.work.finish(scan.work_id);
                            self.status_label
                                .set_text(format!("No photos found in “{}”.", scan.folder_name))?;
                            return Ok(true);
                        }
                        if !assessment.fits() {
                            let root_dir = scan.root_dir.clone();
                            let folder_name = scan.folder_name.clone();
                            self.work.finish(scan.work_id);
                            drop(scan);
                            return self
                                .handle_ensure_thumbnails_cache_too_small(
                                    root_dir,
                                    folder_name,
                                    assessment,
                                    false,
                                )
                                .await;
                        }
                        if plan.missing_targets.is_empty() {
                            self.work.finish(scan.work_id);
                            self.status_label.set_text(format!(
                                "All {} for “{}” are already cached.",
                                thumbnail_count_label(assessment.total_images),
                                scan.folder_name
                            ))?;
                            return Ok(true);
                        }
                        let total_missing = plan.missing_targets.len();
                        let job_cancel = Arc::new(AtomicBool::new(false));
                        let folder_name = scan.folder_name.clone();
                        let work_id = scan.work_id;
                        drop(scan);
                        self.ensure_thumbnails_job = Some(EnsureThumbnailsJobState {
                            seq,
                            root_dir: plan.root_dir,
                            folder_name: folder_name.clone(),
                            variant: plan.variant,
                            total_images: assessment.total_images,
                            total_missing,
                            completed_missing: 0,
                            failed_count: 0,
                            measured_count: plan.already_cached_targets.len(),
                            measured_bytes: assessment.cached_bytes,
                            initial_evictions: plan.initial_evictions,
                            initial_clears: plan.initial_clears,
                            next_rank: 0,
                            verified_targets: plan.already_cached_targets,
                            pending_targets: VecDeque::from(plan.missing_targets),
                            in_flight_keys: HashSet::new(),
                            unverified_succeeded: Vec::new(),
                            verification_in_flight: false,
                            final_verified: false,
                            retried_keys: HashSet::new(),
                            cancelled: job_cancel.clone(),
                            task_guard: self.broker.track_task(
                                TrackedTaskKind::EnsureThumbnails,
                                format!("Ensuring thumbnails for “{folder_name}”…"),
                                TaskPriority::Speculative,
                                TrackedTaskStatus::Running,
                                Some(job_cancel),
                            ),
                            work_id,
                        });
                        self.top_up_ensure_thumbnails_window()?;
                        self.maybe_advance_ensure_thumbnails_verification()?;
                        Ok(true)
                    }
                }
            }
            AppMessage::EnsureThumbnailItemFinished {
                seq,
                key,
                target,
                succeeded,
                cancelled,
            } => {
                if seq != self.ensure_thumbnails_seq {
                    return Ok(false);
                }
                let Some(job) = self.ensure_thumbnails_job.as_mut() else {
                    return Ok(false);
                };
                if job.cancelled.load(Ordering::Acquire) {
                    self.cancel_ensure_thumbnails();
                    self.status_label.set_text("Thumbnail caching cancelled.")?;
                    return Ok(true);
                }
                job.in_flight_keys.remove(&key);
                if succeeded {
                    job.unverified_succeeded.push(target);
                    job.completed_missing += 1;
                } else if cancelled {
                    // This job itself was not cancelled, yet the subscription
                    // reported cancellation (e.g. scheduler preemption). Retry
                    // once before counting it as failed so progress never stalls.
                    let retry_key = (
                        target.display_path.clone(),
                        target.variant,
                        target.render_identity,
                    );
                    if job.retried_keys.insert(retry_key) {
                        job.pending_targets.push_back(target);
                    } else {
                        job.failed_count += 1;
                        job.completed_missing += 1;
                    }
                } else {
                    job.failed_count += 1;
                    job.completed_missing += 1;
                }
                let label = format!(
                    "Ensuring thumbnails for “{}” ({}/{})…",
                    job.folder_name, job.completed_missing, job.total_missing
                );
                job.task_guard.set_label(label.clone());
                self.work.activities.insert(job.work_id, label.clone());
                let _ = self.status_label.set_text(&label);

                // Immediately refill the freed sliding-window slot so all
                // workers stay busy without waiting for slow stragglers.
                self.top_up_ensure_thumbnails_window()?;
                self.maybe_advance_ensure_thumbnails_verification()?;
                Ok(true)
            }
            AppMessage::EnsureThumbnailsBatchVerified {
                seq,
                batch_targets,
                is_final,
                outcome,
            } => {
                if seq != self.ensure_thumbnails_seq {
                    return Ok(false);
                }
                let Some(job) = self.ensure_thumbnails_job.as_mut() else {
                    return Ok(false);
                };
                job.verification_in_flight = false;
                if job.cancelled.load(Ordering::Acquire) {
                    self.cancel_ensure_thumbnails();
                    self.status_label.set_text("Thumbnail caching cancelled.")?;
                    return Ok(true);
                }
                match outcome {
                    BatchVerificationOutcome::Cancelled => {
                        self.cancel_ensure_thumbnails();
                        self.status_label.set_text("Thumbnail caching cancelled.")?;
                        Ok(true)
                    }
                    BatchVerificationOutcome::CacheCleared => {
                        self.cancel_ensure_thumbnails();
                        self.status_label.set_text(
                            "Thumbnail caching stopped because the render cache was cleared.",
                        )?;
                        Ok(true)
                    }
                    BatchVerificationOutcome::CacheTooSmall {
                        assessment,
                        evicted,
                    } => {
                        let live_assessment = assessment
                            .with_cache_limit(self.render_pipeline.disk_cache_max_bytes());
                        if !evicted && live_assessment.fits() {
                            if let Some(job) = self.ensure_thumbnails_job.as_mut() {
                                // Re-verify this batch under the enlarged budget so
                                // measured sizes, vanished files, and unpersisted
                                // writes are still accounted for accurately.
                                let mut requeued = batch_targets;
                                requeued.append(&mut job.unverified_succeeded);
                                job.unverified_succeeded = requeued;
                            }
                            self.top_up_ensure_thumbnails_window()?;
                            self.maybe_advance_ensure_thumbnails_verification()?;
                            return Ok(true);
                        }
                        let job = self.ensure_thumbnails_job.take().unwrap();
                        let root_dir = job.root_dir.clone();
                        let folder_name = job.folder_name.clone();
                        self.scheduler.clear_scope(ENSURE_THUMBNAILS_SCOPE);
                        self.work.finish(job.work_id);
                        drop(job);
                        self.handle_ensure_thumbnails_cache_too_small(
                            root_dir,
                            folder_name,
                            live_assessment,
                            evicted,
                        )
                        .await
                    }
                    BatchVerificationOutcome::Ok {
                        measured_count,
                        measured_bytes,
                        persisted_targets,
                        unpersisted_targets,
                        vanished_count,
                    } => {
                        if let Some(job) = self.ensure_thumbnails_job.as_mut() {
                            job.measured_count = measured_count;
                            job.measured_bytes = measured_bytes;
                            job.total_images = job.total_images.saturating_sub(vanished_count);
                            job.verified_targets.extend(persisted_targets);
                            if !unpersisted_targets.is_empty() {
                                let unpersisted_keys: HashSet<_> = unpersisted_targets
                                    .iter()
                                    .map(|t| (t.display_path.clone(), t.variant, t.render_identity))
                                    .collect();
                                job.verified_targets.retain(|t| {
                                    !unpersisted_keys.contains(&(
                                        t.display_path.clone(),
                                        t.variant,
                                        t.render_identity,
                                    ))
                                });
                            }
                            for target in unpersisted_targets {
                                let key = (
                                    target.display_path.clone(),
                                    target.variant,
                                    target.render_identity,
                                );
                                if job.retried_keys.insert(key) {
                                    job.total_missing += 1;
                                    job.pending_targets.push_back(target);
                                } else {
                                    job.failed_count += 1;
                                }
                            }
                            if is_final
                                && job.in_flight_keys.is_empty()
                                && job.pending_targets.is_empty()
                                && job.unverified_succeeded.is_empty()
                            {
                                job.final_verified = true;
                            }
                        }
                        self.top_up_ensure_thumbnails_window()?;
                        self.maybe_advance_ensure_thumbnails_verification()?;
                        Ok(true)
                    }
                }
            }
            AppMessage::CtxExport => {
                if let Some(node) = self.context_target_node
                    && let Some(loaded) = self.model.loaded(node)
                {
                    let dir_name = path_display_name(&self.model.node(node).path);
                    let sources: Vec<(PathBuf, Option<SystemTime>)> = loaded
                        .images
                        .iter()
                        .map(|p| (p.clone(), self.capture_times.get(p).copied()))
                        .collect();
                    let label = format!("{} from {dir_name}", photo_count_label(sources.len()));
                    return self.launch_export_dialog(sources, label).await;
                }
                Ok(false)
            }
            AppMessage::CtxDraftStory => {
                if let Some(node) = self.context_target_node {
                    let dir_path = self.model.node(node).path.to_path_buf();
                    let default_title = path_display_name(&dir_path);
                    let (images, scan_dir) = if let Some(loaded) = self.model.loaded(node) {
                        (loaded.images.clone(), None)
                    } else {
                        (Vec::new(), Some(dir_path.clone()))
                    };
                    let sources = vec![stories::StorySource {
                        directory: dir_path,
                        default_selection_name: None,
                    }];
                    return self
                        .launch_story_draft_dialog(images, scan_dir, default_title, sources)
                        .await;
                }
                Ok(false)
            }

            // Grid banner & selections bar
            AppMessage::GridBannerAction => {
                self.cancel_grid_hold_preview();
                if let GridSelectionMode::Editor { name } = &self.selection_mode {
                    self.selection_mode = GridSelectionMode::Viewer { name: name.clone() };
                    self.maybe_request_selection_members();
                } else if self.person_filter.is_some() {
                    self.person_filter = None;
                } else if self.recursive_images.is_some() {
                    let old_visible = self.visible_grid_images();
                    self.hovered_tile_index = None;
                    self.hover_tooltip_gen = self.hover_tooltip_gen.wrapping_add(1);
                    self.active_grid_tooltip = None;
                    let _ = self.tooltip_popover.hide();
                    self.clear_recursive_grid();
                    if matches!(self.selection_mode, GridSelectionMode::Viewer { .. })
                        && self.visible_grid_images().is_empty()
                    {
                        self.selection_mode = GridSelectionMode::Default;
                    }
                    let new_visible = self.visible_grid_images();
                    if let MainView::Dir(_, sel) = &mut self.main_view {
                        *sel = remap_image_selection_to_paths(sel, &old_visible, &new_visible);
                    }
                    self.grid_scroll_y = 0.0;
                    self.maybe_request_selection_members();
                    self.refresh_story_usage_async();
                }
                self.update_header()?;
                Ok(true)
            }
            AppMessage::GridApplyCaptureOrder => {
                let dismissed = self.cancel_grid_hold_preview();
                if self.apply_pending_capture_order() {
                    self.update_header()?;
                    return Ok(true);
                }
                if dismissed {
                    self.repaint_workspace_overlay(sender)?;
                }
                Ok(false)
            }
            AppMessage::SelAllClicked => {
                self.cancel_grid_hold_preview();
                self.clear_selection_members_state();
                self.selection_mode = GridSelectionMode::Default;
                self.grid_scroll_y = 0.0;
                self.refresh_story_usage_async();
                self.update_header()?;
                Ok(true)
            }
            AppMessage::SelChipClicked(index) => {
                self.cancel_grid_hold_preview();
                if let Some(sel) = self.current_dir_selections().get(index) {
                    let name = sel.name.clone();
                    self.selection_mode = GridSelectionMode::Viewer { name };
                    if let MainView::Dir(_, img_sel) = &mut self.main_view {
                        *img_sel = ImageSelection::default();
                    }
                    self.grid_scroll_y = 0.0;
                    self.maybe_request_selection_members();
                    self.refresh_story_usage_async();
                    self.update_header()?;
                }
                Ok(true)
            }
            AppMessage::SelMoreClicked => {
                let dismissed = self.cancel_grid_hold_preview();
                let selections = self.current_dir_selections().to_vec();
                self.sel_popover_list.clear()?;
                for sel in &selections {
                    self.sel_popover_list
                        .push(format!("{} ({})", sel.name, sel.members.len()))?;
                }
                if !selections.is_empty() {
                    let _ = self.sel_popover_list.set_selected(0, true);
                }
                let pop_size = Size::new(260.0, 220.0);
                let mut btns = layout! {
                    Grid::from_str("1*,1*", "auto,auto").unwrap(),
                    self.sel_popover_filter_btn => { column: 0, row: 0, margin: Margin::new_all_same(3.0) },
                    self.sel_popover_edit_btn => { column: 1, row: 0, margin: Margin::new_all_same(3.0) },
                    self.sel_popover_rename_btn => { column: 0, row: 1, margin: Margin::new_all_same(3.0) },
                    self.sel_popover_delete_btn => { column: 1, row: 1, margin: Margin::new_all_same(3.0) },
                };
                let mut layout_pop = layout! {
                    Grid::from_str("1*", "1*,auto").unwrap(),
                    self.sel_popover_list => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(8.0, 8.0, 8.0, 4.0) },
                    btns => { column: 0, row: 1, margin: ui::margin_ltrb(5.0, 2.0, 5.0, 6.0) },
                };
                layout_pop.set_size(pop_size)?;
                let btn_size = self.sel_more_btn.size()?;
                self.sel_popover.show_anchored(
                    &self.sel_more_btn,
                    Rect::new(Point::zero(), btn_size),
                    PopoverEdge::Bottom,
                    pop_size,
                )?;
                if dismissed {
                    self.repaint_workspace_overlay(sender)?;
                }
                Ok(false)
            }
            AppMessage::SelEditToggled => {
                self.cancel_grid_hold_preview();
                let checked = self.sel_edit_btn.is_checked()?;
                match &self.selection_mode {
                    GridSelectionMode::Viewer { name } if checked => {
                        self.selection_mode = GridSelectionMode::Editor { name: name.clone() };
                        self.clear_selection_members_state();
                    }
                    GridSelectionMode::Editor { name } if !checked => {
                        self.selection_mode = GridSelectionMode::Viewer { name: name.clone() };
                        self.maybe_request_selection_members();
                    }
                    _ => {}
                }
                self.update_header()?;
                Ok(true)
            }
            AppMessage::SelNewClicked => {
                self.cancel_grid_hold_preview();
                let existing = self.current_dir_selections().to_vec();
                let suggested = auto_selection_name(&existing);
                let init = SelectionCrudInit {
                    owner: self.window.as_window(),
                    mode: SelectionCrudMode::Create {
                        suggested_name: suggested,
                    },
                    existing,
                };
                if let SelectionCrudResult::Created(name) =
                    SelectionCrudDialog::run_until_event(init).await?
                {
                    let dir = self.selected_dir_path();
                    // Pre-populate with currently selected photos in grid if any.
                    let images = self.visible_grid_images();
                    let initial_members: Vec<PathBuf> = match &self.main_view {
                        MainView::Dir(_, sel) => sel
                            .indices
                            .iter()
                            .filter_map(|&idx| images.get(idx).cloned())
                            .collect(),
                        MainView::Image(_) => Vec::new(),
                    };
                    let created_at = chrono::Utc::now().to_rfc3339();
                    self.selections_by_dir
                        .entry(dir)
                        .or_default()
                        .push(AlbumSelection {
                            name: name.clone(),
                            members: initial_members,
                            created_at,
                        });
                    self.selection_mode = GridSelectionMode::Editor { name };
                    self.persist_current_dir_selections();
                    self.update_header()?;
                }
                Ok(true)
            }
            AppMessage::SelPopoverFilter => {
                self.cancel_grid_hold_preview();
                if let Some(name) = self.selected_popover_selection_name() {
                    self.selection_mode = GridSelectionMode::Viewer { name };
                    if let MainView::Dir(_, img_sel) = &mut self.main_view {
                        *img_sel = ImageSelection::default();
                    }
                    self.grid_scroll_y = 0.0;
                    let _ = self.sel_popover.hide();
                    self.maybe_request_selection_members();
                    self.refresh_story_usage_async();
                    self.update_header()?;
                }
                Ok(true)
            }
            AppMessage::SelPopoverEdit => {
                self.cancel_grid_hold_preview();
                if let Some(name) = self.selected_popover_selection_name() {
                    self.clear_selection_members_state();
                    self.selection_mode = GridSelectionMode::Editor { name };
                    let _ = self.sel_popover.hide();
                    self.update_header()?;
                }
                Ok(true)
            }
            AppMessage::SelPopoverRename => {
                let dismissed = self.cancel_grid_hold_preview();
                let Some(current_name) = self.selected_popover_selection_name() else {
                    if dismissed {
                        self.repaint_workspace_overlay(sender)?;
                    }
                    return Ok(false);
                };
                let _ = self.sel_popover.hide();
                let existing = self.current_dir_selections().to_vec();
                let init = SelectionCrudInit {
                    owner: self.window.as_window(),
                    mode: SelectionCrudMode::Rename {
                        current_name: current_name.clone(),
                    },
                    existing,
                };
                if let SelectionCrudResult::Renamed { old_name, new_name } =
                    SelectionCrudDialog::run_until_event(init).await?
                {
                    let dir = self.selected_dir_path();
                    if let Some(list) = self.selections_by_dir.get_mut(&dir)
                        && let Some(sel) = list.iter_mut().find(|s| s.name == old_name)
                    {
                        sel.name = new_name.clone();
                    }
                    match &mut self.selection_mode {
                        GridSelectionMode::Viewer { name: n }
                        | GridSelectionMode::Editor { name: n }
                            if n == &old_name =>
                        {
                            *n = new_name.clone();
                        }
                        _ => {}
                    }
                    if let Some((_, n, _)) = &mut self.selection_viewer_order
                        && n == &old_name
                    {
                        *n = new_name;
                    }
                    self.persist_current_dir_selections();
                    self.update_header()?;
                }
                Ok(true)
            }
            AppMessage::SelPopoverDelete => {
                let dismissed = self.cancel_grid_hold_preview();
                let Some(name) = self.selected_popover_selection_name() else {
                    if dismissed {
                        self.repaint_workspace_overlay(sender)?;
                    }
                    return Ok(false);
                };
                let _ = self.sel_popover.hide();
                let existing = self.current_dir_selections().to_vec();
                let member_count = existing
                    .iter()
                    .find(|s| s.name == name)
                    .map_or(0, |s| s.members.len());
                let init = SelectionCrudInit {
                    owner: self.window.as_window(),
                    mode: SelectionCrudMode::Delete {
                        name: name.clone(),
                        member_count,
                    },
                    existing,
                };
                if let SelectionCrudResult::Deleted(deleted) =
                    SelectionCrudDialog::run_until_event(init).await?
                {
                    let dir = self.selected_dir_path();
                    if let Some(list) = self.selections_by_dir.get_mut(&dir) {
                        list.retain(|s| s.name != deleted);
                    }
                    if matches!(
                        &self.selection_mode,
                        GridSelectionMode::Viewer { name: n } | GridSelectionMode::Editor { name: n }
                            if n == &deleted
                    ) {
                        self.cancel_grid_hold_preview();
                        self.clear_selection_members_state();
                        self.selection_mode = GridSelectionMode::Default;
                    }
                    self.persist_current_dir_selections();
                    self.update_header()?;
                }
                Ok(true)
            }
            AppMessage::GridScrollBarChanged => {
                self.cancel_grid_hold_preview();
                let pos = self.grid_scrollbar.pos()? as f64;
                if self.directory_view_mode == DirectoryViewMode::Import {
                    self.import_state.scroll_y = pos;
                } else {
                    self.grid_scroll_y = pos;
                }
                let _ = self.tooltip_popover.hide();
                Ok(true)
            }

            // Grid & single-image viewer canvas mouse & keyboard interaction
            AppMessage::CanvasMouseDown(ev) => {
                let _ = self.workspace_canvas.focus();
                let _ = self.tooltip_popover.hide();
                let dismissed_stale_preview = self.cancel_grid_hold_preview();
                if dismissed_stale_preview {
                    self.repaint_workspace_overlay(sender)?;
                    return Ok(false);
                }
                if ev.button != MouseButton::Left {
                    return Ok(false);
                }

                // Single-image viewer interaction
                if self.directory_view_mode == DirectoryViewMode::Grid
                    && let MainView::Image(state) = &self.main_view
                {
                    if state.zoom == ZoomLevel::ActualSize {
                        self.viewer_pan_drag = Some((ev.pos, state.pan, false));
                        let _ = self.workspace_canvas.set_mouse_capture(true);
                        let _ = self.workspace_canvas.set_cursor(CursorShape::ClosedHand);
                        return Ok(false);
                    }
                    if self.show_face_overlays
                        && ev.modifiers.contains(Modifiers::SHIFT)
                        && let Some(rect) = self.viewer_rendered_rect
                        && rect.size.width > 0.0
                        && rect.size.height > 0.0
                    {
                        let nx =
                            ((ev.pos.x - rect.origin.x) / rect.size.width).clamp(0.0, 1.0) as f32;
                        let ny =
                            ((ev.pos.y - rect.origin.y) / rect.size.height).clamp(0.0, 1.0) as f32;
                        self.viewer_draw_face_start = Some([nx, ny]);
                        self.viewer_draw_face_rect = Some([nx, ny, nx, ny]);
                        let _ = self.workspace_canvas.set_mouse_capture(true);
                        let _ = self.workspace_canvas.set_cursor(CursorShape::Crosshair);
                        return Ok(true);
                    }
                    return self.toggle_viewer_zoom();
                }

                // Stories Index & Story Studio canvas interactions
                if self.directory_view_mode == DirectoryViewMode::Stories {
                    if self.story_layout_popover.is_shown().unwrap_or(false)
                        || self.story_layout_popover_state.previewed_layout.is_some()
                    {
                        self.hide_story_layout_popover(true);
                    }
                    if self.story_studio.is_some() {
                        if let Some(hit) = self.stories_canvas.hit_studio(ev.pos).cloned() {
                            match hit {
                                StudioBlockHit::PhotoFullRowBadge {
                                    block_id,
                                    item_index,
                                } => {
                                    if self.commit_pending_story_textbox_edit()?.is_err() {
                                        return Ok(true);
                                    }
                                    if let Some(studio) = self.story_studio.as_mut()
                                        && studio.toggle_photo_full_row(&block_id, item_index)
                                    {
                                        self.refresh_story_preview_and_save();
                                        self.sync_story_block_inspector()?;
                                        self.sync_stories_chrome()?;
                                        self.update_header()?;
                                    }
                                    return Ok(true);
                                }
                                StudioBlockHit::PhotoRemoveBadge {
                                    block_id,
                                    item_index,
                                } => {
                                    if self.commit_pending_story_textbox_edit()?.is_err() {
                                        return Ok(true);
                                    }
                                    if let Some(studio) = self.story_studio.as_mut()
                                        && studio.remove_photo_from_group(&block_id, item_index)
                                    {
                                        self.refresh_story_preview_and_save();
                                        self.sync_story_block_inspector()?;
                                        self.sync_stories_chrome()?;
                                        self.update_header()?;
                                    }
                                    return Ok(true);
                                }
                                StudioBlockHit::PhotoTile {
                                    block_id,
                                    item_index,
                                } => {
                                    if self.commit_pending_story_textbox_edit()?.is_err() {
                                        return Ok(true);
                                    }
                                    if let Some(studio) = self.story_studio.as_mut() {
                                        studio.selected_block_id = Some(block_id.clone());
                                        studio.selected_photo_index = Some(item_index);
                                    }
                                    self.stories_canvas.drag = Some(StoriesDragState {
                                        kind: StoriesDragKind::Photo {
                                            block_id,
                                            item_index,
                                        },
                                        start_pos: ev.pos,
                                        current_pos: ev.pos,
                                        active: false,
                                    });
                                    let _ = self.workspace_canvas.set_mouse_capture(true);
                                    self.sync_story_block_inspector()?;
                                    self.sync_stories_chrome()?;
                                    return Ok(true);
                                }
                                StudioBlockHit::Block(block_id) => {
                                    if self.commit_pending_story_textbox_edit()?.is_err() {
                                        return Ok(true);
                                    }
                                    if let Some(studio) = self.story_studio.as_mut() {
                                        studio.selected_block_id = Some(block_id.clone());
                                        studio.selected_photo_index = None;
                                    }
                                    self.stories_canvas.drag = Some(StoriesDragState {
                                        kind: StoriesDragKind::Block { block_id },
                                        start_pos: ev.pos,
                                        current_pos: ev.pos,
                                        active: false,
                                    });
                                    let _ = self.workspace_canvas.set_mouse_capture(true);
                                    self.sync_story_block_inspector()?;
                                    self.sync_stories_chrome()?;
                                    return Ok(true);
                                }
                            }
                        }
                        return Ok(false);
                    }
                    if let Some(hit) = self.stories_canvas.hit_index(ev.pos).cloned() {
                        match hit {
                            StoriesIndexHit::NewStoryCta => {
                                sender.post(AppMessage::StoriesNew);
                                return Ok(false);
                            }
                            StoriesIndexHit::StoryCard(story_id) => {
                                let now = Instant::now();
                                let is_double_click =
                                    self.last_story_card_click.is_some_and(|(prev_id, prev_t)| {
                                        prev_id == story_id
                                            && now.duration_since(prev_t)
                                                <= Duration::from_millis(450)
                                    });
                                self.last_story_card_click = Some((story_id, now));
                                if is_double_click {
                                    self.last_story_card_click = None;
                                    self.open_story_in_studio(story_id)?;
                                } else {
                                    self.stories_index.selected_story_id = Some(story_id);
                                    self.sync_stories_chrome()?;
                                }
                                return Ok(true);
                            }
                        }
                    }
                    return Ok(false);
                }

                // Map mode pan & pin interaction
                if self.directory_view_mode == DirectoryViewMode::Map
                    && !matches!(self.main_view, MainView::Image(_))
                {
                    if let Some(btn) = self.map_state.hit_test_overlay_button(ev.pos) {
                        let _ = self.map_popover.hide();
                        let vp = (
                            self.map_state.last_viewport.width.round().max(1.0) as u32,
                            self.map_state.last_viewport.height.round().max(1.0) as u32,
                        );
                        let center = (
                            self.map_state.last_viewport.width * 0.5,
                            self.map_state.last_viewport.height * 0.5,
                        );
                        match btn {
                            MapOverlayButton::ZoomIn => {
                                self.map_state.camera =
                                    zoom_map_camera(self.map_state.camera, 1.0, center, vp);
                                self.maybe_prompt_online_map_consent().await?;
                            }
                            MapOverlayButton::ZoomOut => {
                                self.map_state.camera =
                                    zoom_map_camera(self.map_state.camera, -1.0, center, vp);
                            }
                            MapOverlayButton::Fit => {
                                self.map_state.fit_all_or_reset();
                            }
                        }
                        self.schedule_map_render();
                        return Ok(true);
                    }
                    if let Some(hit_idx) = self.map_state.hit_test_marker(ev.pos) {
                        let (marker, pt) = self.map_state.visible_markers[hit_idx].clone();
                        if self.map_state.open_card_for_marker(&marker).is_some() {
                            self.show_map_card_popover(pt)?;
                        }
                        return Ok(true);
                    }
                    let _ = self.map_popover.hide();
                    self.map_state.pan_drag = Some((ev.pos, self.map_state.camera, false));
                    let _ = self.workspace_canvas.set_mouse_capture(true);
                    let _ = self.workspace_canvas.set_cursor(CursorShape::ClosedHand);
                    return Ok(false);
                }

                // Import workspace & flatbed scanner platen interaction
                if self.directory_view_mode == DirectoryViewMode::Import {
                    if self.import_state.is_scanner_active() {
                        if let Some(key) = self.import_state.hit_test_photo(ev.pos) {
                            if !self.import_state.selected_keys.remove(&key) {
                                self.import_state.selected_keys.insert(key);
                            }
                            self.sync_import_chrome()?;
                            return Ok(true);
                        }
                        if self
                            .import_state
                            .platen
                            .on_mouse_down(self.grid_last_viewport, ev.pos)
                        {
                            let _ = self.workspace_canvas.set_mouse_capture(true);
                            return Ok(true);
                        }
                        return Ok(false);
                    }
                    if let Some(key) = self.import_state.hit_test_photo(ev.pos) {
                        if !self.import_state.selected_keys.remove(&key) {
                            self.import_state.selected_keys.insert(key);
                        }
                        self.sync_import_chrome()?;
                        return Ok(true);
                    }
                    return Ok(false);
                }

                // People workspace card / face tile click interaction
                if self.directory_view_mode == DirectoryViewMode::People
                    && !matches!(self.main_view, MainView::Image(_))
                {
                    if let Some(target) = self.people_state.hit_test(ev.pos) {
                        match target {
                            PeopleHitTarget::OpenReviewQueue => {
                                return self
                                    .handle_people_a11y_action(
                                        PeopleAccessibilityAction::OpenReviewQueue,
                                    )
                                    .await;
                            }
                            PeopleHitTarget::OpenUnnamedFaces => {
                                return self
                                    .handle_people_a11y_action(
                                        PeopleAccessibilityAction::OpenUnnamedFaces,
                                    )
                                    .await;
                            }
                            PeopleHitTarget::OpenPerson(pid) => {
                                return self
                                    .handle_people_a11y_action(
                                        PeopleAccessibilityAction::OpenPerson(pid),
                                    )
                                    .await;
                            }
                            PeopleHitTarget::FaceTile(idx) => {
                                let order: Vec<PeopleFaceKey> = self
                                    .people_state
                                    .faces
                                    .iter()
                                    .map(|f| PeopleFaceKey {
                                        face_id: f.face_id,
                                        person_id: f.person_id,
                                    })
                                    .collect();
                                if let Some(&key) = order.get(idx) {
                                    let shift = ev.modifiers.contains(Modifiers::SHIFT);
                                    let toggle = ev.modifiers.contains_primary();
                                    self.people_state
                                        .face_selection
                                        .click(key, &order, shift, toggle);
                                    self.sync_people_accessibility();
                                    return Ok(true);
                                }
                            }
                        }
                    }
                    return Ok(false);
                }

                if !self.is_grid_dir_view() {
                    return Ok(false);
                }
                if let Some(btn_rect) = self.grid_empty_action_rect
                    && btn_rect.contains(ev.pos)
                {
                    self.start_recursive_grid();
                    return Ok(true);
                }
                let images = self.visible_grid_images();
                let metrics = self.grid_last_metrics.unwrap_or_else(|| {
                    GridMetrics::compute(
                        self.grid_last_viewport,
                        images.len(),
                        DEFAULT_THUMBNAIL_WIDTH,
                    )
                });
                let Some(hit) = metrics.hit_test(ev.pos, self.grid_scroll_y, images.len()) else {
                    if let MainView::Dir(_, sel) = &mut self.main_view {
                        *sel = ImageSelection::default();
                    }
                    return Ok(true);
                };

                if let GridSelectionMode::Editor { name } = self.selection_mode.clone() {
                    if let Some(path) = images.get(hit).cloned() {
                        if let MainView::Dir(_, sel) = &mut self.main_view {
                            sel.focused = Some(hit);
                        }
                        self.hover_tooltip_gen = self.hover_tooltip_gen.wrapping_add(1);
                        self.active_grid_tooltip = None;
                        self.grid_hold_gen = self.grid_hold_gen.wrapping_add(1);
                        let generation = self.grid_hold_gen;
                        self.grid_hold_press = Some(GridHoldPress {
                            index: hit,
                            path,
                            selection_name: name,
                            generation,
                            preview_open: false,
                        });
                        let _ = self.workspace_canvas.set_mouse_capture(true);
                        spawn_delayed_msg(
                            self.async_bridge.sender(),
                            HOLD_PREVIEW_DELAY,
                            AppMessage::OpenGridHoldPreview { generation },
                        );
                    }
                    return Ok(true);
                }

                if ev.click_count >= 2 {
                    if let Some(path) = images.get(hit).cloned() {
                        self.open_image_in_viewer(path)?;
                    }
                    return Ok(true);
                }

                if let MainView::Dir(_, sel) = &mut self.main_view {
                    let shift = ev.modifiers.contains(Modifiers::SHIFT);
                    let toggle = ev.modifiers.contains_primary();
                    sel.select(hit, shift, toggle);
                }
                Ok(true)
            }
            AppMessage::CanvasMouseMove(ev) => {
                if let Some((start_pos, start_pan, moved)) = self.viewer_pan_drag {
                    let dx = (ev.pos.x - start_pos.x) as f32;
                    let dy = (ev.pos.y - start_pos.y) as f32;
                    let dragged = moved || dx.hypot(dy) > 4.0;
                    self.viewer_pan_drag = Some((start_pos, start_pan, dragged));
                    if let MainView::Image(state) = &mut self.main_view {
                        let identity = render_identity_for_path(
                            &state.path,
                            self.developed,
                            self.recipes.as_ref(),
                        );
                        let dims = match self.previews.state_for_variant(
                            &state.path,
                            identity,
                            RenderVariant::Full,
                        ) {
                            PreviewState::Loaded(p) => p.metadata.output_dimensions,
                            _ => (1, 1),
                        };
                        let sf = self.scale_factor.max(1.0);
                        let logical_dims = (
                            (f64::from(dims.0) / sf).round() as u32,
                            (f64::from(dims.1) / sf).round() as u32,
                        );
                        state.pan = ImageViewState::clamped_pan(
                            (start_pan.0 + dx, start_pan.1 + dy),
                            logical_dims,
                            (
                                self.grid_last_viewport.width as f32,
                                self.grid_last_viewport.height as f32,
                            ),
                        );
                    }
                    return Ok(true);
                }
                if let Some([sx, sy]) = self.viewer_draw_face_start
                    && let Some(rect) = self.viewer_rendered_rect
                    && rect.size.width > 0.0
                    && rect.size.height > 0.0
                {
                    let nx = ((ev.pos.x - rect.origin.x) / rect.size.width).clamp(0.0, 1.0) as f32;
                    let ny = ((ev.pos.y - rect.origin.y) / rect.size.height).clamp(0.0, 1.0) as f32;
                    self.viewer_draw_face_rect =
                        Some([sx.min(nx), sy.min(ny), sx.max(nx), sy.max(ny)]);
                    return Ok(true);
                }
                if self.directory_view_mode == DirectoryViewMode::Import
                    && self.import_state.is_scanner_active()
                {
                    if self
                        .import_state
                        .platen
                        .on_mouse_move(self.grid_last_viewport, ev.pos)
                    {
                        let _ = self
                            .scan_region_label
                            .set_text(self.import_state.platen.region_mm_label());
                        return Ok(true);
                    }
                    let cursor = self
                        .import_state
                        .platen
                        .cursor_for_pos(self.grid_last_viewport, ev.pos);
                    let _ = self.workspace_canvas.set_cursor(cursor);
                    return Ok(false);
                }
                if let Some((start_pos, start_cam, moved)) = self.map_state.pan_drag {
                    let dx = ev.pos.x - start_pos.x;
                    let dy = ev.pos.y - start_pos.y;
                    let dragged = moved || dx.hypot(dy) > 3.0;
                    self.map_state.pan_drag = Some((start_pos, start_cam, dragged));
                    self.map_state.pan_by_pixels(start_cam, dx, dy);
                    return Ok(true);
                }
                if self.directory_view_mode == DirectoryViewMode::Stories
                    && let Some(drag) = self.stories_canvas.drag.as_mut()
                {
                    let dx = ev.pos.x - drag.start_pos.x;
                    let dy = ev.pos.y - drag.start_pos.y;
                    drag.current_pos = ev.pos;
                    if !drag.active && dx.hypot(dy) >= 5.0 {
                        drag.active = true;
                        let _ = self.workspace_canvas.set_cursor(CursorShape::ClosedHand);
                    }
                    return Ok(drag.active);
                }
                if !self.is_grid_dir_view() {
                    return Ok(false);
                }
                if let Some(press) = &self.grid_hold_press {
                    if press.preview_open {
                        return Ok(false);
                    }
                    let images = self.visible_grid_images();
                    let metrics = self.grid_last_metrics.unwrap_or_else(|| {
                        GridMetrics::compute(
                            self.grid_last_viewport,
                            images.len(),
                            DEFAULT_THUMBNAIL_WIDTH,
                        )
                    });
                    let hit = metrics.hit_test(ev.pos, self.grid_scroll_y, images.len());
                    if hit != Some(press.index) {
                        self.cancel_grid_hold_preview();
                        self.update_grid_hover(hit, metrics);
                        self.repaint_workspace_overlay(sender)?;
                    }
                    return Ok(false);
                }
                let images = self.visible_grid_images();
                let metrics = self.grid_last_metrics.unwrap_or_else(|| {
                    GridMetrics::compute(
                        self.grid_last_viewport,
                        images.len(),
                        DEFAULT_THUMBNAIL_WIDTH,
                    )
                });
                let hit = metrics.hit_test(ev.pos, self.grid_scroll_y, images.len());
                if hit != self.hovered_tile_index {
                    self.update_grid_hover(hit, metrics);
                    self.repaint_workspace_overlay(sender)?;
                    return Ok(false);
                }
                Ok(false)
            }
            AppMessage::CanvasMouseUp(ev) => {
                if self.directory_view_mode == DirectoryViewMode::Stories
                    && ev.button == MouseButton::Left
                    && let Some(drag) = self.stories_canvas.drag.take()
                {
                    let _ = self.workspace_canvas.set_mouse_capture(false);
                    let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
                    if !drag.active {
                        return Ok(false);
                    }
                    let moved = match drag.kind {
                        StoriesDragKind::Block { block_id } => {
                            if let Some((target_idx, _)) =
                                self.stories_canvas.compute_block_drop_target(ev.pos.y)
                            {
                                self.story_studio.as_mut().is_some_and(|studio| {
                                    studio.move_block_to_index(&block_id, target_idx)
                                })
                            } else {
                                false
                            }
                        }
                        StoriesDragKind::Photo {
                            block_id: from_block,
                            item_index: from_idx,
                        } => {
                            if let Some((to_block, raw_idx, _)) =
                                self.stories_canvas.compute_photo_drop_target(ev.pos)
                            {
                                let insert_idx = if to_block == from_block && raw_idx > from_idx {
                                    raw_idx.saturating_sub(1)
                                } else {
                                    raw_idx
                                };
                                self.story_studio.as_mut().is_some_and(|studio| {
                                    studio.move_photo_between_groups(
                                        &from_block,
                                        from_idx,
                                        &to_block,
                                        Some(insert_idx),
                                    )
                                })
                            } else if let Some(target_group) =
                                self.stories_canvas.hit_photo_group_rect(ev.pos).cloned()
                                && target_group.block_id != from_block
                            {
                                self.story_studio.as_mut().is_some_and(|studio| {
                                    studio.move_photo_between_groups(
                                        &from_block,
                                        from_idx,
                                        &target_group.block_id,
                                        None,
                                    )
                                })
                            } else {
                                false
                            }
                        }
                    };
                    if moved {
                        self.refresh_story_preview_and_save();
                        self.sync_story_block_inspector()?;
                        self.sync_stories_chrome()?;
                    }
                    return Ok(true);
                }
                if let Some((_, _, dragged)) = self.viewer_pan_drag.take() {
                    let _ = self.workspace_canvas.set_mouse_capture(false);
                    if !dragged {
                        return self.toggle_viewer_zoom();
                    }
                    let _ = self.workspace_canvas.set_cursor(CursorShape::OpenHand);
                    return Ok(false);
                }
                if self.viewer_draw_face_start.take().is_some() {
                    let _ = self.workspace_canvas.set_mouse_capture(false);
                    let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
                    if let Some(bounds) = self.viewer_draw_face_rect.take()
                        && (bounds[2] - bounds[0]) > 0.01
                        && (bounds[3] - bounds[1]) > 0.01
                        && let MainView::Image(state) = &self.main_view
                    {
                        let root = self.settings.root.clone();
                        let photo_path = state.path.clone();
                        let tx = self.async_bridge.sender();
                        spawn_blocking_msg(tx, move || {
                            let _ = catalog::people::add_manual_face(
                                &root,
                                &photo_path,
                                bounds,
                                None,
                                None,
                            );
                            let faces = catalog::people::list_asset_faces(&root, &photo_path)
                                .unwrap_or_default();
                            AppMessage::AssetFacesLoaded {
                                path: photo_path,
                                faces,
                            }
                        });
                    }
                    return Ok(true);
                }
                if self.import_state.platen.on_mouse_up() {
                    let _ = self.workspace_canvas.set_mouse_capture(false);
                    return Ok(true);
                }
                if let Some((_, _, dragged)) = self.map_state.pan_drag.take() {
                    let _ = self.workspace_canvas.set_mouse_capture(false);
                    let _ = self.workspace_canvas.set_cursor(CursorShape::OpenHand);
                    if dragged {
                        self.schedule_map_render();
                    }
                    return Ok(true);
                }
                if ev.button == MouseButton::Left
                    && let Some(press) = self.grid_hold_press.take()
                {
                    let _ = self.workspace_canvas.set_mouse_capture(false);
                    self.grid_hold_gen = self.grid_hold_gen.wrapping_add(1);
                    let images = if self.is_grid_dir_view() {
                        self.visible_grid_images()
                    } else {
                        Vec::new()
                    };
                    let (release_hit, release_metrics) = if self.is_grid_dir_view() {
                        let metrics = self.grid_last_metrics.unwrap_or_else(|| {
                            GridMetrics::compute(
                                self.grid_last_viewport,
                                images.len(),
                                DEFAULT_THUMBNAIL_WIDTH,
                            )
                        });
                        (
                            metrics.hit_test(ev.pos, self.grid_scroll_y, images.len()),
                            Some(metrics),
                        )
                    } else {
                        (None, None)
                    };
                    if let Some(metrics) = release_metrics {
                        self.update_grid_hover(release_hit, metrics);
                    } else {
                        self.hovered_tile_index = None;
                    }
                    if press.preview_open {
                        self.scheduler.clear_scope(QUICK_PREVIEW_SCOPE);
                        self.previews.clear_pinned_scope(QUICK_PREVIEW_SCOPE.0);
                        self.repaint_workspace_overlay(sender)?;
                        return Ok(false);
                    }
                    if self.is_grid_dir_view()
                        && let GridSelectionMode::Editor { name } = self.selection_mode.clone()
                        && name == press.selection_name
                        && release_hit == Some(press.index)
                        && images.get(press.index) == Some(&press.path)
                    {
                        self.toggle_selection_member(&name, &press.path);
                        self.update_header()?;
                        return Ok(true);
                    }
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::CanvasMouseLeave => {
                if self
                    .grid_hold_press
                    .as_ref()
                    .is_some_and(|press| !press.preview_open)
                {
                    self.cancel_grid_hold_preview();
                }
                let had_hover = self.hovered_tile_index.take().is_some();
                let had_tooltip = self.active_grid_tooltip.take().is_some();
                self.hover_tooltip_gen = self.hover_tooltip_gen.wrapping_add(1);
                let _ = self.tooltip_popover.hide();
                if had_hover || had_tooltip {
                    self.repaint_workspace_overlay(sender)?;
                }
                Ok(false)
            }
            AppMessage::CanvasFocusOut => {
                if self.cancel_grid_hold_preview() {
                    self.repaint_workspace_overlay(sender)?;
                }
                Ok(false)
            }
            AppMessage::CanvasMouseWheel(ev) => {
                if self.directory_view_mode == DirectoryViewMode::Stories {
                    let delta_px = match ev.mode {
                        WheelDeltaMode::Pixels => -ev.delta.y * GRID_WHEEL_PIXEL_SCALE,
                        _ => -ev.delta.y * SCROLL_WHEEL_STEP,
                    };
                    let view_h = self
                        .workspace_canvas
                        .size()
                        .map(|s| s.height)
                        .unwrap_or(400.0);
                    let max_scroll = (self.stories_canvas.total_height - view_h).max(0.0);
                    let next = (self.stories_canvas.scroll_y + delta_px).clamp(0.0, max_scroll);
                    if (next - self.stories_canvas.scroll_y).abs() > 0.5 {
                        self.stories_canvas.scroll_y = next;
                        return Ok(true);
                    }
                    return Ok(false);
                }
                if self.directory_view_mode == DirectoryViewMode::Import {
                    if self.import_state.is_scanner_active() {
                        self.import_state.platen.on_wheel(
                            self.grid_last_viewport,
                            ev.pos,
                            ev.delta.y,
                        );
                        return Ok(true);
                    }
                    let total_h = self
                        .import_state
                        .total_content_height(self.grid_last_viewport);
                    let delta_px = match ev.mode {
                        WheelDeltaMode::Pixels => -ev.delta.y * GRID_WHEEL_PIXEL_SCALE,
                        _ => -ev.delta.y * SCROLL_WHEEL_STEP,
                    };
                    let max_scroll = (total_h - self.grid_last_viewport.height).max(0.0);
                    let next = (self.import_state.scroll_y + delta_px).clamp(0.0, max_scroll);
                    if (next - self.import_state.scroll_y).abs() > 0.5 {
                        self.import_state.scroll_y = next;
                        return Ok(true);
                    }
                    return Ok(false);
                }
                if self.directory_view_mode == DirectoryViewMode::Map
                    && !matches!(self.main_view, MainView::Image(_))
                {
                    let vp = (
                        self.map_state.last_viewport.width.round().max(1.0) as u32,
                        self.map_state.last_viewport.height.round().max(1.0) as u32,
                    );
                    let delta_zoom = match ev.mode {
                        WheelDeltaMode::Pixels => ev.delta.y / 120.0,
                        _ => ev.delta.y * 0.45,
                    };
                    if delta_zoom.abs() > 1e-4 {
                        self.map_state.camera = zoom_map_camera(
                            self.map_state.camera,
                            delta_zoom,
                            (ev.pos.x, ev.pos.y),
                            vp,
                        );
                        let _ = self.map_popover.hide();
                        self.maybe_prompt_online_map_consent().await?;
                        self.schedule_map_render();
                        return Ok(true);
                    }
                    return Ok(false);
                }
                if matches!(self.main_view, MainView::Image(_)) {
                    let (step_x, step_y) = match ev.mode {
                        WheelDeltaMode::Pixels => (ev.delta.x, ev.delta.y),
                        _ => (ev.delta.x * 20.0, ev.delta.y * 20.0),
                    };
                    let zoom = match &self.main_view {
                        MainView::Image(state) => state.zoom,
                        MainView::Dir(_, _) => ZoomLevel::FitWindow,
                    };
                    match zoom {
                        ZoomLevel::FitWindow => {
                            self.viewer_wheel_delta_y += step_y;
                            let dir = if self.viewer_wheel_delta_y <= -VIEWER_WHEEL_THRESHOLD_PX {
                                Some(1)
                            } else if self.viewer_wheel_delta_y >= VIEWER_WHEEL_THRESHOLD_PX {
                                Some(-1)
                            } else {
                                None
                            };
                            if let Some(direction) = dir {
                                self.viewer_wheel_delta_y = 0.0;
                                return self.navigate_viewer(direction);
                            }
                            return Ok(false);
                        }
                        ZoomLevel::ActualSize => {
                            let (dx, dy) =
                                if ev.modifiers.contains(Modifiers::SHIFT) && step_x.abs() < 1e-3 {
                                    (step_y * GRID_WHEEL_PIXEL_SCALE, 0.0)
                                } else {
                                    (
                                        -step_x * GRID_WHEEL_PIXEL_SCALE,
                                        step_y * GRID_WHEEL_PIXEL_SCALE,
                                    )
                                };
                            if let MainView::Image(state) = &mut self.main_view {
                                let id = render_identity_for_path(
                                    &state.path,
                                    self.developed,
                                    self.recipes.as_ref(),
                                );
                                let dims = match self.previews.state_for_variant(
                                    &state.path,
                                    id,
                                    RenderVariant::Full,
                                ) {
                                    PreviewState::Loaded(p) => p.metadata.output_dimensions,
                                    _ => (1, 1),
                                };
                                let sf = self.scale_factor.max(1.0);
                                let logical_dims = (
                                    (f64::from(dims.0) / sf).round() as u32,
                                    (f64::from(dims.1) / sf).round() as u32,
                                );
                                let next = ImageViewState::clamped_pan(
                                    (state.pan.0 + dx as f32, state.pan.1 + dy as f32),
                                    logical_dims,
                                    (
                                        self.grid_last_viewport.width as f32,
                                        self.grid_last_viewport.height as f32,
                                    ),
                                );
                                if (next.0 - state.pan.0).abs() > 0.5
                                    || (next.1 - state.pan.1).abs() > 0.5
                                {
                                    state.pan = next;
                                    return Ok(true);
                                }
                            }
                            return Ok(false);
                        }
                    }
                }
                if !self.is_grid_dir_view() {
                    return Ok(false);
                }
                if let Some(press) = &self.grid_hold_press {
                    if press.preview_open {
                        return Ok(false);
                    }
                    self.cancel_grid_hold_preview();
                }
                let images = self.visible_grid_images();
                let metrics = self.grid_last_metrics.unwrap_or_else(|| {
                    GridMetrics::compute(
                        self.grid_last_viewport,
                        images.len(),
                        DEFAULT_THUMBNAIL_WIDTH,
                    )
                });
                let delta_px = match ev.mode {
                    WheelDeltaMode::Pixels => -ev.delta.y * GRID_WHEEL_PIXEL_SCALE,
                    _ => -ev.delta.y * SCROLL_WHEEL_STEP,
                };
                let max_scroll = (metrics.total_height - self.grid_last_viewport.height).max(0.0);
                let next = (self.grid_scroll_y + delta_px).clamp(0.0, max_scroll);
                if (next - self.grid_scroll_y).abs() > 0.5 {
                    self.grid_scroll_y = next;
                    self.active_grid_tooltip = None;
                    let _ = self.tooltip_popover.hide();
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::CanvasKeyDown(ev) => {
                if ev.code == KeyCode::Char('I')
                    && ev.modifiers.is_empty()
                    && !matches!(
                        self.directory_view_mode,
                        DirectoryViewMode::Import | DirectoryViewMode::Stories
                    )
                {
                    self.show_develop_inspector = !self.show_develop_inspector;
                    self.develop_inspector_canvas
                        .set_visible(self.show_develop_inspector)?;
                    self.menu_bar
                        .emit(RekeszMenuMessage::SetDevelopInspectorChecked(
                            self.show_develop_inspector,
                        ))
                        .await?;
                    return Ok(true);
                }
                if matches!(self.main_view, MainView::Image(_)) {
                    return match ev.code {
                        KeyCode::Esc => {
                            self.close_image_viewer()?;
                            Ok(true)
                        }
                        KeyCode::Left => self.navigate_viewer(-1),
                        KeyCode::Right => self.navigate_viewer(1),
                        KeyCode::Char('Z') | KeyCode::Char(' ') if ev.modifiers.is_empty() => {
                            self.toggle_viewer_zoom()
                        }
                        KeyCode::Char('F') if ev.modifiers.is_empty() => {
                            self.show_face_overlays = !self.show_face_overlays;
                            Ok(true)
                        }
                        KeyCode::Char('D') if ev.modifiers.is_empty() => {
                            self.developed = !self.developed;
                            self.cancel_ensure_thumbnails();
                            self.developed_btn.set_checked(self.developed)?;
                            self.menu_bar
                                .emit(RekeszMenuMessage::SetDevelopedChecked(self.developed))
                                .await?;
                            Ok(true)
                        }
                        _ => Ok(false),
                    };
                }
                // Keyboard shortcuts inside Story Studio
                if self.directory_view_mode == DirectoryViewMode::Stories
                    && self.story_studio.is_some()
                {
                    if ev.code == KeyCode::Esc {
                        if self.story_layout_popover.is_shown().unwrap_or(false)
                            || self.story_layout_popover_state.previewed_layout.is_some()
                        {
                            self.hide_story_layout_popover(true);
                            return Ok(true);
                        }
                        if self.cancel_story_drag() {
                            return Ok(true);
                        }
                        if self.close_story_studio(false)?
                            && self.in_flight_story_save.is_none()
                            && self.pending_story_save_queue.is_empty()
                        {
                            self.load_stories_index();
                        }
                        self.sync_stories_chrome()?;
                        self.update_header()?;
                        return Ok(true);
                    }
                    if ev.code == KeyCode::Char('Z') && ev.modifiers.contains_primary() {
                        self.cancel_story_drag();
                        let changed = if let Some(studio) = self.story_studio.as_mut() {
                            if ev.modifiers.contains(Modifiers::SHIFT) {
                                studio.redo()
                            } else {
                                studio.undo()
                            }
                        } else {
                            false
                        };
                        if changed {
                            self.cancel_in_flight_story_map_job();
                            self.cancel_in_flight_story_video_job();
                            self.refresh_story_preview_and_save();
                            self.sync_story_picker_sources_and_load()?;
                            self.sync_story_block_inspector()?;
                            self.sync_stories_chrome()?;
                            self.update_header()?;
                            return Ok(true);
                        }
                    }
                    if ev.code == KeyCode::Char('F') && ev.modifiers.is_empty() {
                        self.cancel_story_drag();
                        let changed = if let Some(studio) = self.story_studio.as_mut()
                            && let Some(block_id) = studio.selected_block_id.clone()
                            && let Some(idx) = studio.selected_photo_index
                        {
                            studio.toggle_photo_full_row(&block_id, idx)
                        } else {
                            false
                        };
                        if changed {
                            self.refresh_story_preview_and_save();
                            return Ok(true);
                        }
                    }
                    if ev.code == KeyCode::Char('S') && ev.modifiers.is_empty() {
                        self.cancel_story_drag();
                        let changed = if let Some(studio) = self.story_studio.as_mut()
                            && let Some(block_id) = studio.selected_block_id.clone()
                            && let Some(idx) = studio.selected_photo_index
                        {
                            studio.split_photo_group_at(&block_id, idx)
                        } else {
                            false
                        };
                        if changed {
                            self.cancel_in_flight_story_map_job();
                            self.cancel_in_flight_story_video_job();
                            self.refresh_story_preview_and_save();
                            self.sync_story_picker_sources_and_load()?;
                            self.sync_story_block_inspector()?;
                            self.sync_stories_chrome()?;
                            self.update_header()?;
                            return Ok(true);
                        }
                    }
                    if matches!(ev.code, KeyCode::Delete | KeyCode::Backspace)
                        && ev.modifiers.is_empty()
                    {
                        self.cancel_story_drag();
                        let changed = if let Some(studio) = self.story_studio.as_mut()
                            && let Some(block_id) = studio.selected_block_id.clone()
                        {
                            if let Some(idx) = studio.selected_photo_index {
                                studio.remove_photo_from_group(&block_id, idx)
                            } else {
                                studio.delete_block(&block_id)
                            }
                        } else {
                            false
                        };
                        if changed {
                            self.cancel_in_flight_story_map_job();
                            self.cancel_in_flight_story_video_job();
                            self.refresh_story_preview_and_save();
                            self.sync_story_picker_sources_and_load()?;
                            self.sync_story_block_inspector()?;
                            self.sync_stories_chrome()?;
                            self.update_header()?;
                            return Ok(true);
                        }
                    }
                    return Ok(false);
                }
                // Rapid Keyboard Triage in People mode (Y / N / E / Space / Left / Right / Cmd+Z / Esc)
                if self.directory_view_mode == DirectoryViewMode::People
                    && matches!(self.people_state.subview, PeopleSubView::Triage(_))
                {
                    if ev.code == KeyCode::Char('Z') && ev.modifiers.contains_primary() {
                        self.undo_people_review();
                        if let PeopleSubView::Triage(triage) = &mut self.people_state.subview {
                            if triage.cursor > 0 {
                                triage.cursor -= 1;
                            }
                            if let Some(fid) = triage.current().map(|f| f.face_id) {
                                triage.decisions.remove(&fid);
                            }
                        }
                        return Ok(true);
                    }
                    match ev.code {
                        KeyCode::Esc => {
                            self.people_state.subview = PeopleSubView::Overview;
                            self.load_people_overview();
                            self.sync_people_chrome()?;
                            self.sync_people_accessibility();
                            return Ok(true);
                        }
                        KeyCode::Char(' ') if ev.modifiers.is_empty() && !ev.is_repeat => {
                            if let PeopleSubView::Triage(triage) = &mut self.people_state.subview {
                                triage.context_mode = !triage.context_mode;
                            }
                            return Ok(true);
                        }
                        KeyCode::Left => {
                            if let PeopleSubView::Triage(triage) = &mut self.people_state.subview {
                                triage.cursor = triage.cursor.saturating_sub(1);
                            }
                            return Ok(true);
                        }
                        KeyCode::Right => {
                            if let PeopleSubView::Triage(triage) = &mut self.people_state.subview
                                && !triage.faces.is_empty()
                            {
                                triage.cursor = (triage.cursor + 1).min(triage.faces.len() - 1);
                            }
                            return Ok(true);
                        }
                        KeyCode::Char('Y') | KeyCode::Char('N') | KeyCode::Char('E')
                            if ev.modifiers.is_empty() =>
                        {
                            let decision = match ev.code {
                                KeyCode::Char('Y') => PeopleDecision::Confirm,
                                KeyCode::Char('N') => PeopleDecision::Reject,
                                _ => PeopleDecision::NotFace,
                            };
                            let target = if let PeopleSubView::Triage(triage) =
                                &mut self.people_state.subview
                            {
                                let current = triage.current().map(|f| (f.face_id, f.person_id));
                                if let Some((fid, _)) = current {
                                    triage.decisions.insert(fid, decision);
                                    if triage.cursor + 1 < triage.faces.len() {
                                        triage.cursor += 1;
                                    }
                                }
                                current
                            } else {
                                None
                            };
                            if let Some((face_id, person_id)) = target {
                                self.apply_face_decision(face_id, person_id, decision);
                            }
                            return Ok(true);
                        }
                        _ => return Ok(false),
                    }
                }
                if !self.is_grid_dir_view() {
                    return Ok(false);
                }
                let images = self.visible_grid_images();
                let count = images.len();
                let columns = self.grid_last_metrics.map_or(1, |m| m.columns).max(1);
                let shift = ev.modifiers.contains(Modifiers::SHIFT);

                match ev.code {
                    KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                        if count > 0 =>
                    {
                        if self.grid_hold_press.is_some() {
                            return Ok(false);
                        }
                        if let MainView::Dir(_, sel) = &mut self.main_view {
                            let cur = sel.focused.unwrap_or(0);
                            let next = match ev.code {
                                KeyCode::Left => cur.saturating_sub(1),
                                KeyCode::Right => (cur + 1).min(count - 1),
                                KeyCode::Up => cur.saturating_sub(columns),
                                KeyCode::Down => (cur + columns).min(count - 1),
                                KeyCode::Home => 0,
                                KeyCode::End => count - 1,
                                _ => cur,
                            };
                            sel.select(next, shift, false);
                            if let Some(metrics) = self.grid_last_metrics {
                                self.grid_scroll_y = metrics.scroll_y_to_reveal(
                                    next,
                                    self.grid_scroll_y,
                                    self.grid_last_viewport.height,
                                );
                            }
                        }
                        Ok(true)
                    }
                    KeyCode::Char(' ') if ev.modifiers.is_empty() && !ev.is_repeat => {
                        if let GridSelectionMode::Editor { name } = self.selection_mode.clone() {
                            let target = match &self.grid_hold_press {
                                Some(press) if press.preview_open => Some(press.path.clone()),
                                // Ignore Space during the brief press-before-hold window so
                                // releasing the mouse button cannot immediately double-toggle.
                                Some(_) => return Ok(false),
                                None => match &self.main_view {
                                    MainView::Dir(_, sel) => sel
                                        .focused
                                        .or_else(|| sel.indices.iter().next().copied())
                                        .and_then(|idx| images.get(idx).cloned()),
                                    MainView::Image(_) => None,
                                },
                            };
                            if let Some(path) = target {
                                self.toggle_selection_member(&name, &path);
                                self.update_header()?;
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    KeyCode::Enter => {
                        if self.grid_hold_press.is_some() {
                            return Ok(false);
                        }
                        let target = match &self.main_view {
                            MainView::Dir(_, sel) => sel
                                .focused
                                .or_else(|| sel.indices.iter().next().copied())
                                .and_then(|idx| images.get(idx).cloned()),
                            MainView::Image(_) => None,
                        };
                        if let Some(path) = target {
                            self.open_image_in_viewer(path)?;
                            return Ok(true);
                        }
                        Ok(false)
                    }
                    KeyCode::Char('D') if ev.modifiers.is_empty() => {
                        self.developed = !self.developed;
                        self.cancel_ensure_thumbnails();
                        self.developed_btn.set_checked(self.developed)?;
                        self.menu_bar
                            .emit(RekeszMenuMessage::SetDevelopedChecked(self.developed))
                            .await?;
                        Ok(true)
                    }
                    KeyCode::Esc => {
                        if self.cancel_grid_hold_preview() {
                            self.repaint_workspace_overlay(sender)?;
                            return Ok(false);
                        }
                        if let GridSelectionMode::Editor { name } = &self.selection_mode {
                            self.selection_mode = GridSelectionMode::Viewer { name: name.clone() };
                            self.maybe_request_selection_members();
                            self.update_header()?;
                            return Ok(true);
                        }
                        if let MainView::Dir(_, sel) = &mut self.main_view
                            && !sel.indices.is_empty()
                        {
                            *sel = ImageSelection::default();
                            return Ok(true);
                        }
                        Ok(false)
                    }
                    _ => Ok(false),
                }
            }
            AppMessage::CanvasContextMenu(pos) => {
                let dismissed = self.cancel_grid_hold_preview();
                if !self.is_grid_dir_view() {
                    if dismissed {
                        self.repaint_workspace_overlay(sender)?;
                    }
                    return Ok(false);
                }
                let images = self.visible_grid_images();
                let metrics = self.grid_last_metrics.unwrap_or_else(|| {
                    GridMetrics::compute(
                        self.grid_last_viewport,
                        images.len(),
                        DEFAULT_THUMBNAIL_WIDTH,
                    )
                });
                let Some(hit) = metrics.hit_test(pos, self.grid_scroll_y, images.len()) else {
                    if dismissed {
                        self.repaint_workspace_overlay(sender)?;
                    }
                    return Ok(false);
                };
                if let MainView::Dir(_, sel) = &mut self.main_view
                    && !sel.indices.contains(&hit)
                {
                    sel.select(hit, false, false);
                }
                let path = images[hit].clone();
                self.grid_context_target = Some(path.clone());

                match &self.selection_mode {
                    GridSelectionMode::Viewer { name } | GridSelectionMode::Editor { name } => {
                        let is_member = self.active_selection_members().contains(&path);
                        self.grid_ctx_toggle_sel.set_text(if is_member {
                            format!("Remove from “{name}”")
                        } else {
                            format!("Add to “{name}”")
                        })?;
                        self.grid_ctx_toggle_sel.set_enabled(true)?;
                    }
                    GridSelectionMode::Default => {
                        self.grid_ctx_toggle_sel.set_text("Toggle in Selection")?;
                        self.grid_ctx_toggle_sel.set_enabled(false)?;
                    }
                }
                self.grid_context_menu
                    .popup_on_widget(&self.workspace_canvas, pos)?;
                Ok(true)
            }
            AppMessage::GridCtxOpen => {
                if let Some(path) = self.grid_context_target.clone() {
                    self.open_image_in_viewer(path)?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::GridCtxCopyPath => {
                if let Some(path) = self.grid_context_target.as_ref() {
                    let text = path.to_string_lossy().into_owned();
                    let _ = Clipboard::set_text(&text).await;
                }
                Ok(false)
            }
            AppMessage::GridCtxToggleSelection => {
                if let Some(path) = self.grid_context_target.clone()
                    && let GridSelectionMode::Viewer { name } | GridSelectionMode::Editor { name } =
                        self.selection_mode.clone()
                {
                    self.toggle_selection_member(&name, &path);
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::GridCtxExport => {
                let (sources, label) = self.export_sources_for_current_context();
                self.launch_export_dialog(sources, label).await
            }
            AppMessage::GridCtxAddToStory => {
                let images = self.visible_grid_images();
                let mut paths: Vec<PathBuf> = match &self.main_view {
                    MainView::Dir(_, sel) if !sel.indices.is_empty() => sel
                        .indices
                        .iter()
                        .filter_map(|&idx| images.get(idx).cloned())
                        .collect(),
                    _ => Vec::new(),
                };
                if paths.is_empty()
                    && let Some(target) = self.grid_context_target.clone()
                {
                    paths.push(target);
                }
                if paths.is_empty() {
                    return Ok(false);
                }
                self.story_grid_add_seq = self.story_grid_add_seq.wrapping_add(1);
                let seq = self.story_grid_add_seq;
                let root = self.settings.root.clone();
                let fallback_title = path_display_name(&self.selected_dir_path());
                let broker = self.broker.clone();
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let cancel = AtomicBool::new(false);
                    let _io = broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
                    let summaries =
                        catalog::stories::list_story_summaries(&root).unwrap_or_default();
                    AppMessage::GridAddToStorySummariesLoaded {
                        seq,
                        root,
                        paths,
                        fallback_title,
                        summaries,
                    }
                });
                Ok(false)
            }
            AppMessage::GridAddToStorySummariesLoaded {
                seq,
                root,
                paths,
                fallback_title,
                summaries,
            } => {
                if seq != self.story_grid_add_seq || root != self.settings.root {
                    return Ok(false);
                }
                let dismissed = self.cancel_grid_hold_preview();
                let target_story_id = if summaries.is_empty() {
                    Some(None)
                } else {
                    let choices: Vec<(i64, String)> =
                        summaries.iter().map(|s| (s.id, s.title.clone())).collect();
                    let init = StoryPickDialogInit {
                        owner: self.window.as_window(),
                        stories: choices,
                        photo_count: paths.len(),
                    };
                    match StoryPickDialog::run_until_event(init).await? {
                        StoryPickDialogResult::Selected(id) => Some(Some(id)),
                        StoryPickDialogResult::Cancelled => None,
                    }
                };
                if root != self.settings.root {
                    return Ok(dismissed);
                }
                if let Some(story_id_opt) = target_story_id {
                    if self.has_pending_story_saves_for_root(&root) {
                        self.pending_after_story_saves
                            .push(AppMessage::GridAddToStoryDeferred {
                                root,
                                story_id_opt,
                                fallback_title,
                                paths,
                            });
                        return Ok(dismissed);
                    }
                    let broker = self.broker.clone();
                    let work_id = self
                        .work
                        .start(format!("Adding {} photo(s) to story…", paths.len()));
                    self.update_header()?;
                    spawn_blocking_msg(self.async_bridge.sender(), move || {
                        let cancel = Arc::new(AtomicBool::new(false));
                        let _task = broker.track_task(
                            TrackedTaskKind::StoryBuild,
                            "Adding photos to story",
                            TaskPriority::Visible,
                            TrackedTaskStatus::Running,
                            Some(Arc::clone(&cancel)),
                        );
                        let result = (|| -> Result<(i64, usize, String)> {
                            let _io = broker
                                .acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel)
                                .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
                            catalog::stories::append_paths_to_story(
                                &root,
                                story_id_opt,
                                &fallback_title,
                                &paths,
                            )
                        })()
                        .map_err(|e| format!("{e:#}"));
                        AppMessage::GridAddToStoryFinished {
                            work_id,
                            root,
                            result,
                        }
                    });
                    return Ok(true);
                }
                Ok(dismissed)
            }
            AppMessage::GridAddToStoryDeferred {
                root,
                story_id_opt,
                fallback_title,
                paths,
            } => {
                if root != self.settings.root {
                    return Ok(false);
                }
                let broker = self.broker.clone();
                let work_id = self
                    .work
                    .start(format!("Adding {} photo(s) to story…", paths.len()));
                self.update_header()?;
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let cancel = Arc::new(AtomicBool::new(false));
                    let _task = broker.track_task(
                        TrackedTaskKind::StoryBuild,
                        "Adding photos to story",
                        TaskPriority::Visible,
                        TrackedTaskStatus::Running,
                        Some(Arc::clone(&cancel)),
                    );
                    let result = (|| -> Result<(i64, usize, String)> {
                        let _io = broker
                            .acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel)
                            .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
                        catalog::stories::append_paths_to_story(
                            &root,
                            story_id_opt,
                            &fallback_title,
                            &paths,
                        )
                    })()
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::GridAddToStoryFinished {
                        work_id,
                        root,
                        result,
                    }
                });
                Ok(true)
            }
            AppMessage::GridAddToStoryFinished {
                work_id,
                root,
                result,
            } => {
                self.work.finish(work_id);
                if root != self.settings.root {
                    self.update_header()?;
                    return Ok(false);
                }
                match result {
                    Ok((story_id, count, title)) => {
                        let msg = format!("Added {count} photo(s) to \"{title}\"");
                        self.stories_index.status_banner = Some(msg);
                        self.refresh_story_usage_async();
                        if self.directory_view_mode == DirectoryViewMode::Stories {
                            if self.story_studio.is_none() {
                                self.load_stories_index();
                            } else if self
                                .story_studio
                                .as_ref()
                                .is_some_and(|s| s.story.id == Some(story_id) && !s.dirty)
                            {
                                let _ = self.open_story_in_studio(story_id);
                            }
                        }
                    }
                    Err(err) => {
                        let msg = format!("Add to Story failed: {err}");
                        self.stories_index.status_banner = Some(msg);
                    }
                }
                self.update_header()?;
                Ok(true)
            }
            AppMessage::GridCtxDraftStory => {
                let images = self.visible_grid_images();
                let selected: Vec<PathBuf> = match &self.main_view {
                    MainView::Dir(_, sel) if !sel.indices.is_empty() => sel
                        .indices
                        .iter()
                        .filter_map(|&idx| images.get(idx).cloned())
                        .collect(),
                    _ => images,
                };
                let dir_path = self.selected_dir_path();
                let default_title = match &self.selection_mode {
                    GridSelectionMode::Viewer { name } | GridSelectionMode::Editor { name } => {
                        format!("{} — {name}", path_display_name(&dir_path))
                    }
                    GridSelectionMode::Default => path_display_name(&dir_path),
                };
                let default_sel = match &self.selection_mode {
                    GridSelectionMode::Viewer { name } | GridSelectionMode::Editor { name } => {
                        Some(name.clone())
                    }
                    GridSelectionMode::Default => None,
                };
                let sources = vec![stories::StorySource {
                    directory: dir_path,
                    default_selection_name: default_sel,
                }];
                self.launch_story_draft_dialog(selected, None, default_title, sources)
                    .await
            }
            AppMessage::ShowHoverTooltip {
                generation,
                index,
                anchor,
            } => {
                if generation != self.hover_tooltip_gen
                    || self.hovered_tile_index != Some(index)
                    || self.grid_hold_press.is_some()
                    || !self.is_grid_dir_view()
                {
                    return Ok(false);
                }
                let images = self.visible_grid_images();
                let Some(path) = images.get(index).cloned() else {
                    return Ok(false);
                };
                let lines = self.format_tooltip_lines(&path);
                self.active_grid_tooltip = Some((anchor, lines));
                self.repaint_workspace_overlay(sender)?;
                Ok(false)
            }
            AppMessage::OpenGridHoldPreview { generation } => {
                if !self.is_grid_dir_view() || generation != self.grid_hold_gen {
                    return Ok(false);
                }
                let Some(press) = self.grid_hold_press.as_mut() else {
                    return Ok(false);
                };
                if press.generation != generation || press.preview_open {
                    return Ok(false);
                }
                let still_editing_same = matches!(
                    &self.selection_mode,
                    GridSelectionMode::Editor { name } if name == &press.selection_name
                );
                if !still_editing_same {
                    self.cancel_grid_hold_preview();
                    return Ok(false);
                }
                press.preview_open = true;
                let path = press.path.clone();
                self.hover_tooltip_gen = self.hover_tooltip_gen.wrapping_add(1);
                self.active_grid_tooltip = None;
                let _ = self.tooltip_popover.hide();
                let viewport = self.grid_last_viewport;
                self.sync_quick_preview_demand(&path, viewport);
                self.repaint_workspace_overlay(sender)?;
                Ok(false)
            }

            // Background completions
            AppMessage::DirectoryLoaded {
                node,
                request,
                work_id,
                result,
            } => {
                self.work.finish(work_id);
                let companions = result
                    .as_ref()
                    .map(|scan| scan.companions.clone())
                    .unwrap_or_default();
                let load_failed = result.is_err();
                let io_result = result.map_err(std::io::Error::other);
                if self.model.finish_load(node, request, io_result) {
                    self.companions.extend(companions);
                    if load_failed {
                        let failed_path = self.model.node(node).path.to_path_buf();
                        self.pending_expand_paths
                            .retain(|p| !p.starts_with(&failed_path));
                        if self
                            .pending_target
                            .as_ref()
                            .is_some_and(|t| t.path.starts_with(&failed_path))
                        {
                            self.pending_target = None;
                        }
                    }
                    let mut follow_up_loads = Vec::new();
                    if !self.pending_expand_paths.is_empty()
                        && let Some(loaded) = self.model.loaded(node)
                    {
                        let children = loaded.children.clone();
                        for child in children {
                            let child_path = self.model.node(child).path.to_path_buf();
                            if self.pending_expand_paths.remove(&child_path) {
                                self.expanded.insert(child);
                                if matches!(
                                    self.model.node(child).contents,
                                    DirectoryContents::Error(_)
                                ) {
                                    self.model.invalidate(child);
                                }
                                if matches!(
                                    self.model.node(child).contents,
                                    DirectoryContents::Unloaded
                                ) {
                                    follow_up_loads.push(child);
                                }
                            }
                        }
                    }
                    self.sync_loaded_tree_node(node)?;
                    let pending_match = self.pending_target.clone().and_then(|target| {
                        let target_node = self.model.node_id(&target.path)?;
                        let target_tree_id = self
                            .tree_lookup
                            .borrow()
                            .node_to_tree
                            .get(&target_node)
                            .copied()?;
                        Some((target, target_node, target_tree_id))
                    });
                    if let Some((target, target_node, target_tree_id)) = pending_match {
                        self.pending_target = None;
                        if target.select {
                            self.selected = target_node;
                            if target.open_dir {
                                self.cancel_grid_hold_preview();
                                self.clear_recursive_grid();
                                self.clear_selection_members_state();
                                self.selection_mode = GridSelectionMode::Default;
                                self.main_view =
                                    MainView::Dir(target.path.clone(), ImageSelection::default());
                            }
                            self.album_tree.select(Some(target_tree_id))?;
                            if target.open_dir {
                                if matches!(
                                    self.model.node(target_node).contents,
                                    DirectoryContents::Error(_)
                                ) {
                                    self.model.invalidate(target_node);
                                }
                                if matches!(
                                    self.model.node(target_node).contents,
                                    DirectoryContents::Unloaded
                                ) && !follow_up_loads.contains(&target_node)
                                {
                                    follow_up_loads.push(target_node);
                                } else if self.model.loaded(target_node).is_some() {
                                    self.request_metadata_load(target_node);
                                    self.refresh_story_usage_async();
                                }
                            }
                        }
                        if self.ancestors_expanded(&target.path)
                            || self
                                .hidden_subtrees
                                .iter()
                                .any(|h| target.path.starts_with(h))
                        {
                            self.album_tree.scroll_to(target_tree_id)?;
                        }
                    }
                    for child in follow_up_loads {
                        self.request_directory_load(child);
                    }
                    if node == self.selected {
                        self.cancel_grid_hold_preview();
                        self.request_metadata_load(node);
                        self.refresh_story_usage_async();
                    }
                    self.update_header()?;
                } else {
                    let status = self.status_text();
                    self.status_label.set_text(status)?;
                }
                Ok(true)
            }
            AppMessage::MetadataLoaded {
                node,
                request,
                metadata,
            } => {
                let snapshot: Vec<_> = metadata
                    .iter()
                    .map(|entry| {
                        (
                            entry.path.clone(),
                            entry.capture_time.or(entry.fallback_time),
                            entry.coordinate,
                        )
                    })
                    .collect();
                if self.model.finish_metadata_load(node, request, metadata) {
                    for (path, time, coord) in snapshot {
                        if let Some(time) = time {
                            self.capture_times.insert(path.clone(), time);
                        }
                        if let Some(coord) = coord {
                            self.photo_coordinates.insert(path, coord);
                        }
                    }
                    if node == self.selected {
                        if self.directory_view_mode == DirectoryViewMode::Map {
                            self.sync_map_photos();
                            self.schedule_map_render();
                        }
                        self.update_header()?;
                    }
                }
                Ok(true)
            }
            AppMessage::RecipesLoaded(recipes) => {
                self.recipes = Some(recipes);
                if let (Some(studio), Some(server)) =
                    (&self.story_studio, &self.story_preview_server)
                {
                    let cached_dims =
                        self.cached_dimensions_for_assets(&self.stories_canvas.asset_paths);
                    server.seed_assets(
                        &self.stories_canvas.asset_paths,
                        &cached_dims,
                        self.recipes.as_ref(),
                    );
                    server.update_story_async(
                        self.stories_index.site_config.clone(),
                        studio.story.clone(),
                    );
                }
                Ok(true)
            }
            AppMessage::SelectionsLoaded {
                root,
                seq,
                selections,
            } => {
                if root != self.settings.root || seq != self.selections_load_seq {
                    return Ok(false);
                }
                self.selections_loaded = true;
                self.selections_by_dir = selections;
                self.maybe_request_selection_members();
                self.sync_grid_chrome()?;
                if self.story_studio.is_some() {
                    self.sync_story_picker_selections()?;
                    self.recompute_story_picker_candidates();
                    self.sync_stories_chrome()?;
                }
                Ok(true)
            }
            AppMessage::HiddenSubtreesLoaded(hidden) => {
                if hidden != self.hidden_subtrees {
                    self.hidden_subtrees = hidden;
                    self.rebuild_tree()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::ThumbnailRendered {
                path,
                identity,
                variant,
                request,
                completion,
            } => {
                match completion {
                    JobCompletion::Finished(state) => {
                        self.thumbnails
                            .finish_for(&path, identity, variant, request, state);
                    }
                    JobCompletion::Cancelled => {
                        self.thumbnails
                            .cancel_for(&path, identity, variant, request);
                    }
                }
                self.drain_evicted_textures();
                let status = self.status_text();
                self.status_label.set_text(status)?;
                Ok(true)
            }
            AppMessage::PreviewRendered {
                path,
                identity,
                variant,
                request,
                completion,
            } => {
                match completion {
                    JobCompletion::Finished(state) => {
                        self.previews
                            .finish_for(&path, identity, variant, request, state);
                    }
                    JobCompletion::Cancelled => {
                        self.previews.cancel_for(&path, identity, variant, request);
                    }
                }
                self.drain_evicted_textures();
                let status = self.status_text();
                self.status_label.set_text(status)?;
                Ok(true)
            }
            AppMessage::AssetFacesLoaded { path, faces } => {
                if matches!(&self.main_view, MainView::Image(state) if state.path == path) {
                    self.viewer_faces = faces;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::ExportProgress(msg) => {
                self.active_export_status = Some(msg.clone());
                self.status_label.set_text(msg)?;
                Ok(true)
            }
            AppMessage::ExportFinished(summary) => {
                self.active_export_status = None;
                self.status_label.set_text(summary)?;
                Ok(true)
            }
            AppMessage::MapPopPrev => {
                self.map_state.navigate_card_page(-1);
                if let Some(card) = &self.map_state.active_card {
                    let vp = (
                        self.map_state.last_viewport.width.round().max(1.0) as u32,
                        self.map_state.last_viewport.height.round().max(1.0) as u32,
                    );
                    let pos = rekesz::controller::map_screen_position(
                        card.coordinate,
                        self.map_state.camera,
                        vp,
                    )
                    .map(|(nx, ny)| {
                        Point::new(
                            f64::from(nx) * self.map_state.last_viewport.width,
                            f64::from(ny) * self.map_state.last_viewport.height,
                        )
                    })
                    .unwrap_or(Point::new(200.0, 200.0));
                    self.show_map_card_popover(pos)?;
                }
                Ok(true)
            }
            AppMessage::MapPopNext => {
                self.map_state.navigate_card_page(1);
                if let Some(card) = &self.map_state.active_card {
                    let vp = (
                        self.map_state.last_viewport.width.round().max(1.0) as u32,
                        self.map_state.last_viewport.height.round().max(1.0) as u32,
                    );
                    let pos = rekesz::controller::map_screen_position(
                        card.coordinate,
                        self.map_state.camera,
                        vp,
                    )
                    .map(|(nx, ny)| {
                        Point::new(
                            f64::from(nx) * self.map_state.last_viewport.width,
                            f64::from(ny) * self.map_state.last_viewport.height,
                        )
                    })
                    .unwrap_or(Point::new(200.0, 200.0));
                    self.show_map_card_popover(pos)?;
                }
                Ok(true)
            }
            AppMessage::MapPopClose => {
                self.map_state.active_card = None;
                let _ = self.map_popover.hide();
                Ok(false)
            }
            AppMessage::MapPopCanvasClick(pos) => {
                if let Some(path) = self.map_state.hit_test_card_photo(pos) {
                    self.map_state.active_card = None;
                    let _ = self.map_popover.hide();
                    self.open_image_in_viewer(path)?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::MapPopCanvasHover(pos) => {
                let next = pos.and_then(|p| self.map_state.hit_test_card_index(p));
                if next != self.map_state.card_hovered {
                    self.map_state.card_hovered = next;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::MapPopZoom => {
                if let Some(card) = &self.map_state.active_card
                    && let Some(zoom) = card.expansion_zoom
                {
                    self.map_state.camera = Camera {
                        center: card.coordinate,
                        zoom: f64::from(zoom).clamp(0.0, 18.0),
                    };
                    let _ = self.map_popover.hide();
                    self.maybe_prompt_online_map_consent().await?;
                    self.schedule_map_render();
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::MapRendered {
                epoch,
                camera,
                result,
            } => {
                if epoch != self.map_state.render_epoch {
                    return Ok(false);
                }
                self.map_state.loading = false;
                if let Ok(rendered) = *result {
                    if let Some(prev) = self.map_state.rendered_image.take() {
                        self.canvas_image_cache.evict_ids(&[prev.id()]);
                    }
                    self.map_state.rendered_camera = Some(camera);
                    self.map_state.rendered_image = Some(Arc::new(DecodedImage::new(
                        image::DynamicImage::ImageRgba8(rendered.image),
                    )));
                    self.map_state.detail_tiles =
                        Some((rendered.detail_tiles, rendered.detail_error));
                }
                Ok(true)
            }
            AppMessage::PeopleBack => {
                self.people_state.subview = PeopleSubView::Overview;
                self.people_state.scroll_y = 0.0;
                self.load_people_overview();
                self.sync_people_chrome()?;
                self.sync_people_accessibility();
                Ok(true)
            }
            AppMessage::PeopleSearchChanged => {
                self.people_state.search_query = self.people_search_edit.text()?;
                self.sync_people_accessibility();
                Ok(true)
            }
            AppMessage::PeopleSortChanged => {
                self.people_state.sort = match self.people_sort_combo.selection()? {
                    Some(1) => PeopleSort::Name,
                    Some(2) => PeopleSort::Review,
                    Some(3) => PeopleSort::RecentlyChanged,
                    _ => PeopleSort::Confirmed,
                };
                self.load_people_overview();
                Ok(true)
            }
            AppMessage::PeopleWholeLibToggled => {
                self.people_state.whole_library = self.people_whole_lib_check.is_checked()?;
                self.load_people_overview();
                Ok(true)
            }
            AppMessage::PeopleStartTriage => {
                match self.people_state.subview.clone() {
                    PeopleSubView::PersonDetail {
                        person_id,
                        person_name,
                    } => {
                        self.load_people_faces(1, Some(person_id), Some(person_name), true);
                    }
                    _ => {
                        self.load_people_faces(2, None, None, true);
                    }
                }
                Ok(false)
            }
            AppMessage::PeopleRename => {
                if let PeopleSubView::PersonDetail {
                    person_id,
                    person_name,
                } = self.people_state.subview.clone()
                {
                    let init = PeopleNameInit {
                        owner: self.window.as_window(),
                        mode: PeopleNameMode::Rename {
                            current_name: person_name,
                        },
                    };
                    if let PeopleNameResult::Submitted(new_name) =
                        PeopleNameDialog::run_until_event(init).await?
                    {
                        let root = self.settings.root.clone();
                        let updated_name = new_name.clone();
                        self.people_state.subview = PeopleSubView::PersonDetail {
                            person_id,
                            person_name: new_name,
                        };
                        spawn_blocking_msg(self.async_bridge.sender(), move || {
                            let res =
                                catalog_people::rename_person(&root, person_id, &updated_name)
                                    .map(|()| format!("Renamed to “{updated_name}”"))
                                    .map_err(|e| e.to_string());
                            AppMessage::PeopleMutationDone(res)
                        });
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            AppMessage::PeopleMerge => {
                if let PeopleSubView::PersonDetail {
                    person_id,
                    person_name,
                } = self.people_state.subview.clone()
                {
                    let people = self
                        .people_state
                        .overview
                        .as_ref()
                        .map(|o| o.items.clone())
                        .unwrap_or_default();
                    let init = PeopleTargetInit {
                        owner: self.window.as_window(),
                        library_root: self.settings.root.clone(),
                        mode: PeopleTargetMode::Merge {
                            source_person_id: person_id,
                            source_name: person_name,
                        },
                        people,
                    };
                    if let PeopleTargetResult::Selected(target_id) =
                        PeopleTargetDialog::run_until_event(init).await?
                    {
                        let root = self.settings.root.clone();
                        self.people_state.subview = PeopleSubView::Overview;
                        self.sync_people_chrome()?;
                        spawn_blocking_msg(self.async_bridge.sender(), move || {
                            let res = catalog_people::merge_people(&root, person_id, target_id)
                                .map(|()| "Merged people".to_owned())
                                .map_err(|e| e.to_string());
                            AppMessage::PeopleMutationDone(res)
                        });
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            AppMessage::PeopleDelete => {
                if let PeopleSubView::PersonDetail {
                    person_id,
                    person_name,
                } = self.people_state.subview.clone()
                {
                    let init = AlbumMoveConfirmInit {
                        owner: self.window.as_window(),
                        title: "Delete Person".to_owned(),
                        body: format!(
                            "Delete person “{person_name}”? Their faces will become unnamed; no photo files are deleted."
                        ),
                        confirm_label: "Delete".to_owned(),
                        show_cancel: true,
                    };
                    if AlbumMoveConfirmDialog::run_until_event(init).await?
                        == ConfirmResult::Confirmed
                    {
                        let root = self.settings.root.clone();
                        self.people_state.subview = PeopleSubView::Overview;
                        self.sync_people_chrome()?;
                        spawn_blocking_msg(self.async_bridge.sender(), move || {
                            let res = catalog_people::delete_person(&root, person_id)
                                .map(|()| format!("Deleted “{person_name}”"))
                                .map_err(|e| e.to_string());
                            AppMessage::PeopleMutationDone(res)
                        });
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            AppMessage::CanvasA11yAction(req) => {
                let action = self
                    .people_a11y_snapshot
                    .as_ref()
                    .and_then(|snap| snap.action_for(req.target_node));
                if let Some(action) = action {
                    return self.handle_people_a11y_action(action).await;
                }
                Ok(false)
            }
            AppMessage::PeopleOverviewLoaded(res) => {
                if let Ok(page) = res {
                    self.people_state.overview = Some(page);
                    self.sync_people_accessibility();
                }
                Ok(true)
            }
            AppMessage::PeopleFacesLoaded {
                subview_tag,
                person_id,
                person_name,
                enter_triage,
                result,
            } => {
                if let Ok(page) = result {
                    if enter_triage {
                        let source = if subview_tag == 1 {
                            TriageQueueSource::Person
                        } else {
                            TriageQueueSource::ReviewQueue
                        };
                        self.people_state.enter_triage(
                            person_id,
                            person_name,
                            source,
                            page.items,
                            page.total,
                        );
                    } else {
                        self.people_state.faces = page.items;
                        self.people_state.faces_total = page.total;
                        self.people_state.faces_offset = page.offset;
                    }
                    self.sync_people_chrome()?;
                    self.sync_people_accessibility();
                }
                Ok(true)
            }
            AppMessage::PeopleMutationDone(res) => {
                match res {
                    Ok(msg) => {
                        self.people_state.status_banner = Some(msg.clone());
                        self.status_label.set_text(msg)?;
                    }
                    Err(err) => {
                        self.status_label.set_text(format!("People error: {err}"))?;
                    }
                }
                self.load_people_overview();
                Ok(true)
            }
            AppMessage::ImportBack => {
                self.exit_import_mode()?;
                Ok(true)
            }
            AppMessage::ImportRefreshSources => {
                self.refresh_import_sources_async();
                Ok(false)
            }
            AppMessage::ImportSourcesPollTick => {
                self.import_state.source_poll_scheduled = false;
                if self.directory_view_mode == DirectoryViewMode::Import
                    && !self.import_state.importing
                {
                    self.refresh_import_sources_async();
                }
                Ok(false)
            }
            AppMessage::ScannerPushPollTick => {
                self.import_state.push_poll_scheduled = false;
                if self.directory_view_mode == DirectoryViewMode::Import
                    && self.import_state.is_scanner_active()
                {
                    let changed = self.sync_push_engine()?;
                    self.schedule_scanner_push_poll();
                    return Ok(changed);
                }
                self.disarm_push_engine();
                Ok(false)
            }
            AppMessage::ImportLibraryIndexCount(count) => {
                self.import_state.library_index_count = count;
                self.sync_import_chrome()?;
                Ok(true)
            }
            AppMessage::ImportSourcesRefreshed(entries) => {
                let prev_active_path = self
                    .import_state
                    .active_source
                    .and_then(|idx| self.import_state.sources.get(idx))
                    .and_then(ImportSourceItem::folder_path)
                    .cloned();
                let prev_scanner_key = self
                    .import_state
                    .active_source
                    .and_then(|idx| self.import_state.sources.get(idx))
                    .and_then(ImportSourceItem::scanner_key)
                    .map(str::to_owned);
                let prev_was_scanner = self.import_state.is_scanner_active();
                let prev_folders: Vec<PathBuf> = self
                    .import_state
                    .sources
                    .iter()
                    .filter_map(|s| match s {
                        ImportSourceItem::Folder { path, .. } => Some(path.clone()),
                        _ => None,
                    })
                    .collect();

                let mut items: Vec<ImportSourceItem> = Vec::new();
                let mut seen_paths: HashSet<PathBuf> = HashSet::new();
                let mut scanners: Vec<ImportSourceItem> = Vec::new();
                for entry in entries {
                    match entry.kind {
                        SourceKind::Volume { .. } => {
                            if let Some(path) = entry.backing.root_path()
                                && seen_paths.insert(path.clone())
                            {
                                items.push(ImportSourceItem::Volume {
                                    label: entry.label,
                                    path,
                                    available: entry.capacity.map(|c| c.available),
                                    total: entry.capacity.map(|c| c.total),
                                });
                            }
                        }
                        SourceKind::Folder => {
                            if let Some(path) = entry.backing.root_path()
                                && path.is_dir()
                                && seen_paths.insert(path.clone())
                            {
                                items.push(ImportSourceItem::Folder {
                                    path,
                                    available: entry.capacity.map(|c| c.available),
                                    total: entry.capacity.map(|c| c.total),
                                });
                            }
                        }
                        SourceKind::Scanner { vendor, model } => {
                            let key = entry
                                .id
                                .as_str()
                                .strip_prefix("scanner:")
                                .unwrap_or(entry.id.as_str())
                                .to_owned();
                            let subtitle = if !model.is_empty() {
                                model
                            } else if !vendor.is_empty() {
                                vendor
                            } else {
                                "Network eSCL scanner".to_owned()
                            };
                            scanners.push(ImportSourceItem::Scanner {
                                label: entry.label,
                                model: subtitle,
                                key: Some(key),
                            });
                        }
                        SourceKind::Device { .. } => {}
                    }
                }
                for folder in prev_folders {
                    if folder.is_dir() && seen_paths.insert(folder.clone()) {
                        items.push(ImportSourceItem::Folder {
                            path: folder,
                            available: None,
                            total: None,
                        });
                    }
                }
                let inject_tour_placeholder = {
                    #[cfg(test)]
                    {
                        true
                    }
                    #[cfg(all(not(test), feature = "screenshot-tour"))]
                    {
                        super::screenshot_tour::tour_enabled()
                    }
                    #[cfg(all(not(test), not(feature = "screenshot-tour")))]
                    {
                        false
                    }
                };
                if scanners.is_empty() && inject_tour_placeholder {
                    items.push(ImportSourceItem::Scanner {
                        label: "Flatbed Scanner (eSCL)".to_owned(),
                        model: "Network eSCL scanner".to_owned(),
                        key: None,
                    });
                } else {
                    items.extend(scanners);
                }

                let list_changed = items != self.import_state.sources;
                if list_changed {
                    self.import_state.sources = items;
                    self.import_state.active_source = if prev_was_scanner {
                        prev_scanner_key
                            .as_deref()
                            .and_then(|k| {
                                self.import_state
                                    .sources
                                    .iter()
                                    .position(|s| s.scanner_key() == Some(k))
                            })
                            .or_else(|| {
                                self.import_state
                                    .sources
                                    .iter()
                                    .position(|s| matches!(s, ImportSourceItem::Scanner { .. }))
                            })
                    } else if let Some(path) = prev_active_path {
                        self.import_state
                            .sources
                            .iter()
                            .position(|s| s.folder_path() == Some(&path))
                    } else {
                        None
                    };
                    self.refresh_import_sources_list()?;
                }

                // If a real scanner is active and hasn't fetched capabilities yet
                // (or its key changed after reconnect), initiate capabilities fetch now.
                let active_scanner_key = self
                    .import_state
                    .active_source
                    .and_then(|idx| self.import_state.sources.get(idx))
                    .and_then(ImportSourceItem::scanner_key)
                    .map(str::to_owned);
                if let Some(key) = active_scanner_key {
                    let needs_caps = self.import_state.platen.scanner_key.as_deref()
                        != Some(key.as_str())
                        || (self.import_state.platen.endpoint.is_none()
                            && !self.import_state.platen.caps_loading);
                    if needs_caps {
                        let session_dir =
                            scanner_src::session_scan_dir(&self.settings.cache_root, &key);
                        let _ = scanner_src::prepare_session_dir(&session_dir);
                        self.start_scanner_caps_fetch(key);
                    }
                    self.schedule_scanner_push_poll();
                }

                if list_changed {
                    self.sync_import_chrome()?;
                }
                self.schedule_import_source_poll(Duration::from_secs(3));
                Ok(list_changed)
            }
            AppMessage::ImportSourceSelected => {
                let selected = self.import_state.row_to_source.iter().enumerate().find_map(
                    |(row, &src_opt)| {
                        self.import_sources_list
                            .is_selected(row)
                            .unwrap_or(false)
                            .then_some(src_opt)
                            .flatten()
                    },
                );
                if selected != self.import_state.active_source {
                    self.import_state.active_source = selected;
                    self.import_state.scroll_y = 0.0;
                    self.scan_active_import_source();
                    self.sync_scanner_combos()?;
                    self.sync_import_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::ImportBrowseFolder => {
                if let Some(dir) = FileBox::new()
                    .title("Choose Import Source Folder")
                    .open_folder(&self.window)?
                    .await?
                {
                    let folder = PathBuf::from(dir);
                    if folder.is_dir() {
                        let existing_idx = self.import_state.sources.iter().position(
                            |s| matches!(s, ImportSourceItem::Folder { path, .. } if path == &folder),
                        );
                        let idx = if let Some(idx) = existing_idx {
                            idx
                        } else {
                            let insert_at = self.import_state.sources.len();
                            self.import_state.sources.push(ImportSourceItem::Folder {
                                path: folder.clone(),
                                available: None,
                                total: None,
                            });
                            if !self.settings.import_recent_sources.contains(&folder) {
                                self.settings.import_recent_sources.insert(0, folder);
                                self.settings.import_recent_sources.truncate(8);
                                let _ = config::save(&self.settings_path, &self.settings);
                            }
                            insert_at
                        };
                        self.import_state.active_source = Some(idx);
                        self.refresh_import_sources_list()?;
                        self.scan_active_import_source();
                        self.sync_import_chrome()?;
                        self.update_header()?;
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            AppMessage::ImportSelectAll => {
                self.import_state.select_all();
                self.sync_import_chrome()?;
                Ok(true)
            }
            AppMessage::ImportSelectNew => {
                self.import_state.select_new_only();
                self.sync_import_chrome()?;
                Ok(true)
            }
            AppMessage::ImportSelectNone => {
                self.import_state.select_none();
                self.sync_import_chrome()?;
                Ok(true)
            }
            AppMessage::ImportPickDestination => {
                let current = self
                    .import_state
                    .destination_base
                    .clone()
                    .unwrap_or_else(|| self.settings.root.clone());
                let init = ImportDestInit {
                    owner: self.window.as_window(),
                    library_root: self.settings.root.clone(),
                    current,
                };
                if let ImportDestResult::Selected(dir) =
                    ImportDestinationDialog::run_until_event(init).await?
                {
                    self.import_state.destination_base = Some(dir);
                    self.sync_import_chrome()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::ImportPresetChanged => {
                if let Some(idx) = self.import_preset_combo.selection()?
                    && let Some(&(preset, _)) = ALL_PRESETS.get(idx)
                {
                    self.import_state.preset = preset;
                    self.settings.import_destination_preset = preset;
                    let _ = config::save(&self.settings_path, &self.settings);
                }
                Ok(true)
            }
            AppMessage::ImportDupsToggled => {
                let checked = self.import_dups_check.is_checked()?;
                self.import_state.include_duplicates = checked;
                self.settings.import_include_duplicates = checked;
                let _ = config::save(&self.settings_path, &self.settings);
                self.sync_import_chrome()?;
                Ok(true)
            }
            AppMessage::ImportRunOrCancel => {
                #[cfg(feature = "screenshot-tour")]
                if super::screenshot_tour::real_suite_tour_active() {
                    return Ok(false);
                }
                if self.import_state.importing {
                    if let Some(flag) = &self.import_state.cancel_flag {
                        flag.store(true, Ordering::Release);
                    }
                    self.status_label.set_text("Cancelling import…")?;
                    return Ok(true);
                }
                let Some(dest_base) = self.import_state.destination_base.clone() else {
                    return Ok(false);
                };
                let photos = self.import_state.selected_photos();
                if photos.is_empty() {
                    return Ok(false);
                }
                let plan = ImportPlan {
                    library_root: self.settings.root.clone(),
                    destination_base: dest_base,
                    photos,
                    preset: self.import_state.preset,
                };
                let cancel = Arc::new(AtomicBool::new(false));
                let progress = Arc::new(Mutex::new(ImportProgress::default()));
                self.import_state.importing = true;
                self.import_state.cancel_flag = Some(cancel.clone());
                self.import_progress.set_indeterminate(true)?;
                self.sync_import_chrome()?;
                self.status_label.set_text("Importing selected photos…")?;
                let broker = self.broker.clone();
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    match import::run_import_with_broker(
                        &plan,
                        &PathSource,
                        Some(&broker),
                        progress,
                        &cancel,
                    ) {
                        ImportStatus::Completed(report) => AppMessage::ImportRunFinished {
                            report,
                            cancelled: false,
                        },
                        ImportStatus::Cancelled(report) => AppMessage::ImportRunFinished {
                            report,
                            cancelled: true,
                        },
                    }
                });
                Ok(true)
            }
            AppMessage::ImportScanFinished(res) => {
                match res {
                    Ok(photos) => {
                        self.import_state.photos = photos;
                        self.import_state.duplicate_keys.clear();
                        self.import_state.select_new_only();
                        self.import_state.listing = ImportListing::Loaded;
                        let count = self.import_state.photos.len();
                        self.status_label
                            .set_text(format!("Found {count} importable photos"))?;
                    }
                    Err(err) => {
                        self.import_state.photos.clear();
                        self.import_state.selected_keys.clear();
                        self.import_state.listing = ImportListing::Error(err.into());
                    }
                }
                self.sync_import_chrome()?;
                self.sync_import_thumbnail_demand();
                Ok(true)
            }
            AppMessage::ImportRunFinished { report, cancelled } => {
                self.import_state.importing = false;
                self.import_state.cancel_flag = None;
                self.import_progress.set_indeterminate(false)?;
                let target = report.directories.first().cloned();
                if !report.directories.is_empty() {
                    self.reload_library_tree(target)?;
                }
                self.status_label.set_text(if cancelled {
                    format!("Import cancelled ({} copied)", report.copied_files)
                } else {
                    format!("Imported {} files", report.copied_files)
                })?;
                self.sync_import_chrome()?;
                let init = ImportReportInit {
                    owner: self.window.as_window(),
                    report,
                    cancelled,
                };
                let _ = ImportReportDialog::run_until_event(init).await?;
                Ok(true)
            }
            AppMessage::ScannerCapsLoaded {
                key,
                endpoint,
                result,
            } => {
                if self.import_state.platen.scanner_key.as_deref() != Some(key.as_str()) {
                    return Ok(false);
                }
                self.import_state.platen.caps_loading = false;
                match result {
                    Ok(caps) => {
                        if !caps.resolutions.is_empty()
                            && !caps.resolutions.contains(&self.import_state.platen.dpi)
                        {
                            self.import_state.platen.dpi = caps
                                .resolutions
                                .iter()
                                .copied()
                                .min_by_key(|&r| r.abs_diff(self.import_state.platen.dpi))
                                .unwrap_or(300);
                        }
                        if !caps.color_modes.is_empty()
                            && !caps
                                .color_modes
                                .iter()
                                .any(|cm| cm == self.import_state.platen.color.to_escl().as_str())
                        {
                            self.import_state.platen.color =
                                rekesz::config::ScanColorMode::default();
                        }
                        self.import_state.platen.endpoint = endpoint;
                        self.import_state.platen.caps = Some(caps);
                        self.import_state.platen.status = "Ready".to_owned();
                    }
                    Err(err) => {
                        self.import_state.platen.endpoint = None;
                        self.import_state.platen.caps = None;
                        self.import_state.platen.status = err;
                    }
                }
                self.sync_scanner_combos()?;
                self.sync_import_chrome()?;
                let _ = self.sync_push_engine();
                self.schedule_scanner_push_poll();
                Ok(true)
            }
            AppMessage::ScanFullArea => {
                self.import_state.platen.reset_full_area();
                self.sync_import_chrome()?;
                Ok(true)
            }
            AppMessage::ScanDpiChanged => {
                let dpis = self.import_state.platen.available_resolutions();
                if let Some(idx) = self.scan_dpi_combo.selection()?
                    && let Some(&dpi) = dpis.get(idx)
                {
                    self.import_state.platen.dpi = dpi;
                    self.settings.import_scan_dpi = dpi;
                    let _ = config::save(&self.settings_path, &self.settings);
                    self.sync_import_chrome()?;
                }
                Ok(true)
            }
            AppMessage::ScanColorChanged => {
                let colors = self.import_state.platen.available_color_modes();
                if let Some(idx) = self.scan_color_combo.selection()?
                    && let Some(&color) = colors.get(idx)
                {
                    self.import_state.platen.color = color;
                    self.settings.import_scan_color = color;
                    let _ = config::save(&self.settings_path, &self.settings);
                    self.sync_import_chrome()?;
                }
                Ok(true)
            }
            AppMessage::ScanPreview => {
                self.start_scanner_preview_job()?;
                Ok(true)
            }
            AppMessage::ScanRun => {
                self.start_scanner_page_job()?;
                Ok(true)
            }
            AppMessage::ScanPreviewFinished(res) => {
                self.import_state.platen.job_running = false;
                self.import_state.platen.job_cancel = None;
                match res {
                    Ok(decoded) => {
                        self.import_state.platen.preview = Some(decoded);
                        self.import_state.platen.status = "Ready".to_owned();
                    }
                    Err(err) => {
                        self.import_state.platen.status = err;
                    }
                }
                self.sync_import_chrome()?;
                Ok(true)
            }
            AppMessage::ScanPageFinished(res) => {
                self.import_state.platen.job_running = false;
                self.import_state.platen.job_cancel = None;
                match res {
                    Ok(path) => {
                        let meta = std::fs::metadata(&path).ok();
                        let name = path_display_name(&path);
                        let photo = ScannedPhoto {
                            directory: String::new(),
                            primary: ScannedFile {
                                backing: SourceBacking::Path(path),
                                name,
                                size: meta.as_ref().map_or(0, |m| m.len()),
                                modified: meta.and_then(|m| m.modified().ok()),
                            },
                            companion: None,
                        };
                        let key = photo.key();
                        self.import_state.photos.push(photo);
                        self.import_state.selected_keys.insert(key);
                        self.import_state.platen.status = "Ready".to_owned();
                        self.sync_import_thumbnail_demand();
                    }
                    Err(err) => {
                        self.import_state.platen.status = err;
                    }
                }
                self.sync_import_chrome()?;
                Ok(true)
            }
            #[cfg(feature = "screenshot-tour")]
            AppMessage::TourAdvance => {
                use super::screenshot_tour::{TourStepKind, emit, schedule_after, wait_for_next};
                let next = self.tour_runner.as_mut().and_then(|runner| {
                    runner
                        .next_step()
                        .map(|s| (s, runner.context.clone(), runner.capture_dir.clone()))
                });
                let Some((step, ctx, capture_dir)) = next else {
                    emit("REKESZ_SHOT_DONE");
                    sender.output(AppEvent::Closed);
                    return Ok(false);
                };
                if step.kind == TourStepKind::CaptureDialogs {
                    if let Some(dir) = capture_dir {
                        self.capture_all_dialogs_to(&dir).await?;
                    }
                    emit("REKESZ_SHOT_DONE");
                    sender.output(AppEvent::Closed);
                    return Ok(false);
                }
                let applied = match step.kind {
                    TourStepKind::GridInitial => true,
                    TourStepKind::GridDemo => {
                        if let Some(demo) = ctx.demo_dir {
                            let node = self.model.ensure_node(demo);
                            self.selected = node;
                            let dir = self.model.node(node).path.to_path_buf();
                            self.main_view = MainView::Dir(dir, ImageSelection::default());
                            self.rebuild_tree()?;
                            self.request_directory_load(node);
                            self.update_header()?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::GridEmptyFolders => {
                        let empty = ctx.empty_dir.or_else(|| {
                            let candidate = self.settings.root.join("Empty Album");
                            candidate.is_dir().then_some(candidate)
                        });
                        if let Some(dir_path) = empty {
                            let node = self.model.ensure_node(dir_path);
                            self.selected = node;
                            let dir = self.model.node(node).path.to_path_buf();
                            self.main_view = MainView::Dir(dir, ImageSelection::default());
                            self.rebuild_tree()?;
                            self.request_directory_load(node);
                            self.update_header()?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::GridSelection => {
                        let imgs = self.visible_grid_images();
                        if !imgs.is_empty()
                            && let MainView::Dir(_, sel) = &mut self.main_view
                        {
                            sel.select(0, false, false);
                            self.update_header()?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::ViewerFit => {
                        // Ensure we are back on root if GridEmptyFolders ran before us
                        let root_node = self.model.root();
                        if self.visible_grid_images().is_empty() {
                            self.selected = root_node;
                            let dir = self.model.node(root_node).path.to_path_buf();
                            self.main_view = MainView::Dir(dir, ImageSelection::default());
                            self.update_header()?;
                        }
                        let imgs = self.visible_grid_images();
                        if let Some(first) = imgs.first().cloned() {
                            self.open_image_in_viewer(first)?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::ViewerOneToOne => {
                        if matches!(self.main_view, MainView::Image(_))
                            && self.toggle_viewer_zoom()?
                        {
                            self.update_header()?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::DevelopInspector => {
                        self.show_develop_inspector = true;
                        self.develop_inspector_canvas.set_visible(true)?;
                        true
                    }
                    TourStepKind::ImportSources => {
                        self.show_develop_inspector = false;
                        self.develop_inspector_canvas.set_visible(false)?;
                        self.enter_import_mode()?;
                        true
                    }
                    TourStepKind::ImportListing => {
                        if let Some(idx) = self
                            .import_state
                            .sources
                            .iter()
                            .position(|s| matches!(s, ImportSourceItem::Folder { .. }))
                        {
                            self.import_state.active_source = Some(idx);
                            self.refresh_import_sources_list()?;
                            self.scan_active_import_source();
                            self.sync_import_chrome()?;
                            self.update_header()?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::ScannerPanel => {
                        if let Some(idx) = self
                            .import_state
                            .sources
                            .iter()
                            .position(|s| matches!(s, ImportSourceItem::Scanner { .. }))
                        {
                            self.import_state.active_source = Some(idx);
                            self.refresh_import_sources_list()?;
                            self.scan_active_import_source();
                            self.sync_scanner_combos()?;
                            self.sync_import_chrome()?;
                            self.update_header()?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::MapView => {
                        if self.story_studio.is_some() {
                            let _ = self.close_story_studio(true);
                        }
                        self.cancel_grid_hold_preview();
                        self.scheduler.clear_scope(STORY_PICKER_SCOPE);
                        self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                        if self.directory_view_mode == DirectoryViewMode::Import {
                            self.exit_import_mode()?;
                        }
                        self.directory_view_mode = DirectoryViewMode::Map;
                        self.sync_mode_switcher()?;
                        self.sync_map_photos();
                        self.schedule_map_render();
                        self.sync_people_chrome()?;
                        self.sync_stories_chrome()?;
                        self.sync_import_chrome()?;
                        self.update_header()?;
                        true
                    }
                    TourStepKind::PeopleOverview => {
                        if self.story_studio.is_some() {
                            let _ = self.close_story_studio(true);
                        }
                        self.cancel_grid_hold_preview();
                        self.scheduler.clear_scope(STORY_PICKER_SCOPE);
                        self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                        self.map_state.cancel_in_flight();
                        self.directory_view_mode = DirectoryViewMode::People;
                        self.load_people_overview();
                        self.sync_people_accessibility();
                        self.sync_mode_switcher()?;
                        self.sync_people_chrome()?;
                        self.sync_stories_chrome()?;
                        self.sync_import_chrome()?;
                        self.update_header()?;
                        true
                    }
                    TourStepKind::StoriesIndex => {
                        if self.story_studio.is_some() {
                            let _ = self.close_story_studio(true);
                        }
                        self.cancel_grid_hold_preview();
                        self.scheduler.clear_scope(PEOPLE_SCOPE);
                        self.scheduler.clear_scope(GRID_SCOPE);
                        self.scheduler.clear_scope(NEAR_GRID_SCOPE);
                        self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
                        self.scheduler.clear_scope(controller::MAP_CARD_SCOPE);
                        self.map_state.cancel_in_flight();
                        self.directory_view_mode = DirectoryViewMode::Stories;
                        self.load_stories_index_sync();
                        self.sync_mode_switcher()?;
                        self.sync_people_chrome()?;
                        self.sync_stories_chrome()?;
                        self.sync_import_chrome()?;
                        self.update_header()?;
                        true
                    }
                    TourStepKind::StoryStudio => {
                        self.cancel_grid_hold_preview();
                        self.scheduler.clear_scope(PEOPLE_SCOPE);
                        self.scheduler.clear_scope(GRID_SCOPE);
                        self.scheduler.clear_scope(NEAR_GRID_SCOPE);
                        self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
                        self.scheduler.clear_scope(controller::MAP_CARD_SCOPE);
                        self.map_state.cancel_in_flight();
                        self.directory_view_mode = DirectoryViewMode::Stories;
                        self.load_stories_index_sync();
                        if let Some(first_id) = self.stories_index.summaries.first().map(|s| s.id) {
                            self.open_story_in_studio_sync(first_id)?;
                            if let Some(studio) = self.story_studio.as_mut() {
                                studio.transient = true;
                            }
                            self.sync_mode_switcher()?;
                            self.update_header()?;
                            self.story_studio.is_some()
                        } else if !super::screenshot_tour::real_suite_tour_active() {
                            let mut demo = stories::Story::new_draft("Alpine Passes");
                            demo.subtitle = "Three days across high mountain roads".to_owned();
                            demo.blocks = vec![
                                StoryBlock::new_heading("Day 1 — Innsbruck to Cortina"),
                                StoryBlock::new_text(
                                    "Early start over Brenner and Passo Giau in crisp morning light.",
                                ),
                                StoryBlock::new_road_map(
                                    vec![
                                        stories::MapStop {
                                            label: "Innsbruck".to_owned(),
                                            lat: Some(47.2692),
                                            lon: Some(11.4041),
                                        },
                                        stories::MapStop {
                                            label: "Cortina d'Ampezzo".to_owned(),
                                            lat: Some(46.5405),
                                            lon: Some(12.1357),
                                        },
                                    ],
                                    stories::RouteProfile::Driving,
                                ),
                            ];
                            // Transient in-memory tour preview (never written to catalog).
                            self.open_loaded_story_in_studio(demo)?;
                            if let Some(studio) = self.story_studio.as_mut() {
                                studio.dirty = false;
                                studio.transient = true;
                            }
                            self.sync_mode_switcher()?;
                            self.update_header()?;
                            true
                        } else {
                            false
                        }
                    }
                    TourStepKind::JobQueuePanel => {
                        if self.story_studio.is_some() {
                            let _ = self.close_story_studio(true);
                        }
                        self.scheduler.clear_scope(STORY_PICKER_SCOPE);
                        self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                        self.directory_view_mode = DirectoryViewMode::Grid;
                        let root_node = self.model.root();
                        self.selected = root_node;
                        let dir = self.model.node(root_node).path.to_path_buf();
                        self.main_view = MainView::Dir(dir, ImageSelection::default());
                        self.show_job_queue = true;
                        self.job_queue_btn.set_checked(true)?;
                        self.activity_title_label.set_visible(true)?;
                        self.activity_pause_btn.set_visible(true)?;
                        self.activity_cancel_btn.set_visible(true)?;
                        self.activity_canvas.set_visible(true)?;
                        self.sync_mode_switcher()?;
                        self.sync_people_chrome()?;
                        self.sync_stories_chrome()?;
                        self.sync_import_chrome()?;
                        self.update_header()?;
                        true
                    }
                    TourStepKind::GridFinal => {
                        if self.story_studio.is_some() {
                            let _ = self.close_story_studio(true);
                        }
                        self.scheduler.clear_scope(STORY_PICKER_SCOPE);
                        self.scheduler.clear_scope(STORY_STRIP_SCOPE);
                        self.show_job_queue = false;
                        self.job_queue_btn.set_checked(false)?;
                        self.activity_title_label.set_visible(false)?;
                        self.activity_pause_btn.set_visible(false)?;
                        self.activity_cancel_btn.set_visible(false)?;
                        self.activity_canvas.set_visible(false)?;
                        self.directory_view_mode = DirectoryViewMode::Grid;
                        let dir = self.selected_dir_path();
                        self.main_view = MainView::Dir(dir, ImageSelection::default());
                        self.sync_stories_chrome()?;
                        self.sync_people_chrome()?;
                        self.sync_import_chrome()?;
                        self.sync_grid_chrome()?;
                        self.update_header()?;
                        true
                    }
                    TourStepKind::CaptureDialogs => unreachable!(),
                };
                if capture_dir.is_some() {
                    if applied {
                        schedule_after(
                            self.async_bridge.sender(),
                            Duration::from_millis(step.settle_ms),
                            AppMessage::TourCapture(step.id),
                        );
                    } else {
                        eprintln!("[grab] {} -> skipped", step.id);
                        schedule_after(
                            self.async_bridge.sender(),
                            Duration::from_millis(50),
                            AppMessage::TourAdvance,
                        );
                    }
                } else {
                    if applied {
                        emit(&format!("REKESZ_SHOT_READY:{}", step.id));
                        emit(&format!("REKESZ_SHOT_SETTLE:{}", step.settle_ms));
                    } else {
                        emit(&format!("REKESZ_SHOT_SKIP:{}", step.id));
                    }
                    wait_for_next(
                        self.async_bridge.sender(),
                        AppMessage::TourAdvance,
                        AppMessage::TourFinished,
                    );
                }
                Ok(true)
            }
            #[cfg(feature = "screenshot-tour")]
            AppMessage::TourCapture(id) => {
                if let Some(dir) = self
                    .tour_runner
                    .as_ref()
                    .and_then(|r| r.capture_dir.clone())
                {
                    let _ = std::fs::create_dir_all(&dir);
                    let path = dir.join(format!("{id}.png"));
                    let ok = self.window.grab_png(&path).unwrap_or(false);
                    eprintln!("[grab] {id}.png -> {}", if ok { "ok" } else { "miss" });
                }
                super::screenshot_tour::schedule_after(
                    self.async_bridge.sender(),
                    Duration::from_millis(50),
                    AppMessage::TourAdvance,
                );
                Ok(false)
            }
            #[cfg(feature = "screenshot-tour")]
            AppMessage::TourFinished => {
                super::screenshot_tour::emit("REKESZ_SHOT_DONE");
                sender.output(AppEvent::Closed);
                Ok(false)
            }
            AppMessage::AlbumMoveCompleted {
                work_id,
                album_name,
                new_parent,
                recovered,
                result,
            } => {
                self.work.finish(work_id);
                self.album_move_in_flight = false;
                self.tree_lookup.borrow_mut().move_in_flight = false;
                match result {
                    Ok(outcome) => {
                        self.apply_album_move_outcome(outcome)?;
                    }
                    Err(problem) => {
                        if !recovered.is_empty() {
                            let moves: Vec<(PathBuf, PathBuf)> = recovered
                                .into_iter()
                                .map(|(from, to)| {
                                    (self.settings.root.join(from), self.settings.root.join(to))
                                })
                                .collect();
                            self.apply_album_moves(&moves, None)?;
                        }
                        let body = format_move_problem(
                            &self.settings.root,
                            &album_name,
                            &new_parent,
                            &problem,
                        );
                        self.cancel_grid_hold_preview();
                        let init = AlbumMoveConfirmInit {
                            owner: self.window.as_window(),
                            title: "Album Move Failed".to_owned(),
                            body,
                            confirm_label: "OK".to_owned(),
                            show_cancel: false,
                        };
                        let _ = AlbumMoveConfirmDialog::run_until_event(init).await?;
                        let status = self.status_text();
                        self.status_label.set_text(status)?;
                    }
                }
                Ok(true)
            }
            AppMessage::AlbumRenameCompleted {
                work_id,
                album_name,
                new_name,
                recovered,
                result,
            } => {
                self.work.finish(work_id);
                self.album_move_in_flight = false;
                self.tree_lookup.borrow_mut().move_in_flight = false;
                match result {
                    Ok(outcome) => {
                        self.apply_album_move_outcome(outcome)?;
                    }
                    Err(problem) => {
                        if !recovered.is_empty() {
                            let moves: Vec<(PathBuf, PathBuf)> = recovered
                                .into_iter()
                                .map(|(from, to)| {
                                    (self.settings.root.join(from), self.settings.root.join(to))
                                })
                                .collect();
                            self.apply_album_moves(&moves, None)?;
                        }
                        let body = format_move_problem(
                            &self.settings.root,
                            &album_name,
                            &self.settings.root.join(&new_name),
                            &problem,
                        );
                        self.cancel_grid_hold_preview();
                        let init = AlbumMoveConfirmInit {
                            owner: self.window.as_window(),
                            title: "Album Rename Failed".to_owned(),
                            body,
                            confirm_label: "OK".to_owned(),
                            show_cancel: false,
                        };
                        let _ = AlbumMoveConfirmDialog::run_until_event(init).await?;
                        let status = self.status_text();
                        self.status_label.set_text(status)?;
                    }
                }
                Ok(true)
            }
            AppMessage::StoriesNew => {
                if self.story_create_in_flight {
                    return Ok(false);
                }
                self.story_create_in_flight = true;
                self.story_create_seq = self.story_create_seq.wrapping_add(1);
                self.story_open_seq = self.story_open_seq.wrapping_add(1);
                let seq = self.story_create_seq;
                let root = self.settings.root.clone();
                let broker = self.broker.clone();
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let cancel = AtomicBool::new(false);
                    let result = (|| -> Result<Box<Story>> {
                        let _io =
                            broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
                        let taken = catalog::stories::taken_slugs(&root, None).unwrap_or_default();
                        let mut draft = Story::new_draft("Untitled Story");
                        draft.slug = stories::unique_slug("Untitled Story", &taken);
                        draft.blocks.push(StoryBlock::new_heading("Day 1"));
                        draft.blocks.push(StoryBlock::new_text(""));
                        let saved = catalog::stories::save_story(&root, &draft)?;
                        Ok(Box::new(saved))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::StoryCreated { seq, root, result }
                });
                Ok(false)
            }
            AppMessage::StoriesOpenSelected => {
                if let Some(id) = self.stories_index.selected_story_id {
                    self.open_story_in_studio(id)?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoriesDeleteSelected => {
                if let Some(id) = self.stories_index.selected_story_id {
                    let title = self
                        .stories_index
                        .summaries
                        .iter()
                        .find(|s| s.id == id)
                        .map(|s| s.title.clone())
                        .unwrap_or_else(|| "this story".to_owned());
                    let init = AlbumMoveConfirmInit {
                        owner: self.window.as_window(),
                        title: "Delete Story".to_owned(),
                        body: format!(
                            "Permanently delete \"{title}\" and its story attachments? Library photos will not be deleted."
                        ),
                        confirm_label: "Delete".to_owned(),
                        show_cancel: true,
                    };
                    if AlbumMoveConfirmDialog::run_until_event(init).await?
                        != ConfirmResult::Confirmed
                    {
                        return Ok(false);
                    }
                    let root = self.settings.root.clone();
                    // Drop any queued saves for the deleted story so they cannot
                    // recreate or race after deletion.
                    self.pending_story_save_queue
                        .retain(|s| !(s.root == root && s.story.id == Some(id)));
                    if self.has_pending_story_save_for_id(&root, id) {
                        self.pending_after_story_saves
                            .push(AppMessage::StoryDeleteDeferred { root, id, title });
                        return Ok(false);
                    }
                    let broker = self.broker.clone();
                    spawn_blocking_msg(self.async_bridge.sender(), move || {
                        let cancel = Arc::new(AtomicBool::new(false));
                        let _task = broker.track_task(
                            TrackedTaskKind::StoryBuild,
                            format!("Deleting story \"{title}\""),
                            TaskPriority::Visible,
                            TrackedTaskStatus::Running,
                            Some(Arc::clone(&cancel)),
                        );
                        let result = (|| -> Result<()> {
                            let _io = broker
                                .acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel)
                                .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
                            if cancel.load(Ordering::Acquire) {
                                anyhow::bail!("cancelled");
                            }
                            catalog::stories::delete_story(&root, id)?;
                            Ok(())
                        })()
                        .map_err(|e| format!("{e:#}"));
                        AppMessage::StoryDeleted {
                            root,
                            deleted_id: id,
                            result,
                        }
                    });
                    return Ok(false);
                }
                Ok(false)
            }
            AppMessage::StoryDeleteDeferred { root, id, title } => {
                if root != self.settings.root {
                    return Ok(false);
                }
                let broker = self.broker.clone();
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let cancel = Arc::new(AtomicBool::new(false));
                    let _task = broker.track_task(
                        TrackedTaskKind::StoryBuild,
                        format!("Deleting story \"{title}\""),
                        TaskPriority::Visible,
                        TrackedTaskStatus::Running,
                        Some(Arc::clone(&cancel)),
                    );
                    let result = (|| -> Result<()> {
                        let _io = broker
                            .acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel)
                            .ok_or_else(|| anyhow::anyhow!("cancelled"))?;
                        if cancel.load(Ordering::Acquire) {
                            anyhow::bail!("cancelled");
                        }
                        catalog::stories::delete_story(&root, id)?;
                        Ok(())
                    })()
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::StoryDeleted {
                        root,
                        deleted_id: id,
                        result,
                    }
                });
                Ok(false)
            }
            AppMessage::StoriesOpenDeferred {
                seq,
                root,
                story_id,
            } => {
                if seq != self.story_open_seq
                    || root != self.settings.root
                    || self.directory_view_mode != DirectoryViewMode::Stories
                {
                    return Ok(false);
                }
                self.spawn_open_story_in_studio(seq, root, story_id);
                Ok(false)
            }
            AppMessage::StoriesSiteSettings => {
                let init = SiteSettingsDialogInit {
                    owner: self.window.as_window(),
                    config: self.stories_index.site_config.clone(),
                };
                if let SiteSettingsDialogResult::Save(cfg) =
                    SiteSettingsDialog::run_until_event(init).await?
                {
                    let cfg = *cfg;
                    self.story_site_config_seq = self.story_site_config_seq.wrapping_add(1);
                    let seq = self.story_site_config_seq;
                    let root = self.settings.root.clone();
                    let broker = self.broker.clone();
                    spawn_blocking_msg(self.async_bridge.sender(), move || {
                        let cancel = AtomicBool::new(false);
                        let result = (|| -> Result<Box<stories::SiteConfig>> {
                            let _io = broker.acquire(
                                ResourceKind::DiskIo,
                                TaskPriority::Visible,
                                &cancel,
                            );
                            catalog::stories::save_site_config(&root, &cfg)?;
                            Ok(Box::new(cfg))
                        })()
                        .map_err(|e| format!("{e:#}"));
                        AppMessage::StorySiteConfigSaved { seq, root, result }
                    });
                    return Ok(false);
                }
                Ok(false)
            }
            AppMessage::StoriesBuildSite => {
                if self.stories_index.build_in_progress {
                    if let Some(cancel) = &self.story_build_cancel {
                        cancel.store(true, Ordering::Release);
                    }
                    return Ok(false);
                }
                if self.story_draft_cancel.is_some() {
                    self.stories_index.status_banner = Some(
                        "Wait for story auto-draft to finish before exporting/building.".to_owned(),
                    );
                    return Ok(true);
                }
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                if let Err(err) = self.persist_active_story() {
                    self.stories_index.status_banner =
                        Some(format!("Cannot export invalid story: {err}"));
                    return Ok(true);
                }

                let active_story = self.story_studio.as_ref().map(|s| s.story.clone());
                let out_dir = if let Some(story) = &active_story {
                    let Some(picked) = FileBox::new()
                        .title(format!("Export \"{}\" HTML to Folder", story.title))
                        .open_folder(&self.window)?
                        .await?
                    else {
                        return Ok(false);
                    };
                    PathBuf::from(picked)
                } else {
                    match self.stories_index.site_config.output_dir.clone() {
                        Some(dir) => dir,
                        None => {
                            let Some(picked) = FileBox::new()
                                .title("Choose Static Site Output Folder")
                                .open_folder(&self.window)?
                                .await?
                            else {
                                return Ok(false);
                            };
                            let dir = PathBuf::from(picked);
                            self.stories_index.site_config.output_dir = Some(dir.clone());
                            self.story_site_config_seq = self.story_site_config_seq.wrapping_add(1);
                            let cfg_seq = self.story_site_config_seq;
                            let save_root = self.settings.root.clone();
                            let save_cfg = self.stories_index.site_config.clone();
                            let broker = self.broker.clone();
                            spawn_blocking_msg(self.async_bridge.sender(), move || {
                                let cancel = AtomicBool::new(false);
                                let result = (|| -> Result<Box<stories::SiteConfig>> {
                                    let _io = broker.acquire(
                                        ResourceKind::DiskIo,
                                        TaskPriority::Visible,
                                        &cancel,
                                    );
                                    catalog::stories::save_site_config(&save_root, &save_cfg)?;
                                    Ok(Box::new(save_cfg))
                                })()
                                .map_err(|e| format!("{e:#}"));
                                AppMessage::StorySiteConfigSaved {
                                    seq: cfg_seq,
                                    root: save_root,
                                    result,
                                }
                            });
                            dir
                        }
                    }
                };
                // For whole-site builds (reading all stories from SQLite), wait
                // for any in-flight/queued story saves to commit first so we
                // never export a pre-edit snapshot.
                if active_story.is_none()
                    && self.has_pending_story_saves_for_root(&self.settings.root)
                {
                    if !self
                        .pending_after_story_saves
                        .iter()
                        .any(|m| matches!(m, AppMessage::StoriesBuildSite))
                    {
                        self.pending_after_story_saves
                            .push(AppMessage::StoriesBuildSite);
                    }
                    self.stories_index.status_banner =
                        Some("Saving story changes before building site…".to_owned());
                    return Ok(true);
                }
                self.story_build_seq = self.story_build_seq.wrapping_add(1);
                let seq = self.story_build_seq;
                let lib_root = self.settings.root.clone();
                let progress_root = lib_root.clone();
                let site = self.stories_index.site_config.clone();
                let pipeline = self.render_pipeline.pipeline.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                self.story_build_cancel = Some(Arc::clone(&cancel));
                self.stories_index.build_in_progress = true;
                let start_msg = if let Some(story) = &active_story {
                    format!("Exporting \"{}\" HTML…", story.title)
                } else {
                    "Building static site…".to_owned()
                };
                self.stories_index.status_banner = Some(start_msg.clone());
                self.active_export_status = Some(start_msg.clone());
                let _ = self.story_progress.set_indeterminate(true);
                let _ = self.story_progress.set_visible(true);
                let work_id = self.work.start(start_msg);
                self.sync_stories_chrome()?;
                self.update_header()?;
                let tx = self.async_bridge.sender();
                let progress_tx = tx.clone();
                spawn_blocking_msg(tx, move || {
                    let result = (|| -> Result<SiteBuildReport> {
                        if let Some(story) = active_story {
                            export_single_story_html(
                                &lib_root,
                                &out_dir,
                                &site,
                                &story,
                                &pipeline,
                                &cancel,
                                |p| {
                                    let _ = progress_tx.unbounded_send(
                                        AppMessage::StoriesBuildProgress {
                                            seq,
                                            root: progress_root.clone(),
                                            label: format!(
                                                "{} ({}/{})",
                                                p.current_label, p.completed, p.total
                                            ),
                                            completed: p.completed,
                                            total: p.total,
                                        },
                                    );
                                },
                            )
                        } else {
                            let loaded = {
                                let _preload_task = pipeline.broker().track_task(
                                    TrackedTaskKind::StoryBuild,
                                    "Loading stories for static site build",
                                    TaskPriority::UserBatch,
                                    TrackedTaskStatus::Running,
                                    Some(Arc::clone(&cancel)),
                                );
                                let _io = pipeline
                                    .broker()
                                    .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, &cancel)
                                    .ok_or_else(|| anyhow::anyhow!("story build cancelled"))?;
                                let summaries = catalog::stories::list_story_summaries(&lib_root)?;
                                let mut loaded = Vec::with_capacity(summaries.len());
                                for s in summaries {
                                    if cancel.load(Ordering::Acquire) {
                                        anyhow::bail!("story build cancelled");
                                    }
                                    if let Some(full) =
                                        catalog::stories::load_story(&lib_root, s.id)?
                                    {
                                        loaded.push(full);
                                    }
                                }
                                loaded
                            };
                            // Include drafts automatically when no story has been marked Published yet,
                            // so local preview/export works seamlessly on draft stories too.
                            let has_published = loaded
                                .iter()
                                .any(|s| s.status == stories::StoryStatus::Published);
                            build_static_site(
                                &lib_root,
                                &out_dir,
                                &site,
                                &loaded,
                                !has_published,
                                &pipeline,
                                &cancel,
                                |p| {
                                    let _ = progress_tx.unbounded_send(
                                        AppMessage::StoriesBuildProgress {
                                            seq,
                                            root: progress_root.clone(),
                                            label: format!(
                                                "{} ({}/{})",
                                                p.current_label, p.completed, p.total
                                            ),
                                            completed: p.completed,
                                            total: p.total,
                                        },
                                    );
                                },
                            )
                        }
                    })()
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::StoriesBuildFinished {
                        work_id,
                        seq,
                        root: lib_root,
                        result,
                    }
                });
                Ok(true)
            }
            AppMessage::StoriesBuildProgress {
                seq,
                root,
                label,
                completed,
                total,
            } => {
                if seq == self.story_build_seq
                    && root == self.settings.root
                    && self.stories_index.build_in_progress
                {
                    if let Some(pct) = completed.saturating_mul(100).checked_div(total) {
                        let _ = self.story_progress.set_indeterminate(false);
                        let _ = self.story_progress.set_pos(pct.min(100));
                    } else {
                        let _ = self.story_progress.set_indeterminate(true);
                    }
                    self.stories_index.status_banner = Some(label.clone());
                    self.active_export_status = Some(label);
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoriesBuildFinished {
                work_id,
                seq,
                root,
                result,
            } => {
                self.work.finish(work_id);
                if seq != self.story_build_seq || root != self.settings.root {
                    self.update_header()?;
                    return Ok(false);
                }
                self.stories_index.build_in_progress = false;
                self.story_build_cancel = None;
                self.active_export_status = None;
                self.sync_story_progress_visibility();
                match result {
                    Ok(report) => {
                        self.stories_index.status_banner = Some(if report.stories_built == 0 {
                            format!(
                                "No stories to build yet (wrote empty site to {})",
                                report.output_dir.display()
                            )
                        } else if report.stories_built == 1 {
                            format!(
                                "Exported story HTML ({} photos rendered, {} cached) to {}",
                                report.photos_rendered,
                                report.photos_cached,
                                report.output_dir.display()
                            )
                        } else {
                            format!(
                                "Built {} stories ({} rendered, {} cached) to {}",
                                report.stories_built,
                                report.photos_rendered,
                                report.photos_cached,
                                report.output_dir.display()
                            )
                        });
                    }
                    Err(err) => {
                        self.stories_index.status_banner = Some(format!("Export failed: {err}"));
                    }
                }
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryStudioBack => {
                if self.close_story_studio(false)?
                    && self.in_flight_story_save.is_none()
                    && self.pending_story_save_queue.is_empty()
                {
                    self.load_stories_index();
                }
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryStudioMeta => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                let Some(current_id) = self.story_studio.as_ref().map(|s| s.story.id) else {
                    return Ok(false);
                };
                self.story_meta_seq = self.story_meta_seq.wrapping_add(1);
                let seq = self.story_meta_seq;
                let session_id = self.story_preview_session;
                let root = self.settings.root.clone();
                let broker = self.broker.clone();
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let cancel = AtomicBool::new(false);
                    let _io = broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
                    let taken_slugs: Vec<String> = catalog::stories::taken_slugs(&root, current_id)
                        .unwrap_or_default()
                        .into_iter()
                        .collect();
                    AppMessage::StoryMetaSlugsLoaded {
                        seq,
                        session_id,
                        root,
                        taken_slugs,
                    }
                });
                Ok(false)
            }
            AppMessage::StoryStudioViewModeChanged => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    self.sync_stories_chrome()?;
                    return Ok(true);
                }
                self.cancel_story_drag();
                let idx = self.story_view_combo.selection()?.unwrap_or(1);
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.view_mode = StudioViewMode::ALL
                        .get(idx)
                        .copied()
                        .unwrap_or(StudioViewMode::Split);
                }
                self.sync_stories_chrome()?;
                Ok(true)
            }
            AppMessage::StoryStudioThemeChanged => {
                let idx = self.story_theme_combo.selection()?.unwrap_or(0);
                let theme = match idx {
                    1 => Some(StoryTheme::Dark),
                    2 => Some(StoryTheme::Light),
                    _ => None,
                };
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.set_theme(theme);
                }
                self.refresh_story_preview_and_save();
                self.sync_stories_chrome()?;
                Ok(true)
            }
            AppMessage::StoryStudioViewportToggled => {
                let mobile = self.story_viewport_btn.is_checked()?;
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.viewport = if mobile {
                        PreviewViewport::Mobile
                    } else {
                        PreviewViewport::Desktop
                    };
                }
                self.sync_stories_chrome()?;
                Ok(true)
            }
            AppMessage::StoryStudioOpenBrowser => {
                if let Some(server) = &self.story_preview_server
                    && let Err(err) = open_localhost_url_in_browser(&server.story_url())
                {
                    self.stories_index.status_banner =
                        Some(format!("Could not open browser: {err}"));
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryStudioRawExport => {
                if self.story_raw_export_cancel.is_some() {
                    self.stories_index.status_banner =
                        Some("Raw export already in progress".to_owned());
                    return Ok(true);
                }
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                if let Err(err) = self.persist_active_story() {
                    self.stories_index.status_banner =
                        Some(format!("Cannot export invalid story: {err}"));
                    return Ok(true);
                }
                let Some(story) = self.story_studio.as_ref().map(|s| s.story.clone()) else {
                    return Ok(false);
                };
                let init = StoryRawExportDialogInit {
                    owner: self.window.as_window(),
                    story_title: story.title.clone(),
                    default_dir: self.stories_index.site_config.output_dir.clone(),
                };
                if let StoryRawExportDialogResult::Export {
                    destination,
                    image_mode,
                } = StoryRawExportDialog::run_until_event(init).await?
                {
                    self.story_raw_export_seq = self.story_raw_export_seq.wrapping_add(1);
                    let seq = self.story_raw_export_seq;
                    let lib_root = self.settings.root.clone();
                    let pipeline = self.render_pipeline.pipeline.clone();
                    let cancel = Arc::new(AtomicBool::new(false));
                    self.story_raw_export_cancel = Some(Arc::clone(&cancel));
                    let work_id = self.work.start(format!("Raw export: {}", story.title));
                    self.stories_index.status_banner =
                        Some("Exporting raw story bundle…".to_owned());
                    self.update_header()?;
                    let tx = self.async_bridge.sender();
                    spawn_blocking_msg(tx, move || {
                        let result = export_story_raw_bundle(
                            &lib_root,
                            &story,
                            &destination,
                            image_mode,
                            &pipeline,
                            &cancel,
                            |_| {},
                        )
                        .map_err(|e| format!("{e:#}"));
                        AppMessage::StoryStudioRawExportFinished {
                            work_id,
                            seq,
                            root: lib_root,
                            result,
                        }
                    });
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryStudioRawExportFinished {
                work_id,
                seq,
                root,
                result,
            } => {
                self.work.finish(work_id);
                if seq != self.story_raw_export_seq || root != self.settings.root {
                    self.update_header()?;
                    return Ok(false);
                }
                self.story_raw_export_cancel = None;
                match result {
                    Ok(report) => {
                        self.stories_index.status_banner = Some(format!(
                            "Raw exported {} images to {}",
                            report.images_exported,
                            report.bundle_dir.display()
                        ));
                    }
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("Raw export failed: {err}"));
                    }
                }
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryAddHeading => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.add_default_heading();
                }
                self.refresh_story_preview_and_save();
                self.sync_story_block_inspector()?;
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryAddText => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.add_default_text();
                }
                self.refresh_story_preview_and_save();
                self.sync_story_block_inspector()?;
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryAddPhotoGroup => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.add_default_photo_group();
                }
                self.refresh_story_preview_and_save();
                self.sync_story_block_inspector()?;
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryAddMap => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.add_default_map();
                }
                self.refresh_story_preview_and_save();
                self.sync_story_block_inspector()?;
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryAddVideo => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.add_default_video();
                }
                self.refresh_story_preview_and_save();
                self.sync_story_block_inspector()?;
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryBlockMoveUp => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                self.cancel_story_drag();
                let moved = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.move_block(&id, -1)
                } else {
                    false
                };
                if moved {
                    self.refresh_story_preview_and_save();
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryBlockMoveDown => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                self.cancel_story_drag();
                let moved = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.move_block(&id, 1)
                } else {
                    false
                };
                if moved {
                    self.refresh_story_preview_and_save();
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryBlockDelete => {
                self.cancel_story_drag();
                let deleted = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.delete_block(&id)
                } else {
                    false
                };
                if deleted {
                    self.cancel_in_flight_story_map_job();
                    self.cancel_in_flight_story_video_job();
                    self.refresh_story_preview_and_save();
                    self.sync_story_block_inspector()?;
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryGroupLayoutToggle => {
                if self.story_layout_popover.is_shown().unwrap_or(false) {
                    self.hide_story_layout_popover(true);
                } else {
                    self.open_story_layout_popover()?;
                }
                Ok(true)
            }
            AppMessage::StoryLayoutPopHover(pos) => {
                let hit = pos.and_then(|pt| self.story_layout_popover_state.hit(pt));
                if self.story_layout_popover_state.hovered_layout == hit {
                    return Ok(false);
                }
                self.story_layout_popover_state.hovered_layout = hit;
                self.apply_story_layout_hover_preview(hit);
                Ok(true)
            }
            AppMessage::StoryLayoutPopClick(pos) => {
                let Some(layout) = self.story_layout_popover_state.hit(pos) else {
                    return Ok(false);
                };
                let target_id = self
                    .story_layout_popover_state
                    .target_block_id
                    .clone()
                    .or_else(|| {
                        self.story_studio
                            .as_ref()
                            .and_then(|s| s.selected_block_id.clone())
                    });
                let had_preview = self.story_layout_popover_state.previewed_layout.is_some();
                self.hide_story_layout_popover(false);
                let changed = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = target_id
                {
                    studio.set_photo_group_layout(&id, layout)
                } else {
                    false
                };
                if changed {
                    self.refresh_story_preview_and_save();
                    self.sync_story_block_inspector()?;
                    self.sync_stories_chrome()?;
                } else if had_preview
                    && let (Some(studio), Some(server)) =
                        (&self.story_studio, &self.story_preview_server)
                {
                    server.update_story_async(
                        self.stories_index.site_config.clone(),
                        studio.story.clone(),
                    );
                }
                Ok(true)
            }
            AppMessage::StoryLayoutPopKeyDown(ev) => {
                if ev.code == KeyCode::Esc {
                    self.hide_story_layout_popover(true);
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryGroupBalance => {
                let mut dims = self.cached_dimensions_for_assets(&self.stories_canvas.asset_paths);
                if let Some(server) = &self.story_preview_server
                    && let Ok(snap) = server.state.snapshot.lock()
                {
                    for (&id, &d) in &snap.asset_dimensions {
                        dims.entry(id).or_insert(d);
                    }
                }
                let changed = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.balance_photo_group(&id, &dims)
                } else {
                    false
                };
                if changed {
                    self.refresh_story_preview_and_save();
                    if self.stories_index.status_banner.is_none() {
                        self.stories_index.status_banner =
                            Some("Balanced photo grid order to eliminate uneven rows".to_owned());
                    }
                    return Ok(true);
                }
                self.stories_index.status_banner =
                    Some("Photo grid is already optimally balanced".to_owned());
                Ok(true)
            }
            AppMessage::StoryBlockApplyEdit => {
                let changed = self.commit_pending_story_textbox_edit()?.unwrap_or(true);
                Ok(changed || self.stories_index.status_banner.is_some())
            }
            AppMessage::StoryPreviewActionReceived { session_id, action } => {
                if session_id != self.story_preview_session {
                    return Ok(false);
                }
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                self.cancel_story_drag();
                let changed = self
                    .story_studio
                    .as_mut()
                    .is_some_and(|studio| studio.apply_preview_action(action));
                if changed {
                    self.refresh_story_preview_and_save();
                    self.sync_story_block_inspector()?;
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoriesAutoDraft => {
                let images = self.visible_grid_images();
                let dir_path = self.selected_dir_path();
                let default_title = path_display_name(&dir_path);
                let default_sel = match &self.selection_mode {
                    GridSelectionMode::Viewer { name } | GridSelectionMode::Editor { name } => {
                        Some(name.clone())
                    }
                    GridSelectionMode::Default => None,
                };
                let sources = vec![stories::StorySource {
                    directory: dir_path,
                    default_selection_name: default_sel,
                }];
                self.launch_story_draft_dialog(images, None, default_title, sources)
                    .await
            }
            AppMessage::StoriesDraftProgress {
                seq,
                root,
                label,
                completed,
                total,
            } => {
                if seq == self.story_draft_seq
                    && root == self.settings.root
                    && self.story_draft_cancel.is_some()
                {
                    if let Some(pct) = completed.saturating_mul(100).checked_div(total) {
                        let _ = self.story_progress.set_indeterminate(false);
                        let _ = self.story_progress.set_pos(pct.min(100));
                    } else {
                        let _ = self.story_progress.set_indeterminate(true);
                    }
                    let display = if total > 0 {
                        format!("{label} ({completed}/{total})")
                    } else {
                        label
                    };
                    self.stories_index.status_banner = Some(display.clone());
                    self.active_export_status = Some(display);
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoriesDraftFinished {
                work_id,
                seq,
                root,
                result,
            } => {
                self.work.finish(work_id);
                if seq != self.story_draft_seq || root != self.settings.root {
                    self.update_header()?;
                    return Ok(false);
                }
                self.story_draft_cancel = None;
                self.active_export_status = None;
                self.sync_story_progress_visibility();
                match result {
                    Ok(boxed) => {
                        let DraftStoryFinishedPayload {
                            story: saved,
                            asset_paths,
                            summaries,
                            site_cfg,
                        } = *boxed;
                        self.refresh_story_usage_async();
                        if self.story_studio.is_some() && !self.close_story_studio(false)? {
                            self.sync_stories_chrome()?;
                            self.update_header()?;
                            return Ok(true);
                        }
                        if self.directory_view_mode == DirectoryViewMode::Import {
                            self.exit_import_mode()?;
                        }
                        if matches!(self.main_view, MainView::Image(_)) {
                            self.close_image_viewer()?;
                        }
                        self.map_state.cancel_in_flight();
                        self.cancel_grid_hold_preview();
                        self.active_grid_tooltip = None;
                        let _ = self.tooltip_popover.hide();
                        let _ = self.map_popover.hide();
                        let _ = self.sel_popover.hide();
                        let _ = self.workspace_canvas.set_cursor(CursorShape::Default);
                        self.scheduler.clear_scope(GRID_SCOPE);
                        self.scheduler.clear_scope(NEAR_GRID_SCOPE);
                        self.scheduler.clear_scope(IDLE_PREFETCH_SCOPE);
                        self.scheduler
                            .clear_scope(controller::FOCUSED_PREFETCH_SCOPE);
                        self.scheduler.clear_scope(controller::MAP_CARD_SCOPE);
                        self.scheduler.clear_scope(PEOPLE_SCOPE);
                        self.scheduler.clear_scope(controller::TRIAGE_SCOPE);
                        self.directory_view_mode = DirectoryViewMode::Stories;
                        if let Some(cfg) = site_cfg {
                            self.stories_index.site_config = cfg;
                        }
                        self.stories_index.summaries = summaries;
                        if let Some(id) = saved.id {
                            self.stories_index.selected_story_id = Some(id);
                        }
                        self.open_loaded_story_in_studio_with_assets(saved, Some(asset_paths))?;
                        self.sync_mode_switcher()?;
                        self.sync_people_chrome()?;
                        self.sync_import_chrome()?;
                        self.sync_stories_chrome()?;
                        self.update_header()?;
                    }
                    Err(err) => {
                        let msg = format!("Auto-draft failed: {err}");
                        self.stories_index.status_banner = Some(msg);
                        self.sync_stories_chrome()?;
                        self.update_header()?;
                    }
                }
                Ok(true)
            }
            AppMessage::StoryUsageLoaded { seq, root, usage } => {
                if seq != self.story_usage_seq || root != self.settings.root {
                    return Ok(false);
                }
                self.story_usage_by_path = usage;
                Ok(false)
            }
            AppMessage::StoryPickerSourceChanged => {
                if let Some(idx) = self.story_picker_source_combo.selection()?
                    && let Some(dir) = self.story_picker_dirs.get(idx).cloned()
                {
                    if let Some(studio) = self.story_studio.as_mut() {
                        studio.picker_active_dir = Some(dir.clone());
                        studio.picker_active_selection = studio
                            .story
                            .sources
                            .iter()
                            .find(|s| s.directory == dir)
                            .and_then(|s| s.default_selection_name.clone());
                    }
                    self.story_picker.active_dir = Some(dir.clone());
                    self.sync_story_picker_selections()?;
                    self.load_story_picker_dir_async(dir);
                    self.sync_stories_chrome()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryPickerPinFolder => {
                if self.story_studio.is_none() {
                    return Ok(false);
                }
                let Some(picked) = FileBox::new()
                    .title("Pin Library Folder to Story")
                    .open_folder(&self.window)?
                    .await?
                else {
                    return Ok(false);
                };
                self.story_pin_seq = self.story_pin_seq.wrapping_add(1);
                let seq = self.story_pin_seq;
                let session_id = self.story_preview_session;
                let root = self.settings.root.clone();
                let abs = PathBuf::from(picked);
                let broker = self.broker.clone();
                spawn_blocking_msg(self.async_bridge.sender(), move || {
                    let cancel = AtomicBool::new(false);
                    let result = (|| -> Result<PathBuf> {
                        let _io =
                            broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel);
                        let canon_root = std::fs::canonicalize(&root).map_err(|_| {
                            anyhow::anyhow!("Pinned folder could not be resolved on disk")
                        })?;
                        let canon_abs = std::fs::canonicalize(&abs).map_err(|_| {
                            anyhow::anyhow!("Pinned folder could not be resolved on disk")
                        })?;
                        if !canon_abs.is_dir() {
                            anyhow::bail!("Pinned path must be an existing folder");
                        }
                        let rel = canon_abs.strip_prefix(&canon_root).map_err(|_| {
                            anyhow::anyhow!(
                                "Pinned folder must be inside the current photo library"
                            )
                        })?;
                        let candidate = if rel.as_os_str().is_empty() {
                            root.clone()
                        } else {
                            root.join(rel)
                        };
                        catalog::stories::validate_story_source_dir(&root, &candidate)
                            .map_err(|err| anyhow::anyhow!("Cannot pin folder: {err}"))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::StoryPickerPinResolved {
                        seq,
                        session_id,
                        root,
                        result,
                    }
                });
                Ok(false)
            }
            AppMessage::StoryPickerUnpinFolder => {
                if let Some(dir) = self.story_picker.active_dir.clone() {
                    let unpinned = self
                        .story_studio
                        .as_mut()
                        .is_some_and(|studio| studio.unpin_source_folder(&dir));
                    if unpinned {
                        self.refresh_story_preview_and_save();
                        self.sync_story_picker_sources_and_load()?;
                        self.sync_stories_chrome()?;
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            AppMessage::StoryPickerSelectionChanged => {
                let sel_idx = self.story_picker_sel_combo.selection()?.unwrap_or(0);
                let chosen = self
                    .story_picker_sel_names
                    .get(sel_idx)
                    .and_then(|entry| entry.as_ref().map(|(_, _, key)| key.clone()));
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.picker_active_selection = chosen;
                }
                self.recompute_story_picker_candidates();
                self.sync_stories_chrome()?;
                Ok(true)
            }
            AppMessage::StoryPickerUnusedToggled => {
                let checked = self.story_picker_unused_check.is_checked()?;
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.picker_unused_only = checked;
                }
                self.recompute_story_picker_candidates();
                self.sync_stories_chrome()?;
                Ok(true)
            }
            AppMessage::StoryPickerAddSelected => {
                let chosen = self.story_picker.ordered_selected();
                self.add_paths_to_active_story(&chosen, true)
            }
            AppMessage::StoryPickerSetCover => {
                let chosen = self.story_picker.ordered_selected();
                if let Some(first) = chosen.first() {
                    return self.set_cover_from_path(first);
                }
                Ok(false)
            }
            AppMessage::StoryPickerDirLoaded {
                seq,
                root,
                dir,
                cancelled,
                result,
            } => {
                if seq == self.story_picker_load_seq {
                    self.story_picker_cancel = None;
                }
                if cancelled
                    || self.story_studio.is_none()
                    || seq != self.story_picker_load_seq
                    || root != self.settings.root
                    || self.story_picker.active_dir.as_ref() != Some(&dir)
                {
                    return Ok(false);
                }
                match result {
                    Ok((images, companions)) => {
                        self.companions.extend(companions);
                        self.story_picker.dir_images = images;
                        self.recompute_story_picker_candidates();
                        self.sync_stories_chrome()?;
                        Ok(true)
                    }
                    Err(err) => {
                        self.status_label
                            .set_text(format!("Story picker scan failed: {err}"))?;
                        Ok(false)
                    }
                }
            }
            AppMessage::StoriesIndexLoaded {
                seq,
                root,
                site_config,
                summaries,
                cover_paths,
            } => {
                if seq != self.story_index_load_seq || root != self.settings.root {
                    return Ok(false);
                }
                if let Some(cfg) = site_config {
                    self.stories_index.site_config = cfg;
                }
                if let Some(summaries) = summaries {
                    if self.story_studio.is_none() {
                        self.stories_canvas.asset_paths = cover_paths;
                    }
                    if self
                        .stories_index
                        .selected_story_id
                        .is_none_or(|id| !summaries.iter().any(|s| s.id == id))
                    {
                        self.stories_index.selected_story_id = summaries.first().map(|s| s.id);
                    }
                    self.stories_index.summaries = summaries;
                }
                if self.directory_view_mode == DirectoryViewMode::Stories {
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryOpenLoaded { seq, root, result } => {
                if seq != self.story_open_seq
                    || root != self.settings.root
                    || self.directory_view_mode != DirectoryViewMode::Stories
                {
                    return Ok(false);
                }
                match result {
                    Ok(Some((story, paths))) => {
                        self.open_loaded_story_in_studio_with_assets(*story, Some(paths))?;
                        Ok(true)
                    }
                    Ok(None) => {
                        self.stories_index.status_banner =
                            Some("Story could not be found in catalog".to_owned());
                        Ok(true)
                    }
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("Could not open story: {err}"));
                        Ok(true)
                    }
                }
            }
            AppMessage::StoryPersistFinished {
                seq,
                session_id,
                saved_revision,
                root,
                reload_index,
                result,
            } => {
                let is_latest_seq = seq == self.story_save_seq;
                if is_latest_seq {
                    self.in_flight_story_save = None;
                }
                if self.in_flight_story_save.is_none()
                    && let Some(next_save) = self.pending_story_save_queue.pop_front()
                {
                    self.spawn_story_save(next_save);
                }
                let queue_drained =
                    self.in_flight_story_save.is_none() && self.pending_story_save_queue.is_empty();
                if queue_drained && !self.pending_after_story_saves.is_empty() {
                    let deferred = std::mem::take(&mut self.pending_after_story_saves);
                    for msg in deferred {
                        sender.post(msg);
                    }
                }
                if root != self.settings.root {
                    return Ok(false);
                }
                match result {
                    Ok((saved, asset_paths)) => {
                        let mut needs_redraw = false;
                        if session_id == self.story_preview_session
                            && let Some(studio) = self.story_studio.as_mut()
                        {
                            studio.story.id = saved.id;
                            studio.story.updated_at = saved.updated_at;
                            if studio.revision == saved_revision && studio.dirty {
                                studio.dirty = false;
                                needs_redraw = true;
                            }
                            let prev_len = self.stories_canvas.asset_paths.len();
                            self.stories_canvas.asset_paths.extend(asset_paths);
                            if self.stories_canvas.asset_paths.len() != prev_len {
                                needs_redraw = true;
                            }
                            let cached_dims =
                                self.cached_dimensions_for_assets(&self.stories_canvas.asset_paths);
                            if let Some(server) = &self.story_preview_server {
                                server.seed_assets(
                                    &self.stories_canvas.asset_paths,
                                    &cached_dims,
                                    self.recipes.as_ref(),
                                );
                            }
                            self.recompute_story_picker_candidates();
                        }
                        self.refresh_story_usage_async();
                        if reload_index
                            && queue_drained
                            && self.directory_view_mode == DirectoryViewMode::Stories
                            && self.story_studio.is_none()
                        {
                            self.load_stories_index();
                        }
                        Ok(needs_redraw)
                    }
                    Err(err) => {
                        let show_error = is_latest_seq
                            && (session_id == self.story_preview_session
                                || (reload_index && self.story_studio.is_none()));
                        if reload_index
                            && queue_drained
                            && self.directory_view_mode == DirectoryViewMode::Stories
                            && self.story_studio.is_none()
                        {
                            self.load_stories_index();
                        }
                        if show_error {
                            self.stories_index.status_banner =
                                Some(format!("Story save failed: {err}"));
                            return Ok(true);
                        }
                        Ok(false)
                    }
                }
            }
            AppMessage::StoryCreated { seq, root, result } => {
                if seq == self.story_create_seq {
                    self.story_create_in_flight = false;
                }
                if seq != self.story_create_seq
                    || root != self.settings.root
                    || self.directory_view_mode != DirectoryViewMode::Stories
                {
                    return Ok(false);
                }
                match result {
                    Ok(saved) => {
                        if let Some(id) = saved.id {
                            self.stories_index.selected_story_id = Some(id);
                        }
                        self.open_loaded_story_in_studio_with_assets(*saved, Some(HashMap::new()))?;
                        Ok(true)
                    }
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("Could not create story: {err}"));
                        Ok(true)
                    }
                }
            }
            AppMessage::StoryDeleted {
                root,
                deleted_id,
                result,
            } => {
                if root != self.settings.root {
                    return Ok(false);
                }
                match result {
                    Ok(()) => {
                        if self.stories_index.selected_story_id == Some(deleted_id) {
                            self.stories_index.selected_story_id = None;
                        }
                        if self
                            .story_studio
                            .as_ref()
                            .is_some_and(|s| s.story.id == Some(deleted_id))
                        {
                            if let Some(studio) = self.story_studio.as_mut() {
                                studio.dirty = false;
                            }
                            let _ = self.close_story_studio(true);
                            self.stories_index.status_banner =
                                Some("The open story was deleted.".to_owned());
                        } else {
                            self.stories_index.status_banner = None;
                        }
                        self.refresh_story_usage_async();
                    }
                    Err(err) => {
                        self.stories_index.status_banner = Some(format!("Delete failed: {err}"));
                    }
                }
                self.load_stories_index();
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StorySiteConfigSaved { seq, root, result } => {
                if seq != self.story_site_config_seq || root != self.settings.root {
                    return Ok(false);
                }
                match result {
                    Ok(cfg) => {
                        let cfg = *cfg;
                        self.stories_index.site_config = cfg.clone();
                        if !self.stories_index.build_in_progress {
                            self.stories_index.status_banner = None;
                        }
                        if let (Some(studio), Some(server)) =
                            (&self.story_studio, &self.story_preview_server)
                        {
                            server.update_story_async(cfg, studio.story.clone());
                        }
                    }
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("Could not save site settings: {err}"));
                    }
                }
                self.sync_stories_chrome()?;
                Ok(true)
            }
            AppMessage::StoryMetaSlugsLoaded {
                seq,
                session_id,
                root,
                taken_slugs,
            } => {
                if seq != self.story_meta_seq
                    || session_id != self.story_preview_session
                    || root != self.settings.root
                {
                    return Ok(false);
                }
                let Some(story) = self.story_studio.as_ref().map(|s| s.story.clone()) else {
                    return Ok(false);
                };
                let init = StoryMetaDialogInit {
                    owner: self.window.as_window(),
                    story,
                    taken_slugs,
                };
                if let StoryMetaDialogResult::Save {
                    title,
                    slug,
                    subtitle,
                    published_at,
                    status,
                    theme,
                    location_label,
                } = StoryMetaDialog::run_until_event(init).await?
                {
                    if session_id != self.story_preview_session || root != self.settings.root {
                        return Ok(false);
                    }
                    if let Some(studio) = self.story_studio.as_mut() {
                        studio.update_metadata(controller::stories::StoryMetadataUpdate {
                            title,
                            slug,
                            subtitle,
                            published_at,
                            status,
                            theme,
                            location_label,
                        });
                    }
                    self.refresh_story_preview_and_save();
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryAddPathsResolved {
                session_id,
                root,
                paths,
                clear_picker_selection,
                result,
            } => {
                if session_id != self.story_preview_session
                    || root != self.settings.root
                    || self.story_studio.is_none()
                {
                    return Ok(false);
                }
                let id_map = match result {
                    Ok(m) => m,
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("Could not register photos: {err}"));
                        return Ok(true);
                    }
                };
                let ordered_ids: Vec<i64> = paths
                    .iter()
                    .filter_map(|p| id_map.get(p).copied())
                    .collect();
                if ordered_ids.is_empty() {
                    self.stories_index.status_banner =
                        Some("None of the selected files could be added to the story".to_owned());
                    return Ok(true);
                }
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                self.cancel_story_drag();
                for (p, &id) in &id_map {
                    self.stories_canvas.asset_paths.insert(id, p.clone());
                }
                if let Some(studio) = self.story_studio.as_mut() {
                    let target = studio.selected_block_id.clone();
                    studio.add_assets_to_photo_group(target.as_deref(), &ordered_ids);
                }
                if clear_picker_selection {
                    self.story_picker.selected_paths.clear();
                }
                self.refresh_story_preview_and_save();
                self.recompute_story_picker_candidates();
                self.sync_story_block_inspector()?;
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StorySetCoverResolved {
                seq,
                session_id,
                root,
                path,
                result,
            } => {
                if seq != self.story_cover_op_seq
                    || session_id != self.story_preview_session
                    || root != self.settings.root
                    || self.story_studio.is_none()
                {
                    return Ok(false);
                }
                let id_map = match result {
                    Ok(map) => map,
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("Could not set cover photo: {err}"));
                        return Ok(true);
                    }
                };
                let Some(&asset_id) = id_map.get(&path) else {
                    return Ok(false);
                };
                self.stories_canvas.asset_paths.insert(asset_id, path);
                if let Some(studio) = self.story_studio.as_mut() {
                    studio.set_cover_asset(Some(asset_id));
                }
                self.refresh_story_preview_and_save();
                self.recompute_story_picker_candidates();
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryPickerPinResolved {
                seq,
                session_id,
                root,
                result,
            } => {
                if seq != self.story_pin_seq
                    || session_id != self.story_preview_session
                    || root != self.settings.root
                    || self.story_studio.is_none()
                {
                    return Ok(false);
                }
                match result {
                    Ok(normalized) => {
                        if let Some(studio) = self.story_studio.as_mut() {
                            studio.pin_source_folder(normalized, None);
                        }
                        self.refresh_story_preview_and_save();
                        self.sync_story_picker_sources_and_load()?;
                        self.sync_stories_chrome()?;
                    }
                    Err(err) => {
                        self.stories_index.status_banner = Some(err);
                    }
                }
                Ok(true)
            }
            AppMessage::StoryPickerRedraw => {
                self.paint_story_picker_drawer(sender)?;
                Ok(false)
            }
            AppMessage::StoryPickerMouseDown(ev) => {
                if ev.button != MouseButton::Left || self.story_studio.is_none() {
                    return Ok(false);
                }
                match self.story_picker.hit(ev.pos).cloned() {
                    Some(StoryPickerHit::GroupHeader(group_key)) => {
                        self.story_picker.last_click = None;
                        if ev.modifiers.contains_primary() {
                            let group_paths = self.story_picker.paths_in_group(&group_key);
                            let all_selected = !group_paths.is_empty()
                                && group_paths
                                    .iter()
                                    .all(|p| self.story_picker.selected_paths.contains(p));
                            if all_selected {
                                for p in &group_paths {
                                    self.story_picker.selected_paths.remove(p);
                                }
                            } else {
                                self.story_picker.collapsed_groups.remove(&group_key);
                                for p in group_paths {
                                    self.story_picker.selected_paths.insert(p);
                                }
                            }
                        } else if !self.story_picker.collapsed_groups.remove(&group_key) {
                            self.story_picker.collapsed_groups.insert(group_key);
                        }
                        self.sync_stories_chrome()?;
                        return Ok(true);
                    }
                    Some(StoryPickerHit::Photo(path)) => {
                        let now = Instant::now();
                        let is_double = self.story_picker.last_click.as_ref().is_some_and(
                            |(prev_p, prev_t)| {
                                prev_p == &path
                                    && now.duration_since(*prev_t) <= Duration::from_millis(450)
                            },
                        );
                        self.story_picker.last_click = Some((path.clone(), now));
                        if is_double {
                            self.story_picker.last_click = None;
                            self.add_paths_to_active_story(std::slice::from_ref(&path), false)?;
                            return Ok(true);
                        }
                        if ev.modifiers.contains_primary() {
                            if !self.story_picker.selected_paths.remove(&path) {
                                self.story_picker.selected_paths.insert(path);
                            }
                        } else {
                            self.story_picker.selected_paths.clear();
                            self.story_picker.selected_paths.insert(path);
                        }
                        self.sync_stories_chrome()?;
                        return Ok(true);
                    }
                    None => {}
                }
                Ok(false)
            }
            AppMessage::StoryPickerMouseWheel(ev) => {
                if self.story_studio.is_none() {
                    return Ok(false);
                }
                let delta_px = match ev.mode {
                    WheelDeltaMode::Pixels => -ev.delta.y * GRID_WHEEL_PIXEL_SCALE,
                    _ => -ev.delta.y * SCROLL_WHEEL_STEP,
                };
                let view_h = self
                    .story_picker_canvas
                    .size()
                    .map(|s| s.height)
                    .unwrap_or(300.0);
                let max_scroll = (self.story_picker.total_height - view_h).max(0.0);
                let next = (self.story_picker.scroll_y + delta_px).clamp(0.0, max_scroll);
                if (next - self.story_picker.scroll_y).abs() > 0.5 {
                    self.story_picker.scroll_y = next;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::FfmpegAvailabilityProbed(available) => {
                self.ffmpeg_available = available;
                if self.directory_view_mode == DirectoryViewMode::Stories {
                    self.sync_stories_chrome()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryMapProfileChanged => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    self.sync_story_block_inspector()?;
                    self.sync_stories_chrome()?;
                    return Ok(true);
                }
                let idx = self.story_map_profile_combo.selection()?.unwrap_or(0);
                let profile = stories::RouteProfile::ALL
                    .get(idx)
                    .copied()
                    .unwrap_or_default();
                let changed = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.set_map_profile(&id, profile)
                } else {
                    false
                };
                if changed {
                    let cancelled = self.cancel_in_flight_story_map_job();
                    self.refresh_story_preview_and_save();
                    if cancelled {
                        self.sync_stories_chrome()?;
                    }
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryMapToggleAreaMode => {
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                let changed = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.toggle_map_area_mode(&id)
                } else {
                    false
                };
                if changed {
                    self.cancel_in_flight_story_map_job();
                    self.refresh_story_preview_and_save();
                    self.sync_story_block_inspector()?;
                    self.sync_stories_chrome()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryMapComputeRoute => {
                if self.story_map_job_cancel.is_some() {
                    return Ok(false);
                }
                if self.commit_pending_story_textbox_edit()?.is_err() {
                    return Ok(true);
                }
                let session_id = self.story_preview_session;
                let Some((story_uuid, block_id, mode)) =
                    self.story_studio.as_ref().and_then(|studio| {
                        let block = studio.selected_block()?;
                        if let StoryBlock::Map { id, mode, .. } = block {
                            Some((studio.story.uuid.clone(), id.clone(), mode.clone()))
                        } else {
                            None
                        }
                    })
                else {
                    return Ok(false);
                };

                let (needs_online, expected_labels, expect_area) = match &mode {
                    stories::MapMode::RoadRoute { stops, .. } => {
                        if stops.len() < 2 {
                            self.stories_index.status_banner = Some(
                                "Enter at least 2 destinations (one per line) to compute a road route."
                                    .to_owned(),
                            );
                            return Ok(true);
                        }
                        let labels: Vec<String> = stops.iter().map(|s| s.label.clone()).collect();
                        (true, labels, false)
                    }
                    stories::MapMode::AreaPins { pins, .. } => {
                        if pins.is_empty() {
                            self.stories_index.status_banner = Some(
                                "Enter at least 1 place or \"lat, lon\" coordinate (one per line)."
                                    .to_owned(),
                            );
                            return Ok(true);
                        }
                        let online = pins.iter().any(|p| {
                            (p.lat.is_none() || p.lon.is_none())
                                && stories::routing::parse_direct_lat_lon(&p.label).is_none()
                        });
                        let labels: Vec<String> = pins.iter().map(|p| p.label.clone()).collect();
                        (online, labels, true)
                    }
                    stories::MapMode::GpxTrack { .. } => return Ok(false),
                };

                if needs_online
                    && self.settings.online_map_permission == OnlineMapPermission::Unknown
                {
                    let init = OnlineMapConsentInit {
                        owner: self.window.as_window(),
                    };
                    match OnlineMapConsentDialog::run_until_event(init).await? {
                        OnlineMapConsentResult::Enabled => {
                            self.settings.online_map_permission = OnlineMapPermission::Enabled;
                            let _ = config::save(&self.settings_path, &self.settings);
                        }
                        OnlineMapConsentResult::Disabled => {
                            self.settings.online_map_permission = OnlineMapPermission::Disabled;
                            let _ = config::save(&self.settings_path, &self.settings);
                        }
                        OnlineMapConsentResult::Dismissed => {}
                    }
                    let target_still_valid = self.story_studio.as_ref().is_some_and(|s| {
                        s.story.blocks.iter().any(|b| match b {
                            StoryBlock::Map { id, mode: m, .. } if id == &block_id => match m {
                                stories::MapMode::RoadRoute { stops, .. } => {
                                    !expect_area
                                        && stops.iter().map(|x| &x.label).eq(expected_labels.iter())
                                }
                                stories::MapMode::AreaPins { pins, .. } => {
                                    expect_area
                                        && pins.iter().map(|x| &x.label).eq(expected_labels.iter())
                                }
                                _ => false,
                            },
                            _ => false,
                        })
                    });
                    if self.story_preview_session != session_id
                        || !target_still_valid
                        || self.story_map_job_cancel.is_some()
                    {
                        return Ok(false);
                    }
                }

                let online_access =
                    OnlineMapAccess::from_permission(self.settings.online_map_permission);
                if needs_online && online_access.is_none() {
                    self.stories_index.status_banner = Some(
                        "Online maps are disabled — enable Online Maps to compute road routes, or import a local GPX file."
                            .to_owned(),
                    );
                    return Ok(true);
                }

                self.story_map_job_seq = self.story_map_job_seq.wrapping_add(1);
                let seq = self.story_map_job_seq;
                let cancel = Arc::new(AtomicBool::new(false));
                self.story_map_job_cancel = Some(Arc::clone(&cancel));
                let work_id = self.work.start("Computing story map…");
                self.stories_index.status_banner = Some("Computing story map…".to_owned());
                self.sync_stories_chrome()?;
                self.update_header()?;

                let root = self.settings.root.clone();
                let map_cache_root = self.settings.cache_root.join("map");
                let map_cache_bytes = self.settings.map_cache_bytes;
                let routing_settings = self.stories_index.site_config.routing_settings.clone();
                let map_theme = self
                    .story_studio
                    .as_ref()
                    .map(|s| s.story.effective_theme(&self.stories_index.site_config))
                    .unwrap_or(self.stories_index.site_config.default_theme);
                let broker = self.broker.clone();
                let tx = self.async_bridge.sender();

                spawn_blocking_msg(tx, move || {
                    let result = match mode {
                        stories::MapMode::RoadRoute { stops, profile } => {
                            let Some(access) = online_access else {
                                return AppMessage::StoryMapRouteFinished {
                                    work_id,
                                    seq,
                                    session_id,
                                    block_id,
                                    expected_labels,
                                    expect_area,
                                    result: Err("online maps disabled".to_owned()),
                                };
                            };
                            stories::routing::compute_and_cache_road_route(
                                &root,
                                &story_uuid,
                                &block_id,
                                stops,
                                profile,
                                &routing_settings,
                                &map_cache_root,
                                map_cache_bytes,
                                map_theme,
                                access,
                                &broker,
                                &cancel,
                            )
                            .map(|out| {
                                Box::new(StoryMapRoutePayload {
                                    stops: out.stops,
                                    area_view: None,
                                    route: out.cached_route,
                                    bounds: out.bounds,
                                })
                            })
                            .map_err(|e| format!("{e:#}"))
                        }
                        stories::MapMode::AreaPins { pins, .. } => {
                            stories::routing::cache_area_pins_and_snapshot(
                                &root,
                                &story_uuid,
                                &block_id,
                                pins,
                                &routing_settings,
                                &map_cache_root,
                                map_cache_bytes,
                                map_theme,
                                online_access,
                                &broker,
                                &cancel,
                            )
                            .map(|out| {
                                Box::new(StoryMapRoutePayload {
                                    stops: out.pins,
                                    area_view: Some((out.center_lat, out.center_lon, out.zoom)),
                                    route: out.cached_route,
                                    bounds: out.bounds,
                                })
                            })
                            .map_err(|e| format!("{e:#}"))
                        }
                        stories::MapMode::GpxTrack { .. } => {
                            Err("GPX map cannot compute road route".to_owned())
                        }
                    };
                    AppMessage::StoryMapRouteFinished {
                        work_id,
                        seq,
                        session_id,
                        block_id,
                        expected_labels,
                        expect_area,
                        result,
                    }
                });
                Ok(true)
            }
            AppMessage::StoryMapImportGpx => {
                if self.story_map_job_cancel.is_some() {
                    return Ok(false);
                }
                let session_id = self.story_preview_session;
                let Some((story_uuid, block_id)) = self.story_studio.as_ref().and_then(|studio| {
                    let block = studio.selected_block()?;
                    if let StoryBlock::Map { id, .. } = block {
                        Some((studio.story.uuid.clone(), id.clone()))
                    } else {
                        None
                    }
                }) else {
                    return Ok(false);
                };

                let Some(picked) = FileBox::new()
                    .title("Import GPX Track")
                    .add_filter(("GPX files", "*.gpx"))
                    .add_filter(("All files", "*.*"))
                    .open(&self.window)?
                    .await?
                else {
                    return Ok(false);
                };
                let target_still_valid = self.story_studio.as_ref().is_some_and(|s| {
                    s.story
                        .blocks
                        .iter()
                        .any(|b| matches!(b, StoryBlock::Map { id, .. } if id == &block_id))
                });
                if self.story_preview_session != session_id
                    || !target_still_valid
                    || self.story_map_job_cancel.is_some()
                {
                    return Ok(false);
                }
                let gpx_path = PathBuf::from(picked);

                self.story_map_job_seq = self.story_map_job_seq.wrapping_add(1);
                let seq = self.story_map_job_seq;
                let cancel = Arc::new(AtomicBool::new(false));
                self.story_map_job_cancel = Some(Arc::clone(&cancel));
                let work_id = self.work.start("Importing GPX track…");
                self.stories_index.status_banner = Some("Importing GPX track…".to_owned());
                self.sync_stories_chrome()?;
                self.update_header()?;

                let root = self.settings.root.clone();
                let map_cache_root = self.settings.cache_root.join("map");
                let map_cache_bytes = self.settings.map_cache_bytes;
                let map_theme = self
                    .story_studio
                    .as_ref()
                    .map(|s| s.story.effective_theme(&self.stories_index.site_config))
                    .unwrap_or(self.stories_index.site_config.default_theme);
                let online_access =
                    OnlineMapAccess::from_permission(self.settings.online_map_permission);
                let broker = self.broker.clone();
                let tx = self.async_bridge.sender();

                spawn_blocking_msg(tx, move || {
                    let result = stories::routing::import_gpx_and_cache(
                        &root,
                        &story_uuid,
                        &block_id,
                        &gpx_path,
                        &map_cache_root,
                        map_cache_bytes,
                        map_theme,
                        online_access,
                        &broker,
                        &cancel,
                    )
                    .map(|out| {
                        Box::new(StoryMapGpxPayload {
                            relative_path: out.gpx_relative_path,
                            label: out.label,
                            route: out.cached_route,
                            bounds: out.bounds,
                        })
                    })
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::StoryMapGpxFinished {
                        work_id,
                        seq,
                        session_id,
                        block_id,
                        result,
                    }
                });
                Ok(true)
            }
            AppMessage::StoryMapSeedFromPhotos => {
                if self.story_map_job_cancel.is_some() {
                    return Ok(false);
                }
                let session_id = self.story_preview_session;
                let Some((block_id, paths)) = self.story_studio.as_ref().and_then(|studio| {
                    let block = studio.selected_block()?;
                    if let StoryBlock::Map { id, .. } = block {
                        let asset_ids = studio.section_photo_asset_ids(id);
                        let paths: Vec<PathBuf> = asset_ids
                            .into_iter()
                            .filter_map(|aid| self.stories_canvas.asset_paths.get(&aid).cloned())
                            .collect();
                        Some((id.clone(), paths))
                    } else {
                        None
                    }
                }) else {
                    return Ok(false);
                };
                if paths.is_empty() {
                    self.stories_index.status_banner =
                        Some("No photos in this story section to seed GPS stops from.".to_owned());
                    return Ok(true);
                }

                self.story_map_job_seq = self.story_map_job_seq.wrapping_add(1);
                let seq = self.story_map_job_seq;
                let cancel = Arc::new(AtomicBool::new(false));
                self.story_map_job_cancel = Some(Arc::clone(&cancel));
                let work_id = self.work.start("Reading photo GPS…");
                self.stories_index.status_banner =
                    Some("Reading GPS coordinates from section photos…".to_owned());
                self.sync_stories_chrome()?;
                self.update_header()?;

                let broker = self.broker.clone();
                let tx = self.async_bridge.sender();
                spawn_blocking_msg(tx, move || {
                    let _task = broker.track_task(
                        TrackedTaskKind::StoryBuild,
                        "Seeding map stops from photo GPS",
                        TaskPriority::Visible,
                        TrackedTaskStatus::Running,
                        Some(Arc::clone(&cancel)),
                    );
                    let result = stories::draft::extract_gps_stops_from_paths_cancellable(
                        &paths, 2.0, 10, &broker, &cancel,
                    )
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::StoryMapSeedFinished {
                        work_id,
                        seq,
                        session_id,
                        block_id,
                        result,
                    }
                });
                Ok(true)
            }
            AppMessage::StoryMapRouteFinished {
                work_id,
                seq,
                session_id,
                block_id,
                expected_labels,
                expect_area,
                result,
            } => {
                self.work.finish(work_id);
                if seq != self.story_map_job_seq {
                    self.update_header()?;
                    return Ok(false);
                }
                self.story_map_job_cancel = None;
                let target_matches = session_id == self.story_preview_session
                    && self.story_studio.as_ref().is_some_and(|s| {
                        s.story.blocks.iter().any(|b| match b {
                            StoryBlock::Map { id, mode, .. } if id == &block_id => match mode {
                                stories::MapMode::RoadRoute { stops, .. } => {
                                    !expect_area
                                        && stops.iter().map(|x| &x.label).eq(expected_labels.iter())
                                }
                                stories::MapMode::AreaPins { pins, .. } => {
                                    expect_area
                                        && pins.iter().map(|x| &x.label).eq(expected_labels.iter())
                                }
                                _ => false,
                            },
                            _ => false,
                        })
                    });
                if !target_matches {
                    if self.stories_index.status_banner.as_deref() == Some("Computing story map…")
                    {
                        self.stories_index.status_banner = None;
                    }
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                match result {
                    Ok(payload) => {
                        let StoryMapRoutePayload {
                            stops,
                            area_view,
                            route,
                            bounds,
                        } = *payload;
                        let km = route.distance_meters / 1000.0;
                        if let Some(studio) = self.story_studio.as_mut()
                            && studio
                                .set_map_route_result(&block_id, stops, route, bounds, area_view)
                        {
                            self.refresh_story_preview_and_save();
                            if self.stories_index.status_banner.is_none() {
                                self.stories_index.status_banner = Some(if area_view.is_some() {
                                    "Area map snapshot updated".to_owned()
                                } else {
                                    format!("Route computed and cached ({km:.1} km)")
                                });
                            }
                            if self
                                .story_studio
                                .as_ref()
                                .and_then(|s| s.selected_block_id.as_deref())
                                == Some(block_id.as_str())
                            {
                                self.sync_story_block_inspector()?;
                            }
                        } else if self.stories_index.status_banner.as_deref()
                            == Some("Computing story map…")
                        {
                            self.stories_index.status_banner = None;
                        }
                    }
                    Err(err) => {
                        self.stories_index.status_banner = Some(format!("Map failed: {err}"));
                    }
                }
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryMapGpxFinished {
                work_id,
                seq,
                session_id,
                block_id,
                result,
            } => {
                self.work.finish(work_id);
                if seq != self.story_map_job_seq {
                    self.update_header()?;
                    return Ok(false);
                }
                self.story_map_job_cancel = None;
                let target_matches = session_id == self.story_preview_session
                    && self.story_studio.as_ref().is_some_and(|s| {
                        s.story
                            .blocks
                            .iter()
                            .any(|b| matches!(b, StoryBlock::Map { id, .. } if id == &block_id))
                    });
                if !target_matches {
                    if self.stories_index.status_banner.as_deref() == Some("Importing GPX track…")
                    {
                        self.stories_index.status_banner = None;
                    }
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                match result {
                    Ok(payload) => {
                        let StoryMapGpxPayload {
                            relative_path: rel,
                            label,
                            route,
                            bounds,
                        } = *payload;
                        let km = route.distance_meters / 1000.0;
                        if let Some(studio) = self.story_studio.as_mut()
                            && studio.set_map_gpx(&block_id, rel, label, route, bounds)
                        {
                            self.refresh_story_preview_and_save();
                            if self.stories_index.status_banner.is_none() {
                                self.stories_index.status_banner =
                                    Some(format!("Imported GPX track ({km:.1} km)"));
                            }
                            if self
                                .story_studio
                                .as_ref()
                                .and_then(|s| s.selected_block_id.as_deref())
                                == Some(block_id.as_str())
                            {
                                self.sync_story_block_inspector()?;
                            }
                        } else if self.stories_index.status_banner.as_deref()
                            == Some("Importing GPX track…")
                        {
                            self.stories_index.status_banner = None;
                        }
                    }
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("GPX import failed: {err}"));
                    }
                }
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryMapSeedFinished {
                work_id,
                seq,
                session_id,
                block_id,
                result,
            } => {
                self.work.finish(work_id);
                if seq != self.story_map_job_seq {
                    self.update_header()?;
                    return Ok(false);
                }
                self.story_map_job_cancel = None;
                let target_matches = session_id == self.story_preview_session
                    && self.story_studio.as_ref().is_some_and(|s| {
                        s.story.blocks.iter().any(|b| {
                            matches!(
                                b,
                                StoryBlock::Map {
                                    id,
                                    mode: stories::MapMode::RoadRoute { .. }
                                        | stories::MapMode::AreaPins { .. },
                                    ..
                                } if id == &block_id
                            )
                        })
                    });
                if !target_matches {
                    if self.stories_index.status_banner.as_deref()
                        == Some("Reading GPS coordinates from section photos…")
                    {
                        self.stories_index.status_banner = None;
                    }
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                match result {
                    Ok(stops) if stops.is_empty() => {
                        self.stories_index.status_banner =
                            Some("No GPS coordinates found in section photos.".to_owned());
                    }
                    Ok(stops) => {
                        let count = stops.len();
                        let changed = if let Some(studio) = self.story_studio.as_mut() {
                            let profile = studio
                                .story
                                .blocks
                                .iter()
                                .find(|b| b.id() == block_id)
                                .and_then(|b| match b {
                                    StoryBlock::Map {
                                        mode: stories::MapMode::RoadRoute { profile, .. },
                                        ..
                                    } => Some(*profile),
                                    _ => None,
                                })
                                .unwrap_or_default();
                            studio.update_map_stops(&block_id, stops, profile)
                        } else {
                            false
                        };
                        if changed {
                            self.refresh_story_preview_and_save();
                            if self.stories_index.status_banner.is_none() {
                                self.stories_index.status_banner = Some(format!(
                                    "Seeded {count} GPS stops from section photos — click Compute Route or Render Map."
                                ));
                            }
                            if self
                                .story_studio
                                .as_ref()
                                .and_then(|s| s.selected_block_id.as_deref())
                                == Some(block_id.as_str())
                            {
                                self.sync_story_block_inspector()?;
                            }
                        } else if self.stories_index.status_banner.as_deref()
                            == Some("Reading GPS coordinates from section photos…")
                        {
                            self.stories_index.status_banner =
                                Some("GPS stops already match section photos.".to_owned());
                        }
                    }
                    Err(err) => {
                        self.stories_index.status_banner = Some(format!("GPS seed stopped: {err}"));
                    }
                }
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryVideoPickLocal => {
                if self.story_video_job_cancel.is_some() {
                    return Ok(false);
                }
                let session_id = self.story_preview_session;
                let Some((story_uuid, block_id)) = self.story_studio.as_ref().and_then(|studio| {
                    let block = studio.selected_block()?;
                    if let StoryBlock::Video { id, .. } = block {
                        Some((studio.story.uuid.clone(), id.clone()))
                    } else {
                        None
                    }
                }) else {
                    return Ok(false);
                };

                let Some(picked) = FileBox::new()
                    .title("Attach Local Video")
                    .add_filter(("Video files", "*.mp4;*.mov;*.m4v;*.webm;*.ogv"))
                    .add_filter(("All files", "*.*"))
                    .open(&self.window)?
                    .await?
                else {
                    return Ok(false);
                };
                let target_still_valid = self.story_studio.as_ref().is_some_and(|s| {
                    s.story
                        .blocks
                        .iter()
                        .any(|b| matches!(b, StoryBlock::Video { id, .. } if id == &block_id))
                });
                if self.story_preview_session != session_id
                    || !target_still_valid
                    || self.story_video_job_cancel.is_some()
                {
                    return Ok(false);
                }
                let source_path = PathBuf::from(picked);

                self.story_video_job_seq = self.story_video_job_seq.wrapping_add(1);
                let seq = self.story_video_job_seq;
                let cancel = Arc::new(AtomicBool::new(false));
                self.story_video_job_cancel = Some(Arc::clone(&cancel));
                let work_id = self.work.start("Attaching video…");
                self.stories_index.status_banner = Some("Copying video into story…".to_owned());
                self.sync_stories_chrome()?;
                self.update_header()?;

                let root = self.settings.root.clone();
                let broker = self.broker.clone();
                let tx = self.async_bridge.sender();

                spawn_blocking_msg(tx, move || {
                    let result = (|| -> anyhow::Result<(String, Option<f32>)> {
                        let _task = broker.track_task(
                            TrackedTaskKind::StoryBuild,
                            "Attaching local video to story",
                            TaskPriority::Visible,
                            TrackedTaskStatus::Running,
                            Some(Arc::clone(&cancel)),
                        );
                        let ext = source_path
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_default();
                        if !matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "webm" | "ogv") {
                            anyhow::bail!(
                                "unsupported video extension \".{ext}\" (expected mp4, mov, m4v, webm, or ogv)"
                            );
                        }
                        let raw_stem = source_path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("video");
                        let safe_stem: String = raw_stem
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                    c.to_ascii_lowercase()
                                } else {
                                    '-'
                                }
                            })
                            .take(40)
                            .collect();
                        let safe_stem = safe_stem.trim_matches('-');
                        let safe_stem = if safe_stem.is_empty() {
                            "video"
                        } else {
                            safe_stem
                        };
                        let unique_id = stories::new_stable_id();
                        let short_id: String = unique_id.chars().take(8).collect();
                        let rel_path = format!("videos/{safe_stem}-{short_id}.{ext}");
                        let attach_dir = stories::story_attachments_dir(&root, &story_uuid)?;
                        let dest = attach_dir.join(&rel_path);
                        {
                            let Some(_io) =
                                broker.acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancel)
                            else {
                                anyhow::bail!("video attach cancelled");
                            };
                            stories::media::copy_atomic(&source_path, &dest, &cancel)?;
                        }
                        if cancel.load(Ordering::Acquire) {
                            let _ = std::fs::remove_file(&dest);
                            anyhow::bail!("video attach cancelled");
                        }
                        let aspect_ratio =
                            stories::media::probe_video_dimensions_cancellable(&dest, &cancel)
                                .map(|(w, h)| w as f32 / h as f32)
                                .filter(|r| r.is_finite() && (0.05..=20.0).contains(r));
                        if cancel.load(Ordering::Acquire) {
                            let _ = std::fs::remove_file(&dest);
                            anyhow::bail!("video attach cancelled");
                        }
                        Ok((rel_path, aspect_ratio))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    AppMessage::StoryVideoAttachFinished {
                        work_id,
                        seq,
                        session_id,
                        root,
                        story_uuid,
                        block_id,
                        result,
                    }
                });
                Ok(true)
            }
            AppMessage::StoryVideoUseExternal => {
                if self.story_video_job_cancel.is_some() {
                    return Ok(false);
                }
                let changed = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.set_external_video(
                        &id,
                        String::new(),
                        stories::ExternalVideoProvider::YouTube,
                        String::new(),
                        Some(16.0 / 9.0),
                    )
                } else {
                    false
                };
                if changed {
                    self.refresh_story_preview_and_save();
                    self.sync_story_block_inspector()?;
                    self.sync_stories_chrome()?;
                    return Ok(true);
                }
                Ok(false)
            }
            AppMessage::StoryVideoAttachFinished {
                work_id,
                seq,
                session_id,
                root,
                story_uuid,
                block_id,
                result,
            } => {
                self.work.finish(work_id);
                if seq != self.story_video_job_seq {
                    if let Ok((rel_path, _)) = result {
                        self.cleanup_orphaned_story_files(root, story_uuid, vec![rel_path]);
                    }
                    self.update_header()?;
                    return Ok(false);
                }
                self.story_video_job_cancel = None;
                let target_matches = session_id == self.story_preview_session
                    && self.story_studio.as_ref().is_some_and(|s| {
                        s.story
                            .blocks
                            .iter()
                            .any(|b| matches!(b, StoryBlock::Video { id, .. } if id == &block_id))
                    });
                if !target_matches {
                    if let Ok((rel_path, _)) = result {
                        self.cleanup_orphaned_story_files(root, story_uuid, vec![rel_path]);
                    }
                    if self.stories_index.status_banner.as_deref()
                        == Some("Copying video into story…")
                    {
                        self.stories_index.status_banner = None;
                    }
                    self.sync_stories_chrome()?;
                    self.update_header()?;
                    return Ok(true);
                }
                match result {
                    Ok((rel_path, aspect_ratio)) => {
                        if let Some(studio) = self.story_studio.as_mut()
                            && studio.set_local_video(
                                &block_id,
                                rel_path.clone(),
                                false,
                                aspect_ratio,
                            )
                        {
                            self.refresh_story_preview_and_save();
                            if self.stories_index.status_banner.is_none() {
                                self.stories_index.status_banner =
                                    Some(format!("Attached local video ({rel_path})"));
                            }
                            if self
                                .story_studio
                                .as_ref()
                                .and_then(|s| s.selected_block_id.as_deref())
                                == Some(block_id.as_str())
                            {
                                self.sync_story_block_inspector()?;
                            }
                        } else if self.stories_index.status_banner.as_deref()
                            == Some("Copying video into story…")
                        {
                            self.stories_index.status_banner = None;
                        }
                    }
                    Err(err) => {
                        self.stories_index.status_banner =
                            Some(format!("Video attach failed: {err}"));
                    }
                }
                self.sync_stories_chrome()?;
                self.update_header()?;
                Ok(true)
            }
            AppMessage::StoryVideoTranscodeToggled => {
                let checked =
                    self.story_video_transcode_check.is_checked()? && self.ffmpeg_available;
                let changed = if let Some(studio) = self.story_studio.as_mut()
                    && let Some(id) = studio.selected_block_id.clone()
                {
                    studio.set_local_video_transcode(&id, checked)
                } else {
                    false
                };
                if changed {
                    self.refresh_story_preview_and_save();
                    return Ok(true);
                }
                Ok(false)
            }
        }
    }

    fn render(&mut self, sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.window.client_size()?;
        let in_viewer = self.directory_view_mode == DirectoryViewMode::Grid
            && matches!(self.main_view, MainView::Image(_));
        let in_import = self.directory_view_mode == DirectoryViewMode::Import;

        let mut mode_row = StackPanel::new(Orient::Horizontal);
        for btn in &mut self.mode_switcher[..] {
            mode_row
                .push(btn)
                .width(58.0)
                .height(24.0)
                .valign(VAlign::Center)
                .finish();
        }
        let mut left_info = StackPanel::new(Orient::Horizontal);
        let mut right_actions = StackPanel::new(Orient::Horizontal);
        let mut header = if in_viewer {
            layout! {
                Grid::from_str("auto,1*,auto,auto,auto", "32").unwrap(),
                self.viewer_back_btn => { column: 0, row: 0, width: 68.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(8.0, 4.0, 6.0, 4.0) },
                self.breadcrumbs_label => { column: 1, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(4.0, 4.0, 8.0, 4.0) },
                self.viewer_faces_btn => { column: 2, row: 0, width: 74.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(2.0, 4.0, 2.0, 4.0) },
                self.viewer_zoom_btn => { column: 3, row: 0, width: 76.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(2.0, 4.0, 6.0, 4.0) },
                self.developed_btn => { column: 4, row: 0, width: 82.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 4.0, 10.0, 4.0) },
            }
        } else if in_import {
            layout! {
                Grid::from_str("1*,auto", "32").unwrap(),
                self.breadcrumbs_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(10.0, 4.0, 8.0, 4.0) },
                mode_row => { column: 1, row: 0, valign: VAlign::Center, margin: ui::margin_ltrb(4.0, 4.0, 10.0, 4.0) },
            }
        } else {
            left_info
                .push(&mut self.breadcrumbs_label)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(10.0, 0.0, 10.0, 0.0))
                .finish();
            left_info
                .push(&mut self.count_label)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 0.0, 8.0, 0.0))
                .finish();
            if self.sel_count_label.is_visible()? {
                left_info
                    .push(&mut self.sel_count_label)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(0.0, 0.0, 8.0, 0.0))
                    .finish();
            }

            right_actions
                .push(&mut mode_row)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 0.0, 10.0, 0.0))
                .finish();
            if self.sel_new_btn.is_visible()? {
                right_actions
                    .push(&mut self.sel_new_btn)
                    .width(26.0)
                    .height(24.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(0.0, 0.0, 2.0, 0.0))
                    .finish();
            }
            if self.sel_quick_btn.is_visible()? {
                right_actions
                    .push(&mut self.sel_quick_btn)
                    .width(64.0)
                    .height(24.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(0.0, 0.0, 10.0, 0.0))
                    .finish();
            }
            if self.developed_btn.is_visible()? {
                right_actions
                    .push(&mut self.developed_btn)
                    .width(82.0)
                    .height(24.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(0.0, 0.0, 10.0, 0.0))
                    .finish();
            }

            layout! {
                Grid::from_str("1*,auto", "32").unwrap(),
                left_info => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center },
                right_actions => { column: 1, row: 0, valign: VAlign::Center },
            }
        };
        let mut footer = layout! {
            Grid::from_str("1*,auto", "28").unwrap(),
            self.status_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(10.0, 2.0, 8.0, 2.0) },
            self.job_queue_btn => { column: 1, row: 0, width: 68.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(4.0, 2.0, 8.0, 2.0) },
        };

        let header_h: f64 = 32.0;
        let mut root = layout! {
            Grid::from_str("1*", "32,1*,auto").unwrap(),
            self.splitter => { column: 0, row: 1, min_height: 0.0, halign: HAlign::Stretch, valign: VAlign::Stretch },
            footer => { column: 0, row: 2 },
        };
        root.set_size(csize)?;

        // Compact right-anchored floating Activity popup above the bottom-right footer
        // (matching master's Activity popover shape instead of a full-width strip).
        if self.show_job_queue {
            let pop_w = ACTIVITY_POPUP_WIDTH.min((csize.width - 24.0).max(260.0));
            let pop_h = ACTIVITY_POPUP_HEIGHT.min((csize.height - 96.0).max(160.0));
            let pop_x = (csize.width - pop_w - 12.0).max(12.0);
            let pop_y = (csize.height - 32.0 - pop_h - 4.0).max(40.0);
            self.activity_canvas.set_loc(Point::new(pop_x, pop_y))?;
            self.activity_canvas.set_size(Size::new(pop_w, pop_h))?;
            let mut activity_bar = layout! {
                Grid::from_str("1*,auto,auto", "38").unwrap(),
                self.activity_title_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 4.0, 8.0, 4.0) },
                self.activity_pause_btn => { column: 1, row: 0, width: 62.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(4.0, 4.0, 4.0, 4.0) },
                self.activity_cancel_btn => { column: 2, row: 0, width: 92.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 4.0, 8.0, 4.0) },
            };
            activity_bar.set_rect(Rect::new(Point::new(pop_x, pop_y), Size::new(pop_w, 38.0)))?;
        }

        // Layout inside splitter panes
        let in_stories_now = self.directory_view_mode == DirectoryViewMode::Stories;
        let in_studio_now = in_stories_now && self.story_studio.is_some();
        let left_size = self.splitter.first_size()?;
        if !in_import && !in_studio_now {
            // Position the left-pane tree toolbar directly inside
            // [8, left_size.width - 6] so native Edit preferred-width hints and
            // narrow windows can never push controls into the right-pane header.
            let btn_w = 26.0;
            let btn_h = 24.0;
            let gap = 2.0;
            let btns_total = btn_w * 3.0 + gap * 2.0;
            let y = ((header_h - btn_h) * 0.5).floor();
            let avail_for_edit = left_size.width - 8.0 - 4.0 - btns_total - 6.0;
            let mut x = if avail_for_edit >= 24.0 {
                self.tree_filter_edit.set_visible(true)?;
                self.tree_filter_edit.set_loc(Point::new(8.0, y))?;
                self.tree_filter_edit
                    .set_size(Size::new(avail_for_edit, btn_h))?;
                8.0 + avail_for_edit + 4.0
            } else {
                self.tree_filter_edit.set_visible(false)?;
                (left_size.width - btns_total - 6.0).max(0.0)
            };
            self.tree_scroll_to_btn.set_loc(Point::new(x, y))?;
            self.tree_scroll_to_btn.set_size(Size::new(btn_w, btn_h))?;
            x += btn_w + gap;
            self.tree_collapse_all_btn.set_loc(Point::new(x, y))?;
            self.tree_collapse_all_btn
                .set_size(Size::new(btn_w, btn_h))?;
            x += btn_w + gap;
            self.tree_import_btn.set_loc(Point::new(x, y))?;
            self.tree_import_btn.set_size(Size::new(btn_w, btn_h))?;
        }
        if in_import {
            let mut sources_hdr = layout! {
                Grid::from_str("1*,auto", "auto").unwrap(),
                self.import_sources_heading => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(2.0, 2.0, 6.0, 2.0) },
                self.import_refresh_btn => { column: 1, row: 0, width: 66.0, height: 24.0, valign: VAlign::Center },
            };
            let mut sources_rail = layout! {
                Grid::from_str("1*", "auto,auto,1*,auto").unwrap(),
                self.import_back_btn => { column: 0, row: 0, height: 28.0, halign: HAlign::Stretch, margin: ui::margin_ltrb(8.0, 8.0, 8.0, 8.0) },
                sources_hdr => { column: 0, row: 1, margin: ui::margin_ltrb(8.0, 0.0, 8.0, 6.0) },
                self.import_sources_list => { column: 0, row: 2, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(8.0, 0.0, 8.0, 6.0) },
                self.import_browse_btn => { column: 0, row: 3, height: 28.0, halign: HAlign::Stretch, margin: ui::margin_ltrb(8.0, 0.0, 8.0, 8.0) },
            };
            sources_rail.set_rect(Rect::new(Point::zero(), left_size))?;
        } else if in_studio_now {
            let mut picker_hdr = layout! {
                Grid::from_str("1*,auto,auto", "26").unwrap(),
                self.story_picker_heading => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(2.0, 0.0, 4.0, 0.0) },
                self.story_picker_pin_btn => { column: 1, row: 0, width: 58.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 4.0, 0.0) },
                self.story_picker_unpin_btn => { column: 2, row: 0, width: 52.0, height: 24.0, valign: VAlign::Center },
            };
            let mut picker_actions = layout! {
                Grid::from_str("1*,1*", "26").unwrap(),
                self.story_picker_add_btn => { column: 0, row: 0, height: 24.0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 4.0, 0.0) },
                self.story_picker_cover_btn => { column: 1, row: 0, height: 24.0, halign: HAlign::Stretch, valign: VAlign::Center },
            };
            let mut picker_rail = layout! {
                Grid::from_str("1*", "34,28,28,24,32,1*").unwrap(),
                picker_hdr => { column: 0, row: 0, margin: ui::margin_ltrb(8.0, 6.0, 8.0, 2.0) },
                self.story_picker_source_combo => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(8.0, 2.0, 8.0, 2.0) },
                self.story_picker_sel_combo => { column: 0, row: 2, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(8.0, 2.0, 8.0, 2.0) },
                self.story_picker_unused_check => { column: 0, row: 3, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(8.0, 0.0, 8.0, 2.0) },
                picker_actions => { column: 0, row: 4, margin: ui::margin_ltrb(8.0, 2.0, 8.0, 4.0) },
                self.story_picker_canvas => { column: 0, row: 5, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(4.0, 0.0, 4.0, 4.0) },
            };
            picker_rail.set_rect(Rect::new(Point::zero(), left_size))?;
        } else {
            self.album_tree.set_loc(Point::zero())?;
            self.album_tree.set_size(left_size)?;
        }

        let right_size = self.splitter.second_size()?;
        // Option B: full-width top header row above the splitter; in library
        // modes its contents align to the right pane's left edge (never
        // overlapping the left tree toolbar), while in full-window Import mode
        // the header spans the full window width.
        let (header_x, header_w) = if in_import {
            (0.0, csize.width)
        } else {
            let hx = (csize.width - right_size.width).max(left_size.width);
            (hx, (csize.width - hx).max(0.0))
        };
        header.set_rect(Rect::new(
            Point::new(header_x, 0.0),
            Size::new(header_w, header_h),
        ))?;

        let in_stories = self.directory_view_mode == DirectoryViewMode::Stories;
        let in_story_studio = in_stories && self.story_studio.is_some();

        // C4 invariant: Develop Inspector lives strictly inside `splitter.second()`
        // below the full-width HeaderBar, and never appears in Import or Stories mode.
        let inspector_w =
            if !in_import && !in_stories && self.show_develop_inspector && right_size.width > 420.0
            {
                DEVELOP_INSPECTOR_WIDTH
            } else {
                0.0
            };
        let import_inspector_w = if in_import && right_size.width > 520.0 {
            IMPORT_INSPECTOR_WIDTH
        } else {
            0.0
        };
        let main_w = (right_size.width - inspector_w - import_inspector_w).max(0.0);

        let show_grid = self.is_grid_dir_view();
        let show_sel_bar = self.show_grid_selections_bar();
        let show_people = self.directory_view_mode == DirectoryViewMode::People
            && !matches!(self.main_view, MainView::Image(_));
        let has_banner = self.grid_banner_state().is_some();

        let banner_h: f64 = if has_banner { 34.0 } else { 0.0 };
        let content_top = banner_h;
        let in_scanner = in_import && self.import_state.is_scanner_active();
        let studio_preview_only = self
            .story_studio
            .as_ref()
            .is_some_and(|s| s.view_mode == StudioViewMode::Preview);
        let has_story_context_row = in_story_studio
            && !studio_preview_only
            && (self.story_group_layout_btn.is_visible()?
                || self.story_map_area_btn.is_visible()?
                || self.story_video_local_btn.is_visible()?);
        let sel_bar_h = if in_scanner {
            38.0
        } else if in_import {
            70.0
        } else if in_story_studio {
            if studio_preview_only {
                36.0
            } else if has_story_context_row {
                104.0
            } else {
                72.0
            }
        } else if in_stories || show_sel_bar || show_people {
            38.0
        } else {
            0.0
        };

        if let Some(banner) = self.grid_banner_state() {
            let banner_layout_key = Some((
                main_w.to_bits(),
                banner_h.to_bits(),
                self.scale_factor.to_bits(),
                banner.capture_order_available,
                banner.action_label,
            ));
            if self.last_banner_layout != banner_layout_key {
                match (
                    banner.capture_order_available,
                    banner.action_label.is_some(),
                ) {
                    (true, true) => {
                        let mut banner_grid = layout! {
                            Grid::from_str("1*,auto,auto", "1*").unwrap(),
                            self.grid_banner_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 2.0, 10.0, 2.0) },
                            self.grid_banner_capture_order_btn => { column: 1, row: 0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 2.0, 8.0, 2.0) },
                            self.grid_banner_action_btn => { column: 2, row: 0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 2.0, 10.0, 2.0) },
                        };
                        banner_grid
                            .set_rect(Rect::new(Point::zero(), Size::new(main_w, banner_h)))?;
                    }
                    (true, false) => {
                        let mut banner_grid = layout! {
                            Grid::from_str("1*,auto", "1*").unwrap(),
                            self.grid_banner_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 2.0, 10.0, 2.0) },
                            self.grid_banner_capture_order_btn => { column: 1, row: 0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 2.0, 10.0, 2.0) },
                        };
                        banner_grid
                            .set_rect(Rect::new(Point::zero(), Size::new(main_w, banner_h)))?;
                    }
                    (false, true) => {
                        let mut banner_grid = layout! {
                            Grid::from_str("1*,auto", "1*").unwrap(),
                            self.grid_banner_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 2.0, 10.0, 2.0) },
                            self.grid_banner_action_btn => { column: 1, row: 0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 2.0, 10.0, 2.0) },
                        };
                        banner_grid
                            .set_rect(Rect::new(Point::zero(), Size::new(main_w, banner_h)))?;
                    }
                    (false, false) => {
                        let mut banner_grid = layout! {
                            Grid::from_str("1*", "1*").unwrap(),
                            self.grid_banner_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 2.0, 12.0, 2.0) },
                        };
                        banner_grid
                            .set_rect(Rect::new(Point::zero(), Size::new(main_w, banner_h)))?;
                    }
                }
                self.last_banner_layout = banner_layout_key;
            }
        } else {
            self.last_banner_layout = None;
        }

        if show_people {
            let mut people_bar = StackPanel::new(Orient::Horizontal);
            if self.people_back_btn.is_visible()? {
                people_bar
                    .push(&mut self.people_back_btn)
                    .width(96.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(10.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.people_search_edit.is_visible()? {
                people_bar
                    .push(&mut self.people_search_edit)
                    .width(190.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(10.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.people_sort_combo.is_visible()? {
                people_bar
                    .push(&mut self.people_sort_combo)
                    .width(142.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(4.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.people_whole_lib_check.is_visible()? {
                people_bar
                    .push(&mut self.people_whole_lib_check)
                    .width(120.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(6.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.people_triage_btn.is_visible()? {
                people_bar
                    .push(&mut self.people_triage_btn)
                    .width(80.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(4.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.people_rename_btn.is_visible()? {
                people_bar
                    .push(&mut self.people_rename_btn)
                    .width(86.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(4.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.people_merge_btn.is_visible()? {
                people_bar
                    .push(&mut self.people_merge_btn)
                    .width(80.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(4.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.people_delete_btn.is_visible()? {
                people_bar
                    .push(&mut self.people_delete_btn)
                    .width(76.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(4.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            people_bar.set_rect(Rect::new(
                Point::new(0.0, content_top),
                Size::new(main_w, sel_bar_h),
            ))?;
        }

        if show_sel_bar {
            let mut sel_bar = StackPanel::new(Orient::Horizontal);
            sel_bar
                .push(&mut self.sel_all_btn)
                .width(56.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(10.0, 4.0, 4.0, 4.0))
                .finish();
            if self.sel_chip_0.is_visible()? {
                sel_bar
                    .push(&mut self.sel_chip_0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(2.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.sel_chip_1.is_visible()? {
                sel_bar
                    .push(&mut self.sel_chip_1)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(2.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.sel_chip_2.is_visible()? {
                sel_bar
                    .push(&mut self.sel_chip_2)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(2.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.sel_more_btn.is_visible()? {
                sel_bar
                    .push(&mut self.sel_more_btn)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(2.0, 4.0, 4.0, 4.0))
                    .finish();
            }
            if self.sel_edit_btn.is_visible()? {
                sel_bar
                    .push(&mut self.sel_edit_btn)
                    .width(64.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(4.0, 4.0, 10.0, 4.0))
                    .finish();
            }
            sel_bar.set_rect(Rect::new(
                Point::new(0.0, content_top),
                Size::new(main_w, sel_bar_h),
            ))?;
        }

        if in_import {
            if in_scanner {
                let mut scan_hdr = layout! {
                    Grid::from_str("1*,auto", "38").unwrap(),
                    self.import_source_title => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 4.0, 8.0, 4.0) },
                    self.import_run_btn => { column: 1, row: 0, width: 148.0, height: 26.0, valign: VAlign::Center, margin: ui::margin_ltrb(4.0, 4.0, 12.0, 4.0) },
                };
                scan_hdr.set_rect(Rect::new(
                    Point::new(0.0, content_top),
                    Size::new(main_w, sel_bar_h),
                ))?;
            } else {
                let mut top_row = layout! {
                    Grid::from_str("1*,auto,auto,auto", "34").unwrap(),
                    self.import_source_title => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 4.0, 8.0, 2.0) },
                    self.import_sel_all_btn => { column: 1, row: 0, width: 72.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(2.0, 4.0, 2.0, 2.0) },
                    self.import_sel_new_btn => { column: 2, row: 0, width: 78.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 4.0, 2.0, 2.0) },
                    self.import_sel_none_btn => { column: 3, row: 0, width: 52.0, height: 24.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 4.0, 12.0, 2.0) },
                };
                let mut action_row = layout! {
                    Grid::from_str("auto,1*", "34").unwrap(),
                    self.import_run_btn => { column: 0, row: 0, width: 198.0, height: 26.0, valign: VAlign::Center, margin: ui::margin_ltrb(12.0, 2.0, 12.0, 4.0) },
                };
                let mut imp_hdr = layout! {
                    Grid::from_str("1*", "34,34").unwrap(),
                    top_row => { column: 0, row: 0 },
                    action_row => { column: 0, row: 1 },
                };
                imp_hdr.set_rect(Rect::new(
                    Point::new(0.0, content_top),
                    Size::new(main_w, sel_bar_h),
                ))?;
            }

            if import_inspector_w > 0.0 {
                let mut insp = layout! {
                    Grid::from_str("1*", "auto,auto,auto,auto,auto,auto,auto,1*,auto").unwrap(),
                    self.import_dest_heading => { column: 0, row: 0, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 12.0, 14.0, 6.0) },
                    self.import_dest_status => { column: 0, row: 1, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 2.0, 14.0, 6.0) },
                    self.import_dest_btn => { column: 0, row: 2, height: 28.0, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 16.0) },
                    self.import_layout_heading => { column: 0, row: 3, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 6.0) },
                    self.import_preset_combo => { column: 0, row: 4, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 10.0) },
                    self.import_dups_check => { column: 0, row: 5, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 8.0) },
                    self.import_index_label => { column: 0, row: 6, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 8.0) },
                    self.import_ready_label => { column: 0, row: 8, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 8.0, 14.0, 12.0) },
                };
                insp.set_rect(Rect::new(
                    Point::new(main_w, 0.0),
                    Size::new(import_inspector_w, right_size.height),
                ))?;
            }
        }

        let canvas_y = content_top + sel_bar_h;
        let import_progress_active = in_import && self.import_state.importing;
        let story_progress_active = !import_progress_active
            && (self.stories_index.build_in_progress || self.story_draft_cancel.is_some());
        let progress_h = if import_progress_active || story_progress_active {
            24.0
        } else {
            0.0
        };
        let canvas_h = (right_size.height - canvas_y - progress_h).max(0.0);

        let scanner_ctrl_w = if in_scanner && main_w > 460.0 {
            256.0
        } else {
            0.0
        };
        let content_w = (main_w - scanner_ctrl_w).max(0.0);

        if scanner_ctrl_w > 0.0 {
            // Position scanner controls directly inside [content_w + 10, main_w - 14]
            // so Qt's Breeze QComboBox / QPushButton minimum size hints can never
            // overflow rightward into the Destination panel.
            let inner_x = content_w + 10.0;
            let inner_w = (scanner_ctrl_w - 24.0).max(160.0);
            let gap = 8.0;
            let half_w = ((inner_w - gap) / 2.0).floor();
            let full_btn_w = 82.0_f64.min((inner_w * 0.4).floor());
            let region_lbl_w = (inner_w - full_btn_w - 6.0).max(60.0);

            let mut cy = canvas_y + 12.0;
            self.scan_status_label.set_loc(Point::new(inner_x, cy))?;
            self.scan_status_label.set_size(Size::new(inner_w, 24.0))?;
            cy += 30.0;

            self.scan_region_label
                .set_loc(Point::new(inner_x, cy + 2.0))?;
            self.scan_region_label
                .set_size(Size::new(region_lbl_w, 20.0))?;
            self.scan_full_btn
                .set_loc(Point::new(inner_x + inner_w - full_btn_w, cy))?;
            self.scan_full_btn.set_size(Size::new(full_btn_w, 24.0))?;
            cy += 34.0;

            self.scan_dpi_combo.set_loc(Point::new(inner_x, cy))?;
            self.scan_dpi_combo.set_size(Size::new(half_w, 30.0))?;
            self.scan_color_combo
                .set_loc(Point::new(inner_x + half_w + gap, cy))?;
            self.scan_color_combo.set_size(Size::new(half_w, 30.0))?;
            cy += 38.0;

            self.scan_preview_btn.set_loc(Point::new(inner_x, cy))?;
            self.scan_preview_btn.set_size(Size::new(half_w, 30.0))?;
            self.scan_run_btn
                .set_loc(Point::new(inner_x + half_w + gap, cy))?;
            self.scan_run_btn.set_size(Size::new(half_w, 30.0))?;
            cy += 40.0;

            self.scan_batch_label.set_loc(Point::new(inner_x, cy))?;
            self.scan_batch_label.set_size(Size::new(inner_w, 24.0))?;
        }

        // Pre-sync vertical scrollbar visibility & range BEFORE positioning the
        // canvas and scrollbar so switching modes/drawers never leaves the
        // scrollbar at a stale coordinate from a previous view.
        if show_grid {
            let count = self.visible_grid_images().len();
            let est_metrics = GridMetrics::compute(
                Size::new(content_w, canvas_h),
                count,
                DEFAULT_THUMBNAIL_WIDTH,
            );
            self.sync_grid_scrollbar(est_metrics, canvas_h)?;
        } else if in_import && !in_scanner {
            self.sync_import_scrollbar(Size::new(content_w, canvas_h))?;
        } else {
            self.grid_scrollbar.set_visible(false)?;
        }

        let scrollbar_w = if self.grid_scrollbar.is_visible()? {
            16.0
        } else {
            0.0
        };
        let canvas_w = (content_w - scrollbar_w).max(0.0);

        if in_stories && !in_story_studio {
            let idx_scale = ((main_w - 24.0) / 604.0).clamp(0.74, 1.0);
            let mut idx_bar = StackPanel::new(Orient::Horizontal);
            idx_bar
                .push(&mut self.stories_new_btn)
                .width((104.0 * idx_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(10.0, 4.0, 6.0, 4.0))
                .finish();
            idx_bar
                .push(&mut self.stories_draft_btn)
                .width((96.0 * idx_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            idx_bar
                .push(&mut self.stories_open_btn)
                .width((68.0 * idx_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            idx_bar
                .push(&mut self.stories_delete_btn)
                .width((68.0 * idx_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 10.0, 4.0))
                .finish();
            idx_bar
                .push(&mut self.stories_site_settings_btn)
                .width((108.0 * idx_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            idx_bar
                .push(&mut self.stories_build_btn)
                .width((104.0 * idx_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 10.0, 4.0))
                .finish();
            idx_bar.set_rect(Rect::new(
                Point::new(0.0, content_top),
                Size::new(main_w, sel_bar_h),
            ))?;
            self.workspace_canvas.set_loc(Point::new(0.0, canvas_y))?;
            self.workspace_canvas
                .set_size(Size::new(canvas_w, canvas_h))?;
        } else if in_story_studio {
            // Row 1 (36px): Studio navigation, view mode, theme, preview & build controls
            let r1_scale = ((main_w - 62.0).max(160.0) / 720.0).min(1.0);
            let mut row1 = StackPanel::new(Orient::Horizontal);
            row1.push(&mut self.story_back_btn)
                .width((86.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(10.0, 4.0, 6.0, 4.0))
                .finish();
            row1.push(&mut self.story_meta_btn)
                .width((76.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            row1.push(&mut self.story_view_combo)
                .width((82.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            row1.push(&mut self.story_theme_combo)
                .width((96.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            row1.push(&mut self.story_viewport_btn)
                .width((106.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            row1.push(&mut self.story_browser_btn)
                .width((76.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            row1.push(&mut self.story_raw_export_btn)
                .width((94.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 6.0, 4.0))
                .finish();
            row1.push(&mut self.stories_build_btn)
                .width((104.0 * r1_scale).floor())
                .height(26.0)
                .valign(VAlign::Center)
                .margin(ui::margin_ltrb(0.0, 4.0, 10.0, 4.0))
                .finish();
            row1.set_rect(Rect::new(
                Point::new(0.0, content_top),
                Size::new(main_w, 36.0),
            ))?;

            // Row 2 (36px): Block insertion & manipulation bar
            let r2_scale = ((main_w - 56.0) / 456.0).clamp(0.75, 1.0);
            let mut row2 = StackPanel::new(Orient::Horizontal);
            for (btn, w) in [
                (&mut self.story_add_heading_btn, 56.0),
                (&mut self.story_add_text_btn, 62.0),
                (&mut self.story_add_photos_btn, 76.0),
                (&mut self.story_add_map_btn, 60.0),
                (&mut self.story_add_video_btn, 68.0),
                (&mut self.story_block_up_btn, 32.0),
                (&mut self.story_block_down_btn, 32.0),
                (&mut self.story_block_delete_btn, 64.0),
            ] {
                row2.push(btn)
                    .width((w * r2_scale).floor())
                    .height(24.0)
                    .valign(VAlign::Center)
                    .margin(ui::margin_ltrb(6.0, 4.0, 0.0, 4.0))
                    .finish();
            }
            row2.set_rect(Rect::new(
                Point::new(0.0, content_top + 36.0),
                Size::new(main_w, 36.0),
            ))?;

            // Row 3 (32px, contextual): Selected block inspector actions (never overflows Row 2)
            if has_story_context_row {
                let r3_scale = ((main_w - 48.0) / 470.0).clamp(0.74, 1.0);
                let mut row3 = StackPanel::new(Orient::Horizontal);
                if self.story_group_layout_btn.is_visible()? {
                    row3.push(&mut self.story_group_layout_btn)
                        .width((148.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(8.0, 3.0, 6.0, 3.0))
                        .finish();
                }
                if self.story_group_balance_btn.is_visible()? {
                    row3.push(&mut self.story_group_balance_btn)
                        .width((96.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(0.0, 3.0, 6.0, 3.0))
                        .finish();
                }
                if self.story_map_profile_combo.is_visible()? {
                    row3.push(&mut self.story_map_profile_combo)
                        .width((138.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(8.0, 3.0, 0.0, 3.0))
                        .finish();
                }
                if self.story_map_compute_btn.is_visible()? {
                    row3.push(&mut self.story_map_compute_btn)
                        .width((104.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(6.0, 3.0, 0.0, 3.0))
                        .finish();
                }
                if self.story_map_gpx_btn.is_visible()? {
                    row3.push(&mut self.story_map_gpx_btn)
                        .width((54.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(6.0, 3.0, 0.0, 3.0))
                        .finish();
                }
                if self.story_map_seed_btn.is_visible()? {
                    row3.push(&mut self.story_map_seed_btn)
                        .width((72.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(6.0, 3.0, 0.0, 3.0))
                        .finish();
                }
                if self.story_map_area_btn.is_visible()? {
                    row3.push(&mut self.story_map_area_btn)
                        .width((86.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(6.0, 3.0, 6.0, 3.0))
                        .finish();
                }
                if self.story_video_local_btn.is_visible()? {
                    row3.push(&mut self.story_video_local_btn)
                        .width((96.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(8.0, 3.0, 0.0, 3.0))
                        .finish();
                }
                if self.story_video_external_btn.is_visible()? {
                    row3.push(&mut self.story_video_external_btn)
                        .width((108.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(6.0, 3.0, 0.0, 3.0))
                        .finish();
                }
                if self.story_video_transcode_check.is_visible()? {
                    row3.push(&mut self.story_video_transcode_check)
                        .width((176.0 * r3_scale).floor())
                        .height(24.0)
                        .valign(VAlign::Center)
                        .margin(ui::margin_ltrb(8.0, 3.0, 6.0, 3.0))
                        .finish();
                }
                row3.set_rect(Rect::new(
                    Point::new(0.0, content_top + 72.0),
                    Size::new(main_w, 32.0),
                ))?;
            }

            let (view_mode, viewport) = self
                .story_studio
                .as_ref()
                .map(|s| (s.view_mode, s.viewport))
                .unwrap_or((StudioViewMode::Split, PreviewViewport::Desktop));
            let (editor_w, preview_x, preview_w) = match view_mode {
                StudioViewMode::Edit => (canvas_w, canvas_w, 0.0),
                StudioViewMode::Preview => (0.0, 0.0, canvas_w),
                StudioViewMode::Split => {
                    let half = (canvas_w * 0.5).floor();
                    (half, half, (canvas_w - half).max(0.0))
                }
            };

            let textbox_h = if self.story_block_textbox.is_visible()? && editor_w > 0.0 {
                120.0_f64.min(canvas_h)
            } else {
                0.0
            };
            let ed_canvas_h = (canvas_h - textbox_h).max(0.0);
            self.workspace_canvas.set_loc(Point::new(0.0, canvas_y))?;
            self.workspace_canvas
                .set_size(Size::new(editor_w, ed_canvas_h))?;
            if textbox_h > 0.0 {
                let tb_y = canvas_y + ed_canvas_h + 4.0;
                let apply_w = (editor_w * 0.35)
                    .clamp(56.0, 104.0)
                    .min((editor_w - 16.0).max(0.0));
                let tb_w = (editor_w - apply_w - 22.0).max(0.0);
                let apply_x = (8.0 + tb_w + 6.0).min((editor_w - apply_w - 8.0).max(8.0));
                self.story_block_textbox.set_loc(Point::new(8.0, tb_y))?;
                self.story_block_textbox
                    .set_size(Size::new(tb_w, (textbox_h - 8.0).max(0.0)))?;
                self.story_block_apply_btn
                    .set_loc(Point::new(apply_x, tb_y))?;
                self.story_block_apply_btn
                    .set_size(Size::new(apply_w, 28.0))?;
            }

            if preview_w > 0.0 {
                let (wv_x, wv_w) = if viewport == PreviewViewport::Mobile && preview_w > 410.0 {
                    let w = 390.0;
                    (preview_x + ((preview_w - w) * 0.5).floor(), w)
                } else {
                    (preview_x, preview_w)
                };
                self.story_webview.set_loc(Point::new(wv_x, canvas_y))?;
                self.story_webview.set_size(Size::new(wv_w, canvas_h))?;
            }
        } else {
            self.workspace_canvas.set_loc(Point::new(0.0, canvas_y))?;
            self.workspace_canvas
                .set_size(Size::new(canvas_w, canvas_h))?;
        }
        if progress_h > 0.0 {
            if import_progress_active {
                self.import_progress
                    .set_loc(Point::new(8.0, canvas_y + canvas_h + 2.0))?;
                self.import_progress
                    .set_size(Size::new((main_w - 16.0).max(40.0), 18.0))?;
            }
            if story_progress_active {
                self.story_progress
                    .set_loc(Point::new(8.0, canvas_y + canvas_h + 2.0))?;
                self.story_progress
                    .set_size(Size::new((main_w - 16.0).max(40.0), 18.0))?;
            }
        }
        if scrollbar_w > 0.0 {
            self.grid_scrollbar
                .set_loc(Point::new(canvas_w, canvas_y))?;
            self.grid_scrollbar
                .set_size(Size::new(scrollbar_w, canvas_h))?;
        }

        if inspector_w > 0.0 {
            self.develop_inspector_canvas
                .set_loc(Point::new(main_w, 0.0))?;
            self.develop_inspector_canvas
                .set_size(Size::new(inspector_w, right_size.height))?;
            let active_path = self.active_inspector_path();
            let active_name = active_path.as_deref().map(path_display_name);
            let active_recipe = active_path
                .as_ref()
                .and_then(|p| self.recipes.as_ref().and_then(|m| m.get(p)))
                .map(|entry| entry.recipe.clone());
            let insp_size = self.develop_inspector_canvas.size()?;
            let mut ctx = self.develop_inspector_canvas.context()?;
            paint_develop_inspector(
                &mut ctx,
                insp_size,
                active_name.as_deref(),
                active_recipe.as_ref(),
                self.developed,
                self.palette,
            )?;
        }

        self.paint_workspace_canvas(sender)?;
        self.paint_story_picker_drawer(sender)?;
        self.paint_story_layout_popover_canvas()?;
        self.paint_map_card_canvas(sender)?;

        // Paint the floating Activity popup AFTER the workspace canvas so on
        // Win32 Direct2D the foreground popup presents after the underlying grid.
        self.paint_activity_overlay()?;
        Ok(())
    }
}

#[cfg(all(test, not(feature = "native-ui")))]
mod stub_tests {
    use std::pin::pin;

    use futures::StreamExt;
    use test_r::test;
    use winio::{
        prelude::*,
        test_driver::{self, WidgetKind},
    };

    use rekesz::config::{
        AppSettings, Config, DEFAULT_FACE_WORKER_MEMORY_BYTES, DEFAULT_IMAGE_CACHE_SIZE,
        DEFAULT_MAP_CACHE_BYTES, DEFAULT_RENDER_CACHE_BYTES, FaceCropDiskCachePolicy,
        FaceGpuPolicy, FaceRecognitionSensitivity, MapSwitcherPlacement, OnlineMapPermission,
        PairPreference, ScanColorMode,
    };

    use super::{AppEvent, AppWindow};

    fn test_config(root: &std::path::Path, cache: &std::path::Path) -> Config {
        Config {
            settings: AppSettings {
                root: root.to_path_buf(),
                image_cache_size: DEFAULT_IMAGE_CACHE_SIZE,
                pair_preference: PairPreference::Raw,
                cache_root: cache.to_path_buf(),
                render_cache_bytes: DEFAULT_RENDER_CACHE_BYTES,
                job_parallelism: 2,
                raw_parallelism: 1,
                online_map_permission: OnlineMapPermission::Unknown,
                map_cache_bytes: DEFAULT_MAP_CACHE_BYTES,
                map_switcher_placement: MapSwitcherPlacement::Header,
                automatic_face_analysis: false,
                face_workers: 1,
                face_worker_memory_bytes: DEFAULT_FACE_WORKER_MEMORY_BYTES,
                face_crop_disk_cache: FaceCropDiskCachePolicy::MemoryOnly,
                face_gpu: FaceGpuPolicy::Off,
                face_recognition_sensitivity: FaceRecognitionSensitivity::Balanced,
                import_recent_sources: Vec::new(),
                import_destination_preset: rekesz::import::DestinationPreset::default(),
                import_include_duplicates: false,
                import_scan_dpi: 300,
                import_scan_color: ScanColorMode::Rgb,
                export: rekesz::export::ExportSettings::default(),
            },
            settings_path: cache.join("settings.json"),
        }
    }

    fn write_tiny_png(path: &std::path::Path) {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([80, 120, 180, 255]));
        img.save(path).unwrap();
    }

    async fn pump_until<T: Component>(
        stream: &mut std::pin::Pin<&mut impl futures::Stream<Item = RunEvent<T::Event, T::Error>>>,
        timeout: std::time::Duration,
        mut pred: impl FnMut() -> bool,
    ) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if pred() {
                return true;
            }
            let sleep = pin!(compio::time::sleep(std::time::Duration::from_millis(5)));
            match futures::future::select(stream.next(), sleep).await {
                futures::future::Either::Left((Some(RunEvent::UpdateErr(e)), _)) => {
                    panic!("unexpected update error: {e:?}");
                }
                futures::future::Either::Left((Some(RunEvent::RenderErr(e)), _)) => {
                    panic!("unexpected render error: {e:?}");
                }
                futures::future::Either::Left((None, _)) => break,
                _ => {}
            }
        }
        pred()
    }

    async fn pump_briefly<T: Component>(
        stream: &mut std::pin::Pin<&mut impl futures::Stream<Item = RunEvent<T::Event, T::Error>>>,
    ) {
        let sleep = pin!(compio::time::sleep(std::time::Duration::from_millis(15)));
        if let futures::future::Either::Left((Some(ev), _)) =
            futures::future::select(stream.next(), sleep).await
        {
            match ev {
                RunEvent::UpdateErr(e) => panic!("unexpected update error: {e:?}"),
                RunEvent::RenderErr(e) => panic!("unexpected render error: {e:?}"),
                _ => {}
            }
        }
    }

    #[test]
    fn winio_stub_boots_app_shell_menus_tree_and_quit_guard() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("Trips")).unwrap();
        let config = test_config(root.path(), cache.path());

        test_driver::reset();
        let app = App::builder().name("rekesz-stub-test").build().unwrap();
        app.block_on(async move {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            assert!(
                !test_driver::find_widgets_by_kind(WidgetKind::Window).is_empty(),
                "root window must be registered"
            );
            assert!(
                !test_driver::find_widgets_by_kind(WidgetKind::TreeView).is_empty(),
                "album tree must be registered"
            );
            assert!(
                !test_driver::find_widgets_by_kind(WidgetKind::Splitter).is_empty(),
                "sidebar splitter must be registered"
            );
            assert!(
                !test_driver::find_widgets_by_kind(WidgetKind::Canvas).is_empty(),
                "workspace canvas must be registered"
            );

            let quit_item = test_driver::find_menu_item_by_text("Quit Rekesz")
                .expect("Quit Rekesz menu item must exist");
            assert!(test_driver::trigger_menu_item(quit_item));

            let mut closed = false;
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(3)));
            if let futures::future::Either::Left((Some(ev), _)) =
                futures::future::select(stream.next(), timeout).await
            {
                match ev {
                    RunEvent::Event(AppEvent::Closed) => closed = true,
                    RunEvent::UpdateErr(err) => panic!("unexpected update error: {err:?}"),
                    RunEvent::RenderErr(err) => panic!("unexpected render error: {err:?}"),
                    _ => {}
                }
            }
            assert!(closed, "triggering Quit Rekesz must emit AppEvent::Closed");
            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_grid_keyboard_navigation_and_c3_banner_scoping() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        write_tiny_png(&root.path().join("a.png"));
        write_tiny_png(&root.path().join("b.png"));
        let config = test_config(root.path(), cache.path());

        test_driver::reset();
        let app = App::builder().name("rekesz-grid-test").build().unwrap();
        app.block_on(async move {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            let loaded =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Label, "2 photos").is_some()
                })
                .await;
            let label_texts: Vec<_> = test_driver::find_widgets_by_kind(WidgetKind::Label)
                .into_iter()
                .filter_map(test_driver::widget_text)
                .collect();
            assert!(
                loaded,
                "grid must load and display 2 photos; actual labels: {label_texts:?}"
            );

            // Inline selection actions ("Quick +") are visible in Grid mode; the
            // separate "All" selections chip row stays hidden when no saved
            // selections exist so we don't waste vertical chrome.
            let sel_quick =
                test_driver::find_widget(WidgetKind::Button, "Quick +").expect("Quick + button");
            let sel_all =
                test_driver::find_widget(WidgetKind::ToggleButton, "All").expect("All toggle");
            assert_eq!(test_driver::widget_visible(sel_quick), Some(true));
            assert_eq!(test_driver::widget_visible(sel_all), Some(false));

            // Clicking "Quick +" creates a quick selection and reveals the chip strip.
            assert!(test_driver::click_button(sel_quick));
            let chip_bar_shown =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(sel_all) == Some(true)
                })
                .await;
            assert!(
                chip_bar_shown,
                "Quick + must create a selection and reveal the selections bar"
            );

            // Switch to Map mode: Grid-only selection controls MUST be hidden (C3 invariant).
            let map_btn =
                test_driver::find_widget(WidgetKind::ToggleButton, "Map").expect("Map toggle");
            assert!(test_driver::click_button(map_btn));
            let hidden_in_map =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(sel_all) == Some(false)
                        && test_driver::widget_visible(sel_quick) == Some(false)
                })
                .await;
            assert!(
                hidden_in_map,
                "C3 invariant: grid selection controls must hide in Map mode"
            );

            // Switch back to Grid, navigate with Right arrow, press Enter to open viewer.
            let grid_btn =
                test_driver::find_widget(WidgetKind::ToggleButton, "Grid").expect("Grid toggle");
            assert!(test_driver::click_button(grid_btn));
            let shown_in_grid =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(sel_all) == Some(true)
                        && test_driver::widget_visible(sel_quick) == Some(true)
                })
                .await;
            assert!(
                shown_in_grid,
                "grid selection controls must reappear in Grid mode"
            );

            let canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)[0];
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Right, Modifiers::empty(), false)
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Enter, Modifiers::empty(), false)
            ));

            let entered_viewer =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(sel_all) == Some(false)
                        && test_driver::widget_visible(sel_quick) == Some(false)
                })
                .await;
            assert!(
                entered_viewer,
                "pressing Enter on a focused tile must enter Image Viewer and hide grid bar"
            );

            // Pressing Esc returns to Grid and restores grid bar.
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Esc, Modifiers::empty(), false)
            ));
            let returned_grid =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(sel_all) == Some(true)
                        && test_driver::widget_visible(sel_quick) == Some(true)
                })
                .await;
            assert!(returned_grid, "pressing Esc in viewer must return to Grid");

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_selection_crud_dialog_validates_and_creates() {
        use crate::winio_ui::dialogs::selection_crud::{
            SelectionCrudDialog, SelectionCrudInit, SelectionCrudMode, SelectionCrudResult,
        };

        test_driver::reset();
        let app = App::builder().name("rekesz-sel-crud-test").build().unwrap();
        app.block_on(async move {
            let window = Child::<Window>::init(()).await?;
            let init = SelectionCrudInit {
                owner: window.as_window(),
                mode: SelectionCrudMode::Create {
                    suggested_name: "Selection 1".to_owned(),
                },
                existing: Vec::new(),
            };
            let mut dlg = Root::<SelectionCrudDialog>::init(init).await?;
            let mut stream = pin!(dlg.run());

            let edit = test_driver::find_widgets_by_kind(WidgetKind::Edit)[0];
            assert!(test_driver::set_edit_text(edit, "Best Shots"));
            pump_briefly::<SelectionCrudDialog>(&mut stream).await;

            let create_btn =
                test_driver::find_widget(WidgetKind::Button, "Create").expect("Create button");
            assert!(test_driver::click_button(create_btn));

            let mut result = None;
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(3)));
            if let futures::future::Either::Left((Some(RunEvent::Event(r)), _)) =
                futures::future::select(stream.next(), timeout).await
            {
                result = Some(r);
            }
            assert_eq!(
                result,
                Some(SelectionCrudResult::Created("Best Shots".to_owned()))
            );
            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_image_viewer_zoom_nav_inspector_c4_and_activity_drawer() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        write_tiny_png(&root.path().join("a.png"));
        write_tiny_png(&root.path().join("b.png"));
        let config = test_config(root.path(), cache.path());

        test_driver::reset();
        let app = App::builder().name("rekesz-viewer-test").build().unwrap();
        app.block_on(async move {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            let loaded =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Label, "2 photos").is_some()
                })
                .await;
            assert!(loaded, "directory must load 2 photos");

            let canvases = test_driver::find_widgets_by_kind(WidgetKind::Canvas);
            assert!(
                canvases.len() >= 3,
                "workspace, inspector, and activity canvases exist"
            );
            let workspace_canvas = canvases[0];
            let inspector_canvas = canvases[1];
            let activity_canvas = canvases[2];
            let window_id = test_driver::find_widgets_by_kind(WidgetKind::Window)[0];
            let splitter_id = test_driver::find_widgets_by_kind(WidgetKind::Splitter)[0];

            // Select first image and press Enter to enter viewer.
            assert!(test_driver::canvas_key_down(
                workspace_canvas,
                KeyEvent::new(KeyCode::Home, Modifiers::empty(), false)
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_key_down(
                workspace_canvas,
                KeyEvent::new(KeyCode::Enter, Modifiers::empty(), false)
            ));
            let opened_a =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_text(window_id).as_deref() == Some("Rekesz — a.png")
                })
                .await;
            assert!(opened_a, "viewer must open a.png");

            // Mouse wheel down in Fit mode navigates to b.png; wheel up returns to a.png.
            assert!(test_driver::canvas_mouse_wheel(
                workspace_canvas,
                MouseWheelEvent::new(
                    Vector::new(0.0, -15.0),
                    WheelDeltaMode::Pixels,
                    Point::new(200.0, 200.0),
                    Modifiers::empty(),
                )
            ));
            let wheel_to_b =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_text(window_id).as_deref() == Some("Rekesz — b.png")
                })
                .await;
            assert!(wheel_to_b, "mouse wheel down in Fit viewer must advance to b.png");

            assert!(test_driver::canvas_mouse_wheel(
                workspace_canvas,
                MouseWheelEvent::new(
                    Vector::new(0.0, 15.0),
                    WheelDeltaMode::Pixels,
                    Point::new(200.0, 200.0),
                    Modifiers::empty(),
                )
            ));
            let wheel_back_a =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_text(window_id).as_deref() == Some("Rekesz — a.png")
                })
                .await;
            assert!(wheel_back_a, "mouse wheel up in Fit viewer must return to a.png");

            // Press Z to toggle 1:1 zoom -> cursor switches to OpenHand.
            assert!(test_driver::canvas_key_down(
                workspace_canvas,
                KeyEvent::new(KeyCode::Char('Z'), Modifiers::empty(), false)
            ));
            let zoomed =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::canvas_cursor(workspace_canvas) == Some(CursorShape::OpenHand)
                })
                .await;
            assert!(zoomed, "Z must toggle 1:1 zoom with OpenHand cursor");

            // Press Right to navigate to b.png.
            assert!(test_driver::canvas_key_down(
                workspace_canvas,
                KeyEvent::new(KeyCode::Right, Modifiers::empty(), false)
            ));
            let opened_b =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_text(window_id).as_deref() == Some("Rekesz — b.png")
                })
                .await;
            assert!(opened_b, "Right arrow in viewer must navigate to b.png");

            // Press I to open Develop Inspector and verify C4 (lives inside splitter below header).
            assert!(test_driver::canvas_key_down(
                workspace_canvas,
                KeyEvent::new(KeyCode::Char('I'), Modifiers::empty(), false)
            ));
            let insp_visible =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(inspector_canvas) == Some(true)
                })
                .await;
            assert!(insp_visible, "I must toggle Develop Inspector visible");
            let insp_rect = test_driver::widget_rect(inspector_canvas).unwrap();
            assert!(
                insp_rect.size.width >= 200.0,
                "inspector must have non-zero width"
            );
            let splitter_rect = test_driver::widget_rect(splitter_id).unwrap();
            assert!(
                splitter_rect.origin.y >= 32.0,
                "C4 invariant: splitter and Develop Inspector must sit below the full-width header (y={})",
                splitter_rect.origin.y
            );
            let tree_id = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];
            let tree_rect = test_driver::widget_rect(tree_id).unwrap();
            let back_btn = test_driver::find_widget(WidgetKind::Button, "← Back").unwrap();
            let back_rect = test_driver::widget_rect(back_btn).unwrap();
            assert!(
                back_rect.origin.x >= tree_rect.size.width,
                "header content must align to the right of the album tree (back_x={}, tree_w={})",
                back_rect.origin.x,
                tree_rect.size.width
            );

            // Toggle Activity popup: must open as a compact right-anchored floating
            // card above the bottom-right footer without shrinking the splitter.
            let splitter_h_before = test_driver::widget_rect(splitter_id).unwrap().size.height;
            let win_w = test_driver::widget_rect(window_id).unwrap().size.width;
            let activity_btn =
                test_driver::find_widget(WidgetKind::ToggleButton, "Activity").expect("Activity");
            assert!(test_driver::click_button(activity_btn));
            let drawer_open =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(activity_canvas) == Some(true)
                        && test_driver::widget_rect(activity_canvas).is_some_and(|r| {
                            r.size.width >= 300.0
                                && r.size.width < win_w
                                && r.origin.x > 100.0
                                && r.size.height >= 160.0
                        })
                })
                .await;
            let card_rect = test_driver::widget_rect(activity_canvas);
            let splitter_h_after = test_driver::widget_rect(splitter_id).unwrap().size.height;
            assert!(
                drawer_open,
                "floating activity popup card must open right-anchored (card={card_rect:?}, win_w={win_w})"
            );
            assert!(
                (splitter_h_after - splitter_h_before).abs() < 1.0,
                "floating activity popup must not shrink splitter height (before={splitter_h_before}, after={splitter_h_after})"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_stage5_native_modal_dialogs_export_settings_cache_lightroom() {
        use crate::winio_ui::dialogs::{
            cache_stats::{CacheStatsDialog, CacheStatsEvent, CacheStatsInit},
            export::{ExportDialog, ExportDialogInit, ExportDialogResult},
            lightroom::{LightroomDialogInit, LightroomDialogResult, LightroomImportDialog},
            settings::{SettingsDialog, SettingsDialogInit, SettingsDialogResult},
        };

        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let export_dir = tempfile::tempdir().unwrap();
        let cfg = test_config(root.path(), cache.path());

        // 1. ExportDialog
        test_driver::reset();
        let app = App::builder().name("rekesz-dialogs-test").build().unwrap();
        app.block_on(async {
            let owner = Child::<Window>::init(()).await?;
            let mut export_settings = cfg.settings.export.clone();
            export_settings.destination = Some(export_dir.path().to_path_buf());
            let mut dlg = Root::<ExportDialog>::init(ExportDialogInit {
                owner: owner.as_window(),
                sources: vec![(root.path().join("IMG_0001.jpg"), None)],
                scope_label: "1 photo".to_owned(),
                settings: export_settings,
            })
            .await?;
            let mut stream = pin!(dlg.run());
            assert!(
                test_driver::find_widget(WidgetKind::CheckBox, "Use develop edits").is_some(),
                "ExportDialog must label the develop checkbox 'Use develop edits'"
            );
            let export_btn =
                test_driver::find_widget(WidgetKind::Button, "Export").expect("Export button");
            assert!(test_driver::click_button(export_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let res = match futures::future::select(stream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert!(matches!(res, Some(ExportDialogResult::Export(_))));

            // 2. SettingsDialog (verify switching across tabs)
            let mut sdlg = Root::<SettingsDialog>::init(SettingsDialogInit {
                owner: owner.as_window(),
                settings: cfg.settings.clone(),
                initial_category: None,
                notice: None,
            })
            .await?;
            let mut sstream = pin!(sdlg.run());
            pump_briefly::<SettingsDialog>(&mut sstream).await;
            let cat_list = test_driver::find_widgets_by_kind(WidgetKind::ListBox)
                .into_iter()
                .last()
                .expect("category listbox");
            for (idx, expected_label) in [
                (1, "Image cache size (entries):"),
                (2, "Face workers:"),
                (3, "Online map detail:"),
                (0, "Picture library:"),
            ] {
                assert!(test_driver::select_list_item(cat_list, idx, true));
                assert!(
                    pump_until::<SettingsDialog>(
                        &mut sstream,
                        std::time::Duration::from_secs(1),
                        || {
                            test_driver::find_widget(WidgetKind::Label, expected_label)
                                .and_then(test_driver::widget_visible)
                                == Some(true)
                        }
                    )
                    .await,
                    "tab {idx} label `{expected_label}` must become visible"
                );
            }
            let save_btn =
                test_driver::find_widget(WidgetKind::Button, "Save").expect("Save button");
            assert!(test_driver::click_button(save_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let sres = match futures::future::select(sstream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert!(matches!(sres, Some(SettingsDialogResult::Saved(_))));

            // 3. CacheStatsDialog
            let broker = rekesz::scheduler::ResourceBroker::new(2, 1, 2);
            let renderer = rekesz::preview::PreviewRenderer::with_broker(
                cache.path().to_path_buf(),
                broker,
                4,
            );
            let mut cdlg = Root::<CacheStatsDialog>::init(CacheStatsInit {
                owner: owner.as_window(),
                cache_root: cache.path().to_path_buf(),
                map_cache_capacity: cfg.settings.map_cache_bytes,
                renderer,
            })
            .await?;
            let mut cstream = pin!(cdlg.run());
            let close_btn =
                test_driver::find_widget(WidgetKind::Button, "Close").expect("Close button");
            assert!(test_driver::click_button(close_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let cres = match futures::future::select(cstream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert_eq!(cres, Some(CacheStatsEvent::Closed));

            // 4. LightroomImportDialog
            let mut ldlg = Root::<LightroomImportDialog>::init(LightroomDialogInit {
                owner: owner.as_window(),
                library_root: root.path().to_path_buf(),
            })
            .await?;
            let mut lstream = pin!(ldlg.run());
            let lclose = test_driver::find_widgets_by_kind(WidgetKind::Button)
                .into_iter()
                .rev()
                .find(|&id| test_driver::widget_text(id).as_deref() == Some("Close"))
                .expect("Lightroom Close button");
            assert!(test_driver::click_button(lclose));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let lres = match futures::future::select(lstream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert!(matches!(lres, Some(LightroomDialogResult::Closed)));

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_stage6_map_view_consent_dialog_and_pin_gallery() {
        use crate::winio_ui::map_view::{
            MapViewState, OnlineMapConsentDialog, OnlineMapConsentInit, OnlineMapConsentResult,
        };
        use rekesz::metadata::GeoCoordinate;

        // 1. MapViewState auto-fit after initially empty coords, clustering & paginated pin gallery
        let mut map = MapViewState::default();
        map.set_geotagged_photos(std::path::PathBuf::from("/photos"), Vec::new());
        assert!(
            map.fitted_for_dir.is_none(),
            "empty photo list must not lock fitted_for_dir before GPS coordinates load"
        );
        let coords: Vec<(std::path::PathBuf, GeoCoordinate)> = (0..10)
            .map(|i| {
                (
                    std::path::PathBuf::from(format!("/photos/p_{i}.jpg")),
                    GeoCoordinate::new(47.4979 + f64::from(i) * 0.0001, 19.0402).unwrap(),
                )
            })
            .collect();
        map.set_geotagged_photos(std::path::PathBuf::from("/photos"), coords);
        assert!(
            map.camera.zoom > 5.0,
            "map must auto-zoom tightly to fit clustered photos, got zoom={}",
            map.camera.zoom
        );
        let markers = map.clusters.markers([-180.0, -85.0, 180.0, 85.0], 2);
        assert_eq!(
            markers.len(),
            1,
            "10 nearby photos must cluster into 1 pin at zoom 2"
        );
        let card = map.open_card_for_marker(&markers[0]).expect("open card");
        assert_eq!(card.total, 10);
        assert_eq!(card.page_count(), 2);
        assert_eq!(card.page_items().len(), 6);
        map.navigate_card_page(1);
        assert_eq!(map.active_card.as_ref().unwrap().page, 1);
        assert_eq!(map.active_card.as_ref().unwrap().page_items().len(), 4);

        // 2. OnlineMapConsentDialog in headless stub
        test_driver::reset();
        let app = App::builder().name("rekesz-map-test").build().unwrap();
        app.block_on(async {
            let owner = Child::<Window>::init(()).await?;
            let mut dlg = Root::<OnlineMapConsentDialog>::init(OnlineMapConsentInit {
                owner: owner.as_window(),
            })
            .await?;
            let mut stream = pin!(dlg.run());
            let enable_btn = test_driver::find_widget(WidgetKind::Button, "Enable Online Maps")
                .expect("Enable Online Maps button");
            assert!(test_driver::click_button(enable_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let res = match futures::future::select(stream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert_eq!(res, Some(OnlineMapConsentResult::Enabled));
            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_stage7_people_a11y_tree_triage_and_dialogs() {
        use crate::winio_ui::dialogs::people_ops::{
            PeopleNameDialog, PeopleNameInit, PeopleNameMode, PeopleNameResult, PeopleTargetDialog,
            PeopleTargetInit, PeopleTargetMode, PeopleTargetResult,
        };
        use rekesz::catalog::people::{self as catalog_people, PersonSummary};

        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let photo = root.path().join("portrait.png");
        write_tiny_png(&photo);
        // Initialize the catalog SQLite schema and seed a real manual face + person.
        rekesz::catalog::save_hidden_subtrees(root.path(), &std::collections::HashSet::new())
            .unwrap();
        let _face_id = catalog_people::add_manual_face(
            root.path(),
            &photo,
            [0.2, 0.2, 0.6, 0.6],
            None,
            Some("Alice"),
        )
        .unwrap();

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder().name("rekesz-people-test").build().unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            // Switch to People mode
            let people_btn = test_driver::find_widget(WidgetKind::ToggleButton, "People")
                .expect("People toggle");
            assert!(test_driver::click_button(people_btn));

            let workspace_canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)[0];
            // Wait for 3-OS accesskit tree to publish Alice on workspace_canvas!
            let alice_node =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::canvas_a11y_nodes(workspace_canvas)
                        .iter()
                        .any(|(_, node)| node.label().is_some_and(|label| label.contains("Alice")))
                })
                .await;
            assert!(
                alice_node,
                "People workspace must publish Alice in Canvas accesskit tree"
            );

            // Inject an accesskit::ActionRequest to open Alice via assistive technology!
            let alice_id = test_driver::canvas_a11y_nodes(workspace_canvas)
                .into_iter()
                .find(|(_, node)| node.label().is_some_and(|l| l.contains("Alice")))
                .map(|(nid, _)| nid)
                .expect("Alice a11y node id");
            assert!(test_driver::canvas_a11y_action(
                workspace_canvas,
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: alice_id,
                    data: None,
                },
            ));
            let opened_detail =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "← Overview")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(
                opened_detail,
                "accesskit Click on Alice must navigate into Person Detail"
            );

            // Enter Rapid Triage via Triage button and exit with Esc
            let triage_btn =
                test_driver::find_widget(WidgetKind::Button, "Triage").expect("Triage btn");
            assert!(test_driver::click_button(triage_btn));
            let in_triage =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(triage_btn) == Some(false)
                })
                .await;
            assert!(in_triage, "clicking Triage must enter rapid triage mode");

            assert!(test_driver::canvas_key_down(
                workspace_canvas,
                KeyEvent::new(KeyCode::Esc, Modifiers::empty(), false)
            ));
            let exited_triage =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(triage_btn) == Some(true)
                })
                .await;
            assert!(
                exited_triage,
                "pressing Esc in triage must return to People Overview"
            );

            // Test PeopleNameDialog & PeopleTargetDialog
            let owner = Child::<Window>::init(()).await?;
            let mut ndlg = Root::<PeopleNameDialog>::init(PeopleNameInit {
                owner: owner.as_window(),
                mode: PeopleNameMode::Rename {
                    current_name: "Alice".to_owned(),
                },
            })
            .await?;
            let mut nstream = pin!(ndlg.run());
            let rename_btn = test_driver::find_widgets_by_kind(WidgetKind::Button)
                .into_iter()
                .rev()
                .find(|&id| test_driver::widget_text(id).as_deref() == Some("Rename"))
                .expect("Rename button");
            assert!(test_driver::click_button(rename_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let nres = match futures::future::select(nstream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert_eq!(nres, Some(PeopleNameResult::Submitted("Alice".to_owned())));

            let mut tdlg = Root::<PeopleTargetDialog>::init(PeopleTargetInit {
                owner: owner.as_window(),
                library_root: root.path().to_path_buf(),
                mode: PeopleTargetMode::MoveOrAssign {
                    face_count: 2,
                    exclude_person_id: Some(1),
                },
                people: vec![
                    PersonSummary {
                        id: 1,
                        name: "Alice".to_owned(),
                        confirmed_faces: 3,
                        suggested_faces: 0,
                        representative_face_id: None,
                        representative: None,
                    },
                    PersonSummary {
                        id: 2,
                        name: "Bob".to_owned(),
                        confirmed_faces: 5,
                        suggested_faces: 1,
                        representative_face_id: None,
                        representative: None,
                    },
                ],
            })
            .await?;
            let mut tstream = pin!(tdlg.run());
            let assign_btn = test_driver::find_widgets_by_kind(WidgetKind::Button)
                .into_iter()
                .rev()
                .find(|&id| test_driver::widget_text(id).as_deref() == Some("Assign"))
                .expect("Assign button");
            assert!(test_driver::click_button(assign_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let tres = match futures::future::select(tstream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert_eq!(tres, Some(PeopleTargetResult::Selected(2)));

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_stage8_full_window_import_dialogs_and_scanner_platen() {
        use crate::winio_ui::{
            dialogs::import_dialogs::{
                ImportDestInit, ImportDestResult, ImportDestinationDialog, ImportReportDialog,
                ImportReportEvent, ImportReportInit,
            },
            scanner_platen::ScannerPlatenState,
        };
        use rekesz::import::ImportReport;

        // 1. ScannerPlatenState 8-handle cursor hit-testing + resize + zoom
        let mut platen = ScannerPlatenState::default();
        let vp = Size::new(600.0, 600.0);
        let r = platen.platen_rect(vp);
        let tl_handle = Point::new(
            r.origin.x + platen.region.x0 * r.size.width,
            r.origin.y + platen.region.y0 * r.size.height,
        );
        assert_eq!(
            platen.cursor_for_pos(vp, tl_handle),
            CursorShape::ResizeNWSE
        );
        let center = Point::new(
            r.origin.x + 0.5 * r.size.width,
            r.origin.y + 0.5 * r.size.height,
        );
        assert_eq!(platen.cursor_for_pos(vp, center), CursorShape::Move);
        assert!(platen.on_mouse_down(vp, tl_handle));
        assert!(platen.on_mouse_move(vp, Point::new(tl_handle.x + 20.0, tl_handle.y + 20.0)));
        assert!(platen.on_mouse_up());
        assert!(platen.region.x0 > 0.08);
        platen.on_wheel(vp, center, 1.0);
        assert!(platen.zoom > 1.0);

        // 2. Full-window Import mode hides library TreeView and shows "← Back to library"
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder().name("rekesz-import-test").build().unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];
            assert_eq!(test_driver::widget_visible(tree), Some(true));

            let import_item =
                test_driver::find_menu_item_by_text("Import Photos…").expect("Import menu item");
            assert!(test_driver::trigger_menu_item(import_item));
            let entered =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(tree) == Some(false)
                        && test_driver::find_widget(WidgetKind::Button, "← Back to library")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await;
            assert!(
                entered,
                "Import mode must hide library sidebar and show ← Back to library"
            );

            // Click ← Back to library to restore library TreeView
            let back_btn = test_driver::find_widget(WidgetKind::Button, "← Back to library")
                .expect("Back to library button");
            assert!(test_driver::click_button(back_btn));
            let restored =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(tree) == Some(true)
                })
                .await;
            assert!(restored, "← Back to library must restore library sidebar");

            // 3. ImportDestinationDialog & ImportReportDialog
            let owner = Child::<Window>::init(()).await?;
            let mut ddlg = Root::<ImportDestinationDialog>::init(ImportDestInit {
                owner: owner.as_window(),
                library_root: root.path().to_path_buf(),
                current: root.path().to_path_buf(),
            })
            .await?;
            let mut dstream = pin!(ddlg.run());
            let choose_btn = test_driver::find_widget(WidgetKind::Button, "Choose Here")
                .expect("Choose Here button");
            assert!(test_driver::click_button(choose_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let dres = match futures::future::select(dstream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert_eq!(
                dres,
                Some(ImportDestResult::Selected(root.path().to_path_buf()))
            );

            let mut rdlg = Root::<ImportReportDialog>::init(ImportReportInit {
                owner: owner.as_window(),
                report: ImportReport {
                    copied_files: 3,
                    copied_bytes: 1024 * 1024,
                    renamed_files: 0,
                    directories: vec![root.path().to_path_buf()],
                    failed: Vec::new(),
                },
                cancelled: false,
            })
            .await?;
            let mut rstream = pin!(rdlg.run());
            let close_btn = test_driver::find_widgets_by_kind(WidgetKind::Button)
                .into_iter()
                .rev()
                .find(|&id| test_driver::widget_text(id).as_deref() == Some("Close"))
                .expect("Close button");
            assert!(test_driver::click_button(close_btn));
            let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
            let rres = match futures::future::select(rstream.next(), timeout).await {
                futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                _ => None,
            };
            assert_eq!(rres, Some(ImportReportEvent::Closed));

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_album_drag_drop_preserves_tree_expansion_and_moves_twice() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let walk_dir = root.path().join("2012").join("03").join("21").join("Walk");
        let picnic_dir = root
            .path()
            .join("2012")
            .join("03")
            .join("21")
            .join("Picnic");
        let summer_dir = root.path().join("2011").join("Summer");
        let archive_dir = root.path().join("Archive");
        std::fs::create_dir_all(&walk_dir).unwrap();
        std::fs::create_dir_all(&picnic_dir).unwrap();
        std::fs::create_dir_all(&summer_dir).unwrap();
        std::fs::create_dir_all(&archive_dir).unwrap();
        write_tiny_png(&walk_dir.join("a.png"));
        write_tiny_png(&picnic_dir.join("b.png"));
        write_tiny_png(&summer_dir.join("c.png"));

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder().name("rekesz-dnd-tree-test").build().unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());
            let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];

            let find_node = |name: &str| {
                test_driver::tree_nodes(tree)
                    .into_iter()
                    .find(|n| n.text == name)
            };

            // Wait for root children to load.
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("2012").is_some()
                        && find_node("2011").is_some()
                        && find_node("Archive").is_some()
                })
                .await
            );

            // Expand 2011, 2012 -> 03 -> 21, keeping Archive collapsed & unloaded.
            let y2011 = find_node("2011").unwrap().id;
            assert!(test_driver::tree_expand(tree, y2011));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("Summer").is_some()
                })
                .await
            );

            let y2012 = find_node("2012").unwrap().id;
            assert!(test_driver::tree_expand(tree, y2012));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("03").is_some()
                })
                .await
            );

            let m03 = find_node("03").unwrap().id;
            assert!(test_driver::tree_expand(tree, m03));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("21").is_some()
                })
                .await
            );

            let d21 = find_node("21").unwrap().id;
            assert!(test_driver::tree_expand(tree, d21));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("Walk").is_some() && find_node("Picnic").is_some()
                })
                .await
            );

            // First drag-and-drop: select Walk, let it load, then move 2012/03/21/Walk into 2012.
            let walk_id = find_node("Walk").unwrap().id;
            assert!(test_driver::tree_select(tree, Some(walk_id)));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Label, "1 photo").is_some()
                })
                .await
            );
            let walk_id = find_node("Walk").unwrap().id;
            let y2012_id = find_node("2012").unwrap().id;
            assert!(test_driver::tree_drop(
                tree,
                TreeDropProposal::new(walk_id, Some(y2012_id), DropPosition::Into)
            ));

            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Move").is_some()
                })
                .await,
                "Move confirmation dialog must open"
            );
            let move_btn = test_driver::find_widget(WidgetKind::Button, "Move").unwrap();
            assert!(test_driver::click_button(move_btn));

            // Wait until Walk appears directly under 2012.
            let moved_first =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    let Some(y2012) = find_node("2012") else {
                        return false;
                    };
                    find_node("Walk").is_some_and(|w| w.parent == Some(y2012.id))
                })
                .await;
            assert!(moved_first, "Walk must move directly under 2012");

            // All previously expanded branches must remain expanded!
            let y2012_after = find_node("2012").unwrap();
            let m03_after = find_node("03").unwrap();
            let d21_after = find_node("21").unwrap();
            let y2011_after = find_node("2011").unwrap();
            let walk_after = find_node("Walk").unwrap();
            let picnic_after = find_node("Picnic").unwrap();
            let summer_after = find_node("Summer").unwrap();
            assert!(y2012_after.expanded, "2012 must stay expanded");
            assert!(m03_after.expanded, "03 must stay expanded");
            assert!(d21_after.expanded, "21 must stay expanded");
            assert!(y2011_after.expanded, "2011 must stay expanded");
            assert_eq!(picnic_after.parent, Some(d21_after.id));
            assert_eq!(summer_after.parent, Some(y2011_after.id));
            assert_eq!(test_driver::tree_selected(tree), Some(walk_after.id));
            assert_eq!(
                test_driver::tree_last_scrolled_to(tree),
                Some(walk_after.id)
            );
            assert!(root.path().join("2012").join("Walk").join("a.png").exists());
            assert!(!walk_dir.exists());

            // Second drag-and-drop: move 2012/Walk into collapsed/unloaded Archive.
            let archive_id = find_node("Archive").unwrap().id;
            assert!(!find_node("Archive").unwrap().expanded);
            assert!(test_driver::tree_drop(
                tree,
                TreeDropProposal::new(walk_after.id, Some(archive_id), DropPosition::Into)
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Move").is_some()
                })
                .await,
                "Second Move confirmation dialog must open"
            );
            let move_btn = test_driver::find_widget(WidgetKind::Button, "Move").unwrap();
            assert!(test_driver::click_button(move_btn));

            let moved_second =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    let Some(archive) = find_node("Archive") else {
                        return false;
                    };
                    archive.expanded
                        && find_node("Walk").is_some_and(|w| w.parent == Some(archive.id))
                })
                .await;
            assert!(
                moved_second,
                "Archive must expand and contain Walk after second drop"
            );

            // Earlier expanded branches must still be expanded after the second move too,
            // and Walk must remain selected and scrolled into view.
            let walk_final = find_node("Walk").unwrap();
            assert_eq!(test_driver::tree_selected(tree), Some(walk_final.id));
            assert_eq!(
                test_driver::tree_last_scrolled_to(tree),
                Some(walk_final.id)
            );
            assert!(find_node("2012").unwrap().expanded);
            assert!(find_node("03").unwrap().expanded);
            assert!(find_node("21").unwrap().expanded);
            assert!(find_node("2011").unwrap().expanded);
            assert!(
                root.path()
                    .join("Archive")
                    .join("Walk")
                    .join("a.png")
                    .exists()
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_first_album_open_updates_tree_incrementally() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let leaf_dir = root.path().join("2015").join("LeafAlbum");
        let child_dir = root
            .path()
            .join("2015")
            .join("ParentAlbum")
            .join("SubAlbum");
        let only_child_dir = root.path().join("2014").join("OnlyAlbum");
        std::fs::create_dir_all(&leaf_dir).unwrap();
        std::fs::create_dir_all(&child_dir).unwrap();
        std::fs::create_dir_all(&only_child_dir).unwrap();
        write_tiny_png(&leaf_dir.join("a.png"));
        write_tiny_png(&child_dir.join("b.png"));
        write_tiny_png(&only_child_dir.join("c.png"));

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-incremental-tree-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());
            let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];

            let find_node = |name: &str| {
                test_driver::tree_nodes(tree)
                    .into_iter()
                    .find(|n| n.text == name)
            };

            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("2014").is_some() && find_node("2015").is_some()
                })
                .await
            );

            // Snapshot TreeNodeIds of existing nodes before expanding/opening anything.
            let root_id = test_driver::tree_nodes(tree)
                .into_iter()
                .find(|n| n.parent.is_none())
                .unwrap()
                .id;
            let y2014_id = find_node("2014").unwrap().id;
            let y2015_id = find_node("2015").unwrap().id;

            // 1. Expand unloaded branch 2015: children must attach incrementally
            //    without rebuilding/replacing existing TreeNodeIds.
            assert!(test_driver::tree_expand(tree, y2015_id));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("LeafAlbum").is_some() && find_node("ParentAlbum").is_some()
                })
                .await
            );
            assert_eq!(find_node("2014").unwrap().id, y2014_id);
            assert_eq!(find_node("2015").unwrap().id, y2015_id);
            let parent_album_id = find_node("ParentAlbum").unwrap().id;
            assert_eq!(
                test_driver::tree_nodes(tree)
                    .into_iter()
                    .find(|n| n.parent.is_none())
                    .unwrap()
                    .id,
                root_id
            );

            // 2. Select unloaded leaf album `LeafAlbum` for the first time:
            //    only that leaf node is replaced in place to clear its
            //    disclosure arrow, while unrelated nodes keep their exact
            //    TreeNodeIds and expansion state.
            let leaf_before = find_node("LeafAlbum").unwrap();
            assert!(test_driver::tree_select(tree, Some(leaf_before.id)));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Label, "1 photo").is_some()
                        && find_node("LeafAlbum").is_some_and(|n| n.id != leaf_before.id)
                })
                .await
            );
            let leaf_after = find_node("LeafAlbum").unwrap();
            assert_eq!(leaf_after.parent, Some(y2015_id));
            assert_eq!(test_driver::tree_selected(tree), Some(leaf_after.id));
            assert!(find_node("2015").unwrap().expanded);
            assert_eq!(find_node("2014").unwrap().id, y2014_id);
            assert_eq!(find_node("2015").unwrap().id, y2015_id);
            assert_eq!(find_node("ParentAlbum").unwrap().id, parent_album_id);

            // 3. Only-child leaf album under 2014 (`OnlyAlbum`): loading it must
            //    not collapse 2014 or disturb any other TreeNodeIds.
            assert!(test_driver::tree_expand(tree, y2014_id));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("OnlyAlbum").is_some()
                })
                .await
            );
            let only_before = find_node("OnlyAlbum").unwrap();
            assert!(test_driver::tree_select(tree, Some(only_before.id)));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("OnlyAlbum").is_some_and(|n| n.id != only_before.id)
                })
                .await
            );
            let only_after = find_node("OnlyAlbum").unwrap();
            assert_eq!(only_after.parent, Some(y2014_id));
            assert_eq!(test_driver::tree_selected(tree), Some(only_after.id));
            assert!(
                find_node("2014").unwrap().expanded,
                "parent of an only-child leaf album must remain expanded"
            );
            assert_eq!(find_node("2014").unwrap().id, y2014_id);
            assert_eq!(find_node("2015").unwrap().id, y2015_id);
            assert_eq!(find_node("ParentAlbum").unwrap().id, parent_album_id);

            // 4. Verify all four controls in the toolbar above the album tree:
            //    filter box + [Scroll to selected] [Collapse All] [Import].
            let tree_rect = test_driver::widget_rect(tree).unwrap();
            let filter_edit = test_driver::find_widgets_by_kind(WidgetKind::Edit)
                .into_iter()
                .find(|&id| {
                    test_driver::widget_visible(id) == Some(true)
                        && test_driver::widget_rect(id).is_some_and(|r| {
                            r.origin.y < 32.0
                                && r.origin.x + r.size.width <= tree_rect.size.width + 1.0
                        })
                })
                .expect("compact filter box must sit in toolbar above album tree");
            let mut toolbar_btns: Vec<(f64, test_driver::StubId)> =
                test_driver::find_widgets_by_kind(WidgetKind::Button)
                    .into_iter()
                    .filter_map(|id| {
                        let r = test_driver::widget_rect(id)?;
                        (test_driver::widget_visible(id) == Some(true)
                            && test_driver::widget_text(id).as_deref() == Some("")
                            && r.origin.y < 32.0
                            && r.origin.x + r.size.width <= tree_rect.size.width + 1.0)
                            .then_some((r.origin.x, id))
                    })
                    .collect();
            toolbar_btns.sort_by(|a, b| a.0.total_cmp(&b.0));
            assert_eq!(
                toolbar_btns.len(),
                3,
                "expected 3 icon buttons (Scroll To, Collapse All, Import) above album tree"
            );
            let scroll_to_btn = toolbar_btns[0].1;
            let collapse_btn = toolbar_btns[1].1;
            let import_btn = toolbar_btns[2].1;

            // 4a. Collapse All collapses 2014 and 2015 while keeping root expanded.
            assert!(test_driver::click_button(collapse_btn));
            let collapsed =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    !find_node("2014").unwrap().expanded && !find_node("2015").unwrap().expanded
                })
                .await;
            assert!(collapsed, "Collapse All must collapse 2014 and 2015");
            assert!(
                test_driver::tree_nodes(tree)
                    .into_iter()
                    .find(|n| n.id == root_id)
                    .unwrap()
                    .expanded,
                "library root must stay expanded after Collapse All"
            );
            assert_eq!(find_node("2014").unwrap().id, y2014_id);
            assert_eq!(find_node("2015").unwrap().id, y2015_id);

            // 4b. Scroll to selected re-expands 2014 and scrolls directly to `OnlyAlbum`.
            assert!(test_driver::click_button(scroll_to_btn));
            let revealed =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    find_node("2014").is_some_and(|n| n.expanded)
                        && test_driver::tree_last_scrolled_to(tree) == Some(only_after.id)
                })
                .await;
            assert!(
                revealed,
                "Scroll to selected must re-expand ancestors and scroll to OnlyAlbum"
            );

            // 4c. Compact filter box finds deeply nested unloaded `SubAlbum`
            //     via the background directory index and auto-expands its path.
            assert!(test_driver::set_edit_text(filter_edit, "subalbum"));
            let filtered =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("SubAlbum").is_some() && find_node("OnlyAlbum").is_none()
                })
                .await;
            assert!(
                filtered,
                "filter box must surface deeply nested unloaded folder SubAlbum"
            );

            // 4d. Scroll to selected clears a filter hiding the active album and
            //     lands back on `OnlyAlbum`.
            assert!(test_driver::click_button(scroll_to_btn));
            let cleared_and_revealed =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::widget_text(filter_edit).as_deref() == Some("")
                        && find_node("OnlyAlbum").is_some_and(|n| {
                            test_driver::tree_selected(tree) == Some(n.id)
                                && test_driver::tree_last_scrolled_to(tree) == Some(n.id)
                        })
                })
                .await;
            assert!(
                cleared_and_revealed,
                "Scroll to selected must clear filter when active album is hidden and scroll to it"
            );

            // 4e. Import button enters full-window Import mode and hides the tree toolbar.
            assert!(test_driver::click_button(import_btn));
            let entered_import =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "← Back to library")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::widget_visible(filter_edit) == Some(false)
                        && test_driver::widget_visible(scroll_to_btn) == Some(false)
                        && test_driver::widget_visible(collapse_btn) == Some(false)
                        && test_driver::widget_visible(import_btn) == Some(false)
                })
                .await;
            assert!(
                entered_import,
                "Import toolbar button must enter Import mode and hide tree toolbar controls"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_grid_hover_keeps_capture_order_banner_stable() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let a_path = root.path().join("a.png");
        let b_path = root.path().join("b.png");
        write_tiny_png(&a_path);
        write_tiny_png(&b_path);
        // Initial `scan_directory` orders by mtime (`a.png` older -> `a, b`),
        // while XMP `exif:DateTimeOriginal` puts `b.png` earlier -> `b, a`,
        // surfacing the "Capture-time order differs" banner and button.
        let older =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let newer =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&a_path)
            .unwrap()
            .set_modified(older)
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&b_path)
            .unwrap()
            .set_modified(newer)
            .unwrap();
        std::fs::write(
            root.path().join("a.xmp"),
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:DateTimeOriginal="2022-05-01T12:00:00"/></rdf:RDF></x:xmpmeta>"#,
        )
        .unwrap();
        std::fs::write(
            root.path().join("b.xmp"),
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:DateTimeOriginal="2020-05-01T12:00:00"/></rdf:RDF></x:xmpmeta>"#,
        )
        .unwrap();

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-banner-hover-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            let banner_shown =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Order by capture time")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(
                banner_shown,
                "capture-time mismatch banner button must appear"
            );

            let banner_btn =
                test_driver::find_widget(WidgetKind::Button, "Order by capture time").unwrap();
            let banner_lbl = test_driver::find_widgets_by_kind(WidgetKind::Label)
                .into_iter()
                .find(|&id| {
                    test_driver::widget_text(id)
                        .is_some_and(|t| t.contains("Capture-time order differs"))
                })
                .expect("capture time mismatch label");
            let btn_rect_before = test_driver::widget_rect(banner_btn).unwrap();
            let lbl_rect_before = test_driver::widget_rect(banner_lbl).unwrap();
            assert!(btn_rect_before.size.width > 0.0 && btn_rect_before.size.height > 0.0);
            assert!(lbl_rect_before.size.width > 0.0 && lbl_rect_before.size.height > 0.0);

            // Move mouse across grid tiles and out of the canvas; hover-only
            // repaints must keep banner visibility and geometry completely stable.
            let canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)[0];
            for pos in [
                Point::new(80.0, 80.0),
                Point::new(340.0, 80.0),
                Point::new(80.0, 80.0),
            ] {
                assert!(test_driver::canvas_mouse_move(
                    canvas,
                    MouseMoveEvent::new(pos, Modifiers::empty())
                ));
                pump_briefly::<AppWindow>(&mut stream).await;
                assert_eq!(test_driver::widget_visible(banner_btn), Some(true));
                assert_eq!(test_driver::widget_visible(banner_lbl), Some(true));
                assert_eq!(test_driver::widget_rect(banner_btn), Some(btn_rect_before));
                assert_eq!(test_driver::widget_rect(banner_lbl), Some(lbl_rect_before));
            }
            assert!(test_driver::canvas_mouse_leave(canvas));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert_eq!(test_driver::widget_rect(banner_btn), Some(btn_rect_before));
            assert_eq!(test_driver::widget_rect(banner_lbl), Some(lbl_rect_before));

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_stories_index_studio_blocks_and_webview_modes() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        write_tiny_png(&root.path().join("alpine.png"));

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-stories-stage3-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());
            pump_briefly::<AppWindow>(&mut stream).await;

            // 1. Switch to Stories mode via the top-bar segmented mode switcher.
            let stories_btn = test_driver::find_widget(WidgetKind::ToggleButton, "Stories")
                .expect("Stories mode toggle");
            assert!(test_driver::click_button(stories_btn));
            let in_index =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "+ New Story")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "Site Settings…")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "Build Site")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await;
            assert!(
                in_index,
                "Stories Index toolbar controls must become visible"
            );

            // 2. Click "+ New Story" to create a story and enter Story Studio.
            let new_story_btn =
                test_driver::find_widget(WidgetKind::Button, "+ New Story").unwrap();
            assert!(test_driver::click_button(new_story_btn));
            let in_studio =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "← Stories")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "+ H2")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "+ Photos")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "Raw Export…")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await;
            assert!(
                in_studio,
                "Story Studio toolbar controls must become visible"
            );

            // Default view mode is Split: both editor controls and WebView are visible.
            let webviews = test_driver::find_widgets_by_kind(WidgetKind::WebView);
            assert_eq!(webviews.len(), 1, "Story Studio should host one WebView");
            assert_eq!(test_driver::widget_visible(webviews[0]), Some(true));

            // 2b. Toggle viewport button (Desktop -> Mobile (390px)) to verify
            //     AppWindow::update_children() wires ToggleButton events!
            let viewport_btn = test_driver::find_widget(WidgetKind::ToggleButton, "Desktop")
                .expect("Desktop viewport toggle");
            assert!(test_driver::click_button(viewport_btn));
            let toggled_mobile =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_text(viewport_btn).as_deref() == Some("Mobile (390px)")
                })
                .await;
            assert!(
                toggled_mobile,
                "Viewport toggle must switch from Desktop to Mobile (390px)"
            );

            // 3. Add a Section Heading, a Text block, and a Photo Group block.
            for label in ["+ H2", "+ Text", "+ Photos"] {
                let btn = test_driver::find_widget(WidgetKind::Button, label).unwrap();
                assert!(test_driver::click_button(btn));
                pump_briefly::<AppWindow>(&mut stream).await;
            }

            // 3a. Open the anchored visual PhotoGroupLayout selector popover,
            //     hover a card (must NOT persist), leave, then click Inset Right.
            let layout_btn =
                test_driver::find_widget(WidgetKind::Button, "Layout: Justified ▾")
                    .expect("Layout button visible when PhotoGroup is selected");
            assert_eq!(test_driver::widget_visible(layout_btn), Some(true));
            assert!(test_driver::click_button(layout_btn));
            pump_briefly::<AppWindow>(&mut stream).await;
            let layout_canvas = *test_driver::find_widgets_by_kind(WidgetKind::Canvas)
                .last()
                .expect("story_layout_pop_canvas exists");
            // Card index 4 (Inset Right): row 1, col 1 -> center around (218, 170).
            let inset_right_pt = Point::new(218.0, 170.0);
            assert!(test_driver::canvas_mouse_move(
                layout_canvas,
                MouseMoveEvent::new(inset_right_pt, Modifiers::empty()),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            // Hover preview alone must NOT change the committed layout in SQLite.
            let before_click_summaries =
                rekesz::catalog::stories::list_story_summaries(root.path()).unwrap();
            let before_click =
                rekesz::catalog::stories::load_story(root.path(), before_click_summaries[0].id)
                    .unwrap()
                    .unwrap();
            assert!(before_click.blocks.iter().any(|b| matches!(
                b,
                rekesz::stories::StoryBlock::PhotoGroup {
                    layout: rekesz::stories::PhotoGroupLayout::Justified,
                    ..
                }
            )));
            assert!(test_driver::canvas_mouse_leave(layout_canvas));
            pump_briefly::<AppWindow>(&mut stream).await;
            // Click Inset Right card -> commits layout & updates toolbar trigger text.
            assert!(test_driver::canvas_mouse_down(
                layout_canvas,
                MouseEvent::new(inset_right_pt, MouseButton::Left, Modifiers::empty(), 1),
            ));
            let layout_updated =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::widget_text(layout_btn).as_deref()
                        == Some("Layout: Inset Right ▾")
                        && rekesz::catalog::stories::load_story(
                            root.path(),
                            before_click_summaries[0].id,
                        )
                        .ok()
                        .flatten()
                        .is_some_and(|s| {
                            s.blocks.iter().any(|b| {
                                matches!(
                                    b,
                                    rekesz::stories::StoryBlock::PhotoGroup {
                                        layout: rekesz::stories::PhotoGroupLayout::InsetRight,
                                        ..
                                    }
                                )
                            })
                        })
                })
                .await;
            assert!(
                layout_updated,
                "Clicking Inset Right in the visual layout popover must persist and update button text"
            );

            // 3b. Switch view mode ComboBox (Edit / Split / Preview) to Edit -> WebView hides,
            //     then Preview -> editor hides & WebView shows, then back to Split.
            let combos = test_driver::find_widgets_by_kind(WidgetKind::ComboBox);
            let view_combo = combos
                .iter()
                .copied()
                .find(|&id| {
                    test_driver::widget_visible(id) == Some(true)
                        && test_driver::widget_text(id).as_deref() == Some("Split")
                })
                .expect("visible Split view mode ComboBox");
            assert!(test_driver::select_combo_item(view_combo, 0)); // Edit
            let edit_hides_wv =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(webviews[0]) == Some(false)
                })
                .await;
            assert!(edit_hides_wv, "Edit view mode must hide story_webview");
            assert!(test_driver::select_combo_item(view_combo, 2)); // Preview
            let preview_hides_ed =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(webviews[0]) == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "+ H2")
                            .and_then(test_driver::widget_visible)
                            == Some(false)
                })
                .await;
            assert!(
                preview_hides_ed,
                "Preview view mode must show story_webview and hide block toolbar"
            );
            assert!(test_driver::select_combo_item(view_combo, 1)); // Split
            let back_to_split =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_visible(webviews[0]) == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "+ H2")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await;
            assert!(back_to_split, "Split view mode must restore both panes");

            // Verify persisted story in catalog has at least those 3 added blocks.
            let summaries = rekesz::catalog::stories::list_story_summaries(root.path()).unwrap();
            assert_eq!(summaries.len(), 1, "one story must be persisted");
            let loaded = rekesz::catalog::stories::load_story(root.path(), summaries[0].id)
                .unwrap()
                .expect("story loadable");
            assert!(
                loaded.blocks.len() >= 3,
                "expected >= 3 blocks after clicking + H2, + Text, + Photos; got {}",
                loaded.blocks.len()
            );

            // 4. Entering Import mode from Story Studio must cleanly close Studio & hide WebView (P0-4).
            let import_item = test_driver::find_menu_item_by_text("Import Photos…")
                .expect("Import Photos menu item");
            assert!(test_driver::trigger_menu_item(import_item));
            let import_hides_studio =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "← Back to library")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::widget_visible(webviews[0]) == Some(false)
                        && test_driver::find_widget(WidgetKind::Button, "← Stories")
                            .and_then(test_driver::widget_visible)
                            == Some(false)
                })
                .await;
            assert!(
                import_hides_studio,
                "Import mode from Story Studio must close Studio and hide WebView"
            );

            // Exit Import -> return to Stories Index -> verify Studio & WebView stay hidden.
            let back_lib =
                test_driver::find_widget(WidgetKind::Button, "← Back to library").unwrap();
            assert!(test_driver::click_button(back_lib));
            let back_to_grid =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::widget_visible(webviews[0]) == Some(false)
                        && test_driver::widget_visible(back_lib) == Some(false)
                })
                .await;
            assert!(
                back_to_grid,
                "Exiting Import must keep WebView and Studio chrome hidden"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_stage4_story_picker_selection_filter_and_auto_draft() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let p1 = root.path().join("01_alps.png");
        let p2 = root.path().join("02_dolomites.png");
        write_tiny_png(&p1);
        write_tiny_png(&p2);

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-stories-stage4-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            // Wait for root directory scan to populate images.
            let loaded_root =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widgets_by_kind(WidgetKind::Label)
                        .into_iter()
                        .any(|id| {
                            test_driver::widget_text(id).is_some_and(|t| t.contains("2 photos"))
                        })
                })
                .await;
            assert!(loaded_root, "Root directory should load 2 photos");

            // 1. Switch to Stories mode and verify "Auto-Draft…" button is visible.
            let stories_btn =
                test_driver::find_widget(WidgetKind::ToggleButton, "Stories").unwrap();
            assert!(test_driver::click_button(stories_btn));
            let in_index =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Auto-Draft…")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(in_index, "Auto-Draft… button must appear in Stories Index");

            // 2. Click "+ New Story" -> Story Studio opens with Picker Drawer replacing album_tree.
            let new_btn = test_driver::find_widget(WidgetKind::Button, "+ New Story").unwrap();
            assert!(test_driver::click_button(new_btn));
            let picker_shown =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "+ Pin…")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::find_widget(WidgetKind::CheckBox, "Unused only")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                        && test_driver::find_widgets_by_kind(WidgetKind::TreeView)
                            .first()
                            .and_then(|&id| test_driver::widget_visible(id))
                            == Some(false)
                })
                .await;
            assert!(
                picker_shown,
                "Story Picker Drawer must be visible in Studio and hide album_tree"
            );

            // 3. Click first thumbnail in Story Picker canvas and click "+ Add (1)".
            //    Find the visible picker canvas (leftmost Canvas with origin.x < 100 and visible).
            let picker_canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)
                .into_iter()
                .find(|&id| {
                    test_driver::widget_visible(id) == Some(true)
                        && test_driver::widget_rect(id)
                            .is_some_and(|r| r.size.width > 50.0 && r.size.width < 420.0)
                })
                .expect("visible story_picker_canvas");
            // Wait briefly for async picker dir scan to finish & paint.
            pump_briefly::<AppWindow>(&mut stream).await;
            pump_briefly::<AppWindow>(&mut stream).await;

            assert!(test_driver::canvas_mouse_down(
                picker_canvas,
                MouseEvent::new(
                    Point::new(30.0, 30.0),
                    MouseButton::Left,
                    Modifiers::empty(),
                    1,
                )
            ));
            let add_enabled =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "+ Add (1)")
                        .and_then(test_driver::widget_enabled)
                        == Some(true)
                })
                .await;
            assert!(
                add_enabled,
                "Clicking a picker thumbnail must enable '+ Add (1)'"
            );

            let add_btn = test_driver::find_widget(WidgetKind::Button, "+ Add (1)").unwrap();
            assert!(test_driver::click_button(add_btn));
            let photo_added =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    rekesz::catalog::stories::list_story_summaries(root.path())
                        .ok()
                        .and_then(|s| s.first().map(|x| x.photo_count))
                        == Some(1)
                })
                .await;
            assert!(photo_added, "'+ Add (1)' must persist photo into the story");

            // 4. Toggle "Unused only" checkbox and verify it checks cleanly.
            let unused_chk = test_driver::find_widget(WidgetKind::CheckBox, "Unused only").unwrap();
            assert!(test_driver::click_button(unused_chk));
            let checked =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_checked(unused_chk) == Some(true)
                })
                .await;
            assert!(checked, "Unused only checkbox must toggle cleanly");

            // 4b. Pin a library subfolder via "+ Pin…", verify persistence & Unpin works.
            let sub = root.path().join("Day2");
            std::fs::create_dir_all(&sub).unwrap();
            test_driver::mock_file_open_folder_result(Some(sub.as_os_str().to_os_string()));
            let pin_btn = test_driver::find_widget(WidgetKind::Button, "+ Pin…").unwrap();
            assert!(test_driver::click_button(pin_btn));
            let unpin_enabled =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Unpin")
                        .and_then(test_driver::widget_enabled)
                        == Some(true)
                        && rekesz::catalog::stories::list_story_summaries(root.path())
                            .ok()
                            .and_then(|s| s.first().map(|x| x.id))
                            .and_then(|id| {
                                rekesz::catalog::stories::load_story(root.path(), id)
                                    .ok()
                                    .flatten()
                            })
                            .is_some_and(|s| s.sources.len() == 1)
                })
                .await;
            assert!(
                unpin_enabled,
                "Pinning a valid library subfolder must persist and enable Unpin"
            );
            let summaries_pinned =
                rekesz::catalog::stories::list_story_summaries(root.path()).unwrap();
            let loaded_pinned =
                rekesz::catalog::stories::load_story(root.path(), summaries_pinned[0].id)
                    .unwrap()
                    .unwrap();
            assert_eq!(loaded_pinned.sources.len(), 1);
            assert_eq!(loaded_pinned.sources[0].directory, sub);

            let unpin_btn = test_driver::find_widget(WidgetKind::Button, "Unpin").unwrap();
            assert!(test_driver::click_button(unpin_btn));
            let unpinned =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    rekesz::catalog::stories::load_story(root.path(), summaries_pinned[0].id)
                        .ok()
                        .flatten()
                        .is_some_and(|s| s.sources.is_empty())
                })
                .await;
            assert!(unpinned, "Unpin must remove the pinned folder from SQLite");

            // 5. Return to Stories Index and verify album_tree is restored.
            let back_btn = test_driver::find_widget(WidgetKind::Button, "← Stories").unwrap();
            assert!(test_driver::click_button(back_btn));
            let tree_restored =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widgets_by_kind(WidgetKind::TreeView)
                        .first()
                        .and_then(|&id| test_driver::widget_visible(id))
                        == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "+ Pin…")
                            .and_then(test_driver::widget_visible)
                            == Some(false)
                })
                .await;
            assert!(
                tree_restored,
                "Leaving Studio must hide Picker Drawer and restore album_tree"
            );

            // 6. Click "Auto-Draft…", accept StoryDraftDialog ("Create Draft"), and verify
            //    a 2-photo drafted story with absolute StorySource persists and opens Studio!
            let draft_btn = test_driver::find_widget(WidgetKind::Button, "Auto-Draft…").unwrap();
            assert!(test_driver::click_button(draft_btn));
            let create_draft_shown =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "Create Draft")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(create_draft_shown, "StoryDraftDialog must appear");
            let create_btn = test_driver::find_widget(WidgetKind::Button, "Create Draft").unwrap();
            assert!(test_driver::click_button(create_btn));
            let drafted_opened =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    rekesz::catalog::stories::list_story_summaries(root.path())
                        .ok()
                        .is_some_and(|s| s.len() == 2 && s.iter().any(|x| x.photo_count == 2))
                        && test_driver::find_widget(WidgetKind::Button, "← Stories")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await;
            assert!(
                drafted_opened,
                "Auto-Draft must persist a 2-photo story and open it in Studio"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_story_picker_loads_nested_subdirectories() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let trip = root.path().join("2023").join("RoadTrip");
        let day1 = trip.join("2023-08-16");
        let day2 = trip.join("2023-08-17").join("mobil");
        std::fs::create_dir_all(&day1).unwrap();
        std::fs::create_dir_all(&day2).unwrap();
        let morning = day1.join("01_morning.png");
        let evening = day2.join("02_evening.png");
        write_tiny_png(&morning);
        write_tiny_png(&evening);

        // Save a selection inside a nested day folder to verify recursive selection discovery.
        rekesz::catalog::selections::save_album_selections(
            root.path(),
            &day1,
            &[rekesz::catalog::selections::AlbumSelection {
                name: "Highlights".to_owned(),
                members: vec![morning.clone()],
                created_at: "2023-08-16T10:00:00Z".to_owned(),
            }],
        )
        .unwrap();

        // Pre-create a draft story whose pinned source is the parent `trip` folder,
        // which has NO direct photo files — only nested day subdirectories.
        let mut story = rekesz::stories::Story::new_draft("Nested Trip");
        story.sources.push(rekesz::stories::StorySource {
            directory: trip.clone(),
            default_selection_name: None,
        });
        rekesz::catalog::stories::save_story(root.path(), &story).unwrap();

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-stories-nested-picker-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            let stories_btn =
                test_driver::find_widget(WidgetKind::ToggleButton, "Stories").unwrap();
            assert!(test_driver::click_button(stories_btn));
            let open_enabled =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Open")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "Open")
                            .and_then(test_driver::widget_enabled)
                            == Some(true)
                })
                .await;
            assert!(open_enabled, "Open must be enabled for saved draft");

            let open_btn = test_driver::find_widget(WidgetKind::Button, "Open").unwrap();
            assert!(test_driver::click_button(open_btn));
            let in_studio =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "+ Pin…")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(in_studio, "Story Studio must open");

            let picker_canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)
                .into_iter()
                .find(|&id| {
                    test_driver::widget_visible(id) == Some(true)
                        && test_driver::widget_rect(id)
                            .is_some_and(|r| r.size.width > 50.0 && r.size.width < 420.0)
                })
                .expect("visible story_picker_canvas");

            // Wait for the recursive picker scan to finish and click the first nested thumbnail
            // below the 26px subfolder section header (header sits at y=8..34, thumb starts at y=40).
            let add_enabled =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    let _ = test_driver::canvas_mouse_down(
                        picker_canvas,
                        MouseEvent::new(
                            Point::new(30.0, 60.0),
                            MouseButton::Left,
                            Modifiers::empty(),
                            1,
                        ),
                    );
                    test_driver::find_widget(WidgetKind::Button, "+ Add (1)")
                        .and_then(test_driver::widget_enabled)
                        == Some(true)
                })
                .await;
            assert!(
                add_enabled,
                "Story Picker must recursively load photos under subfolder section headers"
            );

            let add_btn = test_driver::find_widget(WidgetKind::Button, "+ Add (1)").unwrap();
            assert!(test_driver::click_button(add_btn));
            let photo_added =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    rekesz::catalog::stories::list_story_summaries(root.path())
                        .ok()
                        .and_then(|s| s.first().map(|x| x.photo_count))
                        == Some(1)
                })
                .await;
            assert!(
                photo_added,
                "Adding a nested-folder photo from Story Picker must persist it into the story"
            );

            // Click the first subfolder header (y=20) to collapse it; clicking where its
            // thumbnail used to be (y=50) now hits the second subfolder header instead of a photo.
            assert!(test_driver::canvas_mouse_down(
                picker_canvas,
                MouseEvent::new(
                    Point::new(30.0, 20.0),
                    MouseButton::Left,
                    Modifiers::empty(),
                    1,
                ),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_mouse_down(
                picker_canvas,
                MouseEvent::new(
                    Point::new(30.0, 50.0),
                    MouseButton::Left,
                    Modifiers::empty(),
                    1,
                ),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(
                test_driver::find_widget(WidgetKind::Button, "+ Add (1)").is_none(),
                "Collapsed subfolder must hide its thumbnails from hit-testing"
            );

            // Click the first subfolder header again to re-expand it and select its thumbnail.
            assert!(test_driver::canvas_mouse_down(
                picker_canvas,
                MouseEvent::new(
                    Point::new(30.0, 20.0),
                    MouseButton::Left,
                    Modifiers::empty(),
                    1,
                ),
            ));
            let reexpanded =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    let _ = test_driver::canvas_mouse_down(
                        picker_canvas,
                        MouseEvent::new(
                            Point::new(30.0, 60.0),
                            MouseButton::Left,
                            Modifiers::empty(),
                            1,
                        ),
                    );
                    test_driver::find_widget(WidgetKind::Button, "+ Add (1)")
                        .and_then(test_driver::widget_enabled)
                        == Some(true)
                })
                .await;
            assert!(
                reexpanded,
                "Clicking a collapsed subfolder header again must re-expand its thumbnails"
            );

            // Verify nested-subfolder selections are discovered in the Story Picker selection combo.
            let sel_combo = test_driver::find_widgets_by_kind(WidgetKind::ComboBox)
                .into_iter()
                .find(|&id| {
                    test_driver::widget_visible(id) == Some(true)
                        && test_driver::widget_text(id).as_deref() == Some("All photos")
                })
                .expect("visible story_picker_sel_combo");
            let nested_sel_loaded =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::select_combo_item(sel_combo, 1)
                        && test_driver::widget_text(sel_combo).as_deref()
                            == Some("2023-08-16 / Highlights (1)")
                })
                .await;
            assert!(
                nested_sel_loaded,
                "Story Picker must discover saved selections inside nested subdirectories"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_stage5_story_map_gpx_area_and_local_video() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let ext_dir = tempfile::tempdir().unwrap();

        let sample_gpx = ext_dir.path().join("stelvio.gpx");
        std::fs::write(
            &sample_gpx,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1">
  <trk><name>Stelvio</name><trkseg>
    <trkpt lat="46.5286" lon="10.4531"></trkpt>
    <trkpt lat="46.5450" lon="10.4700"></trkpt>
    <trkpt lat="46.5800" lon="10.5200"></trkpt>
  </trkseg></trk>
</gpx>"#,
        )
        .unwrap();
        let sample_mp4 = ext_dir.path().join("Alps Clip.mp4");
        std::fs::write(&sample_mp4, b"ftypisom-dummy-mp4-bytes").unwrap();

        let cfg = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-stories-stage5-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(cfg).await?;
            let mut stream = pin!(root_comp.run());

            let ready =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::ToggleButton, "Stories").is_some()
                })
                .await;
            assert!(ready, "AppWindow must initialize");

            // 1. Enter Stories -> New Story Studio
            let stories_btn =
                test_driver::find_widget(WidgetKind::ToggleButton, "Stories").unwrap();
            assert!(test_driver::click_button(stories_btn));
            let in_index =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "+ New Story")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(in_index);

            let new_btn = test_driver::find_widget(WidgetKind::Button, "+ New Story").unwrap();
            assert!(test_driver::click_button(new_btn));
            let in_studio =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "+ Map")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(in_studio, "Studio must open");

            // 2. Add Map block -> Stage 5 map controls appear
            let add_map = test_driver::find_widget(WidgetKind::Button, "+ Map").unwrap();
            assert!(test_driver::click_button(add_map));
            let map_controls_visible =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "Compute Route")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "GPX…")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "Area / Pins")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await;
            assert!(map_controls_visible, "Stage 5 Map controls must appear");

            // 3. Enter 2 destinations and click Compute Route while OnlineMapPermission::Unknown -> consent dialog appears
            let textbox = test_driver::find_widgets_by_kind(WidgetKind::TextBox)
                .into_iter()
                .find(|&id| test_driver::widget_visible(id) == Some(true))
                .expect("story_block_textbox must be visible for Map block");
            assert!(test_driver::set_edit_text(
                textbox,
                "Innsbruck\nCortina d'Ampezzo"
            ));
            let compute_btn =
                test_driver::find_widget(WidgetKind::Button, "Compute Route").unwrap();
            assert!(test_driver::click_button(compute_btn));
            let consent_shown =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "Stay Offline")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(
                consent_shown,
                "Compute Route must gate on OnlineMapConsentDialog when permission is Unknown"
            );
            let stay_offline =
                test_driver::find_widget(WidgetKind::Button, "Stay Offline").unwrap();
            assert!(test_driver::click_button(stay_offline));
            let _ = pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(1), || {
                test_driver::find_widget(WidgetKind::Button, "Stay Offline").is_none()
            })
            .await;

            // 4. Toggle Area / Pins mode -> button flips to "Road Route" & "Render Map"
            let area_btn = test_driver::find_widget(WidgetKind::Button, "Area / Pins").unwrap();
            assert!(test_driver::click_button(area_btn));
            let toggled_to_area =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "Road Route")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                        && test_driver::find_widget(WidgetKind::Button, "Render Map")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await;
            assert!(toggled_to_area, "Area / Pins toggle must switch map mode");

            // 5. Import GPX offline -> GeoJSON + 1200x900 static map JPEG created & persisted
            test_driver::mock_file_open_result(Some(sample_gpx.as_os_str().to_os_string()));
            let gpx_btn = test_driver::find_widget(WidgetKind::Button, "GPX…").unwrap();
            assert!(test_driver::click_button(gpx_btn));
            let gpx_persisted =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    (|| -> Option<bool> {
                        let summaries =
                            rekesz::catalog::stories::list_story_summaries(root.path()).ok()?;
                        let first = summaries.first()?;
                        let story = rekesz::catalog::stories::load_story(root.path(), first.id)
                            .ok()
                            .flatten()?;
                        let attach =
                            rekesz::stories::story_attachments_dir(root.path(), &story.uuid).ok()?;
                        Some(story.blocks.iter().any(|b| {
                            matches!(
                                b,
                                rekesz::stories::StoryBlock::Map {
                                    id,
                                    mode: rekesz::stories::MapMode::GpxTrack { .. },
                                    cached_route: Some(cr),
                                    ..
                                } if cr.distance_meters > 1000.0
                                    && attach.join(&cr.geojson_relative_path).is_file()
                                    && attach.join(format!("maps/{id}.jpg")).is_file()
                            )
                        }))
                    })()
                    .unwrap_or(false)
                })
                .await;
            assert!(
                gpx_persisted,
                "Offline GPX import must persist GpxTrack, GeoJSON, and 1200x900 JPEG snapshot"
            );

            // 6. Add Video block & attach local MP4 -> streamed copy + Transcode checkbox visible
            let add_vid = test_driver::find_widget(WidgetKind::Button, "+ Video").unwrap();
            assert!(test_driver::click_button(add_vid));
            let vid_btn_visible =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "Local Video…")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(vid_btn_visible, "Local Video… button must appear");

            test_driver::mock_file_open_result(Some(sample_mp4.as_os_str().to_os_string()));
            let local_vid_btn =
                test_driver::find_widget(WidgetKind::Button, "Local Video…").unwrap();
            assert!(test_driver::click_button(local_vid_btn));
            let video_persisted =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    (|| -> Option<bool> {
                        let summaries =
                            rekesz::catalog::stories::list_story_summaries(root.path()).ok()?;
                        let first = summaries.first()?;
                        let story = rekesz::catalog::stories::load_story(root.path(), first.id)
                            .ok()
                            .flatten()?;
                        let attach =
                            rekesz::stories::story_attachments_dir(root.path(), &story.uuid).ok()?;
                        let has_local = story.blocks.iter().any(|b| {
                            matches!(
                                b,
                                rekesz::stories::StoryBlock::Video {
                                    source: rekesz::stories::VideoSource::Local {
                                        media: rekesz::stories::StoryMediaRef::StoryFile { relative_path },
                                        ..
                                    },
                                    ..
                                } if attach.join(relative_path).is_file()
                            )
                        });
                        let check_visible = test_driver::find_widgets_by_kind(WidgetKind::CheckBox)
                            .into_iter()
                            .any(|id| {
                                test_driver::widget_visible(id) == Some(true)
                                    && test_driver::widget_text(id)
                                        .is_some_and(|t| t.starts_with("Transcode 1080p"))
                            });
                        Some(has_local && check_visible)
                    })()
                    .unwrap_or(false)
                })
                .await;
            assert!(
                video_persisted,
                "Local Video attach must copy file into story attachments and show Transcode checkbox"
            );

            // 7. Switching local video back to External URL via "Use Embed URL" restores URL textbox.
            let use_ext =
                test_driver::find_widget(WidgetKind::Button, "Use Embed URL").unwrap();
            assert!(test_driver::click_button(use_ext));
            let back_to_external =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Button, "Apply Video")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await;
            assert!(
                back_to_external,
                "Use Embed URL must restore external video URL editor"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_tree_context_ensure_thumbnails_caches_recursively_on_non_leaf_and_root() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let trips = root.path().join("Trips");
        let day1 = trips.join("2025").join("Day1");
        let day2 = trips.join("2025").join("Day2");
        let other = root.path().join("Other");
        std::fs::create_dir_all(&day1).unwrap();
        std::fs::create_dir_all(&day2).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let p_a = day1.join("a.png");
        let p_b = day2.join("b.png");
        let p_c = trips.join("c.png");
        let p_d = other.join("d.png");
        write_tiny_png(&p_a);
        write_tiny_png(&p_b);
        write_tiny_png(&p_c);
        write_tiny_png(&p_d);

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-ensure-thumbs-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());
            let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];

            let find_node = |name: &str| {
                test_driver::tree_nodes(tree)
                    .into_iter()
                    .find(|n| n.text == name)
            };

            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("Trips").is_some() && find_node("Other").is_some()
                })
                .await
            );

            // Right-click the collapsed, unloaded non-leaf `Trips` node and trigger Ensure Thumbnails.
            let trips_id = find_node("Trips").unwrap().id;
            assert!(test_driver::tree_context_menu(
                tree,
                Some(trips_id),
                Point::new(10.0, 10.0),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;

            let ensure_item = test_driver::find_menu_item_by_text("Ensure Thumbnails")
                .expect("Ensure Thumbnails menu item must exist");
            assert!(test_driver::trigger_menu_item(ensure_item));

            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    test_driver::find_widget(
                        WidgetKind::Label,
                        "Ensured all 3 thumbnails for “Trips”.",
                    )
                    .is_some()
                })
                .await,
                "Ensure Thumbnails must complete recursively for non-leaf Trips node"
            );

            // Verify all 3 thumbnails under Trips exist on disk, while Other/d.png was untouched.
            let probe_broker = rekesz::scheduler::ResourceBroker::new(1, 1, 1);
            let probe = rekesz::preview::PreviewRenderer::with_broker(
                cache.path().to_path_buf(),
                probe_broker,
                4,
            );
            let variant = rekesz::rendering::RenderVariant::Thumbnail {
                width: rekesz::controller::DEFAULT_THUMBNAIL_WIDTH,
            };
            let identity = rekesz::rendering::RenderIdentity::default();
            assert!(probe.has_disk_cache(&p_a, variant, identity));
            assert!(probe.has_disk_cache(&p_b, variant, identity));
            assert!(probe.has_disk_cache(&p_c, variant, identity));
            assert!(!probe.has_disk_cache(&p_d, variant, identity));

            // Running Ensure Thumbnails on Trips again reports all already cached.
            assert!(test_driver::tree_context_menu(
                tree,
                Some(trips_id),
                Point::new(10.0, 10.0),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::trigger_menu_item(ensure_item));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(
                        WidgetKind::Label,
                        "All 3 thumbnails for “Trips” are already cached.",
                    )
                    .is_some()
                })
                .await,
                "Second Ensure Thumbnails run should report already cached"
            );

            // Right-clicking the library root node also ensures Other/d.png.
            let root_node = test_driver::tree_nodes(tree)[0].clone();
            let root_id = root_node.id;
            let root_name = root_node.text;
            assert!(test_driver::tree_context_menu(
                tree,
                Some(root_id),
                Point::new(10.0, 10.0),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::trigger_menu_item(ensure_item));
            let expected_root_status = format!("Ensured all 4 thumbnails for “{root_name}”.");
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    test_driver::find_widget(WidgetKind::Label, &expected_root_status).is_some()
                })
                .await,
                "Ensure Thumbnails on root node must complete and report all 4 thumbnails"
            );
            assert!(probe.has_disk_cache(&p_a, variant, identity));
            assert!(probe.has_disk_cache(&p_b, variant, identity));
            assert!(probe.has_disk_cache(&p_c, variant, identity));
            assert!(probe.has_disk_cache(&p_d, variant, identity));

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_ensure_thumbnails_pops_up_cache_settings_when_too_small_and_resumes_on_save() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let trips = root.path().join("Trips");
        let day1 = trips.join("Day1");
        let day2 = trips.join("Day2");
        std::fs::create_dir_all(&day1).unwrap();
        std::fs::create_dir_all(&day2).unwrap();
        let p_a = day1.join("a.png");
        let p_b = day2.join("b.png");
        let p_c = trips.join("c.png");
        write_tiny_png(&p_a);
        write_tiny_png(&p_b);
        write_tiny_png(&p_c);

        let mut config = test_config(root.path(), cache.path());
        // Too small to hold the estimated 3 thumbnails (~225 KiB estimated > 64 KiB).
        config.settings.render_cache_bytes = 64 * 1024;
        let settings_path = config.settings_path.clone();

        test_driver::reset();
        let app = App::builder()
            .name("rekesz-ensure-thumbs-small-cache-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());
            let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];

            let find_node = |name: &str| {
                test_driver::tree_nodes(tree)
                    .into_iter()
                    .find(|n| n.text == name)
            };
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("Trips").is_some()
                })
                .await
            );

            let trips_id = find_node("Trips").unwrap().id;
            assert!(test_driver::tree_context_menu(
                tree,
                Some(trips_id),
                Point::new(10.0, 10.0),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;

            let ensure_item = test_driver::find_menu_item_by_text("Ensure Thumbnails")
                .expect("Ensure Thumbnails menu item must exist");
            assert!(test_driver::trigger_menu_item(ensure_item));

            // Settings dialog should pop up on Performance tab with the explanation notice.
            let dialog_shown =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    let has_render_cache_label =
                        test_driver::find_widget(WidgetKind::Label, "Render disk cache limit:")
                            .and_then(test_driver::widget_visible)
                            == Some(true);
                    let has_notice = test_driver::find_widgets_by_kind(WidgetKind::Label)
                        .into_iter()
                        .any(|id| {
                            test_driver::widget_visible(id) == Some(true)
                                && test_driver::widget_text(id).is_some_and(|t| {
                                    t.contains("render disk cache limit") && t.contains("Trips")
                                })
                        });
                    has_render_cache_label && has_notice
                })
                .await;
            assert!(
                dialog_shown,
                "Settings dialog must pop up on Performance with a cache-too-small explanation"
            );

            // The render disk cache control is a tick slider with a live size readout.
            let slider = test_driver::find_widgets_by_kind(WidgetKind::Slider)
                .into_iter()
                .find(|&id| test_driver::widget_visible(id) == Some(true))
                .expect("Render disk cache slider must be visible");
            assert!(
                test_driver::find_widget(WidgetKind::Label, "64 KiB").is_some(),
                "Initial non-preset cache limit (64 KiB) must display verbatim before sliding"
            );

            // With `64 KiB` inserted at index 0, `1 GiB` is index 1, `2 GiB` is index 2,
            // and `4 GiB` is index 3. Drag to index 1 first to verify `1 GiB` is directly
            // selectable, then to index 3 (`4 GiB`) and verify readout updates before saving.
            assert!(test_driver::set_range_pos(slider, 1));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Label, "1 GiB").is_some()
                })
                .await,
                "Moving the render cache slider from sub-1 GiB stop to index 1 must select '1 GiB'"
            );
            assert!(test_driver::set_range_pos(slider, 3));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Label, "4 GiB").is_some()
                })
                .await,
                "Moving the render cache slider to tick 3 must display '4 GiB'"
            );

            let save_btn =
                test_driver::find_widget(WidgetKind::Button, "Save").expect("Save button");
            assert!(test_driver::click_button(save_btn));

            // Saving a larger cache limit should automatically resume and finish caching all 3 thumbnails.
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(5), || {
                    test_driver::find_widget(
                        WidgetKind::Label,
                        "Ensured all 3 thumbnails for “Trips”.",
                    )
                    .is_some()
                })
                .await,
                "Saving a larger cache limit must resume and finish ensuring thumbnails"
            );

            let saved: AppSettings =
                serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
            assert_eq!(saved.render_cache_bytes, 4 * 1024 * 1024 * 1024);

            let probe_broker = rekesz::scheduler::ResourceBroker::new(1, 1, 1);
            let probe = rekesz::preview::PreviewRenderer::with_broker(
                cache.path().to_path_buf(),
                probe_broker,
                4,
            );
            let variant = rekesz::rendering::RenderVariant::Thumbnail {
                width: rekesz::controller::DEFAULT_THUMBNAIL_WIDTH,
            };
            let identity = rekesz::rendering::RenderIdentity::default();
            assert!(probe.has_disk_cache(&p_a, variant, identity));
            assert!(probe.has_disk_cache(&p_b, variant, identity));
            assert!(probe.has_disk_cache(&p_c, variant, identity));

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_ensure_thumbnails_empty_folder_and_cancel_settings_no_loop() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let empty_dir = root.path().join("Empty");
        let many_dir = root.path().join("Many");
        std::fs::create_dir_all(&empty_dir).unwrap();
        std::fs::create_dir_all(&many_dir).unwrap();
        // 20 images -> ~1.5 MiB estimated, so 64 KiB and even 1 MiB are both too small.
        for idx in 0..20 {
            write_tiny_png(&many_dir.join(format!("img_{idx:02}.png")));
        }

        let mut config = test_config(root.path(), cache.path());
        config.settings.render_cache_bytes = 64 * 1024;

        test_driver::reset();
        let app = App::builder()
            .name("rekesz-ensure-thumbs-edge-test")
            .build()
            .unwrap();
        app.block_on(async {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());
            let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];

            let find_node = |name: &str| {
                test_driver::tree_nodes(tree)
                    .into_iter()
                    .find(|n| n.text == name)
            };
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    find_node("Empty").is_some() && find_node("Many").is_some()
                })
                .await
            );

            // 1. Empty folder reports "No photos found".
            let empty_id = find_node("Empty").unwrap().id;
            assert!(test_driver::tree_context_menu(
                tree,
                Some(empty_id),
                Point::new(10.0, 10.0),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            let ensure_item = test_driver::find_menu_item_by_text("Ensure Thumbnails").unwrap();
            assert!(test_driver::trigger_menu_item(ensure_item));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Label, "No photos found in “Empty”.")
                        .is_some()
                })
                .await
            );

            // 2. Too-small cache on Many -> Cancel closes dialog cleanly without looping.
            let many_id = find_node("Many").unwrap().id;
            assert!(test_driver::tree_context_menu(
                tree,
                Some(many_id),
                Point::new(10.0, 10.0),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::trigger_menu_item(ensure_item));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Cancel")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await
            );
            let cancel_btn = test_driver::find_widget(WidgetKind::Button, "Cancel").unwrap();
            assert!(test_driver::click_button(cancel_btn));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(
                        WidgetKind::Label,
                        "Render disk cache is too small for “Many” thumbnails.",
                    )
                    .is_some()
                })
                .await
            );

            // 3. Re-trigger and click Save without increasing above estimated (~1.5 MiB):
            //    1 MiB > 64 KiB, yet still < estimated -> must report "still too small" and NOT re-pop Settings.
            assert!(test_driver::tree_context_menu(
                tree,
                Some(many_id),
                Point::new(10.0, 10.0),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::trigger_menu_item(ensure_item));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Button, "Save")
                        .and_then(test_driver::widget_visible)
                        == Some(true)
                })
                .await
            );
            let save_btn = test_driver::find_widget(WidgetKind::Button, "Save").unwrap();
            assert!(test_driver::click_button(save_btn));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widgets_by_kind(WidgetKind::Label)
                        .into_iter()
                        .any(|id| {
                            test_driver::widget_text(id).is_some_and(|t| {
                                t.contains("is still too small for “Many”")
                            })
                        })
                })
                .await,
                "Saving a still-insufficient cache limit must show 'still too small' without re-popping Settings"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_settings_reset_to_defaults_and_sliding_window_ensure_thumbnails() {
        use crate::winio_ui::dialogs::settings::{
            SettingsDialog, SettingsDialogInit, SettingsDialogResult,
        };

        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let batch_dir = root.path().join("LargeAlbum");
        std::fs::create_dir_all(&batch_dir).unwrap();
        // 40 images (> ENSURE_THUMBNAILS_BATCH_SIZE = 32) exercises continuous
        // sliding-window refills plus concurrent periodic & final verification.
        let mut paths = Vec::new();
        for idx in 0..40 {
            let p = batch_dir.join(format!("shot_{idx:02}.png"));
            write_tiny_png(&p);
            paths.push(p);
        }

        // 1. SettingsDialog "Reset to Defaults" populates hardware-recommended
        //    values while preserving `root` and `cache_root`.
        let mut cfg = test_config(root.path(), cache.path());
        cfg.settings.job_parallelism = 1;
        cfg.settings.raw_parallelism = 1;
        cfg.settings.pair_preference = PairPreference::Jpeg;
        let expected_profile = rekesz::config::HardwareProfile::detect(cache.path());
        let expected_rec = expected_profile.recommended();

        test_driver::reset();
        let app = App::builder()
            .name("rekesz-reset-and-window-test")
            .build()
            .unwrap();
        app.block_on(async {
            Box::pin(async {
                let owner = Child::<Window>::init(()).await?;
                let mut sdlg = Root::<SettingsDialog>::init(SettingsDialogInit {
                    owner: owner.as_window(),
                    settings: cfg.settings.clone(),
                    initial_category: Some("performance"),
                    notice: None,
                })
                .await?;
                let mut sstream = pin!(sdlg.run());
                pump_briefly::<SettingsDialog>(&mut sstream).await;

                // 1a. Hardware defaults button lives inside the Performance
                //     category (not globally on Library) so users know paths
                //     and preferences are not reset.
                let reset_btn = test_driver::find_widget(
                    WidgetKind::Button,
                    "Use Recommended Hardware Defaults",
                )
                .expect("Use Recommended Hardware Defaults button must exist");
                assert_eq!(test_driver::widget_visible(reset_btn), Some(true));
                assert!(test_driver::click_button(reset_btn));
                assert!(
                    pump_until::<SettingsDialog>(
                        &mut sstream,
                        std::time::Duration::from_secs(2),
                        || {
                            test_driver::find_widgets_by_kind(WidgetKind::Label)
                                .into_iter()
                                .any(|id| {
                                    test_driver::widget_text(id).is_some_and(|t| {
                                        t.contains(
                                            "Applied recommended performance & cache defaults for",
                                        )
                                    })
                                })
                        }
                    )
                    .await,
                    "Use Recommended Hardware Defaults must show hardware summary message"
                );

                let save_btn =
                    test_driver::find_widget(WidgetKind::Button, "Save").expect("Save button");
                assert!(test_driver::click_button(save_btn));
                let timeout = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
                let sres = match futures::future::select(sstream.next(), timeout).await {
                    futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                    _ => None,
                };
                match sres {
                    Some(SettingsDialogResult::Saved(saved)) => {
                        assert_eq!(saved.root, root.path());
                        assert_eq!(saved.cache_root, cache.path());
                        assert_eq!(
                            saved.pair_preference,
                            PairPreference::Jpeg,
                            "Use Recommended Hardware Defaults must preserve non-hardware user preferences"
                        );
                        assert_eq!(saved.job_parallelism, expected_rec.job_parallelism);
                        assert_eq!(saved.raw_parallelism, expected_rec.raw_parallelism);
                        assert_eq!(saved.image_cache_size, expected_rec.image_cache_size);
                        assert_eq!(saved.render_cache_bytes, expected_rec.render_cache_bytes);
                        assert_eq!(saved.map_cache_bytes, expected_rec.map_cache_bytes);
                        assert_eq!(saved.face_workers, expected_rec.face_workers);
                    }
                    other => panic!("expected Saved after applying hardware defaults, got {other:?}"),
                }
                Ok::<(), anyhow::Error>(())
            })
            .await?;

            // 1b. On the Library tab, the hardware defaults button is hidden.
            Box::pin(async {
                test_driver::reset();
                let lib_owner = Child::<Window>::init(()).await?;
                let mut lib_dlg = Root::<SettingsDialog>::init(SettingsDialogInit {
                    owner: lib_owner.as_window(),
                    settings: cfg.settings.clone(),
                    initial_category: Some("library"),
                    notice: None,
                })
                .await?;
                let mut lstream = pin!(lib_dlg.run());
                pump_briefly::<SettingsDialog>(&mut lstream).await;
                let reset_on_lib = test_driver::find_widget(
                    WidgetKind::Button,
                    "Use Recommended Hardware Defaults",
                )
                .expect("Use Recommended Hardware Defaults button widget");
                assert_eq!(
                    test_driver::widget_visible(reset_on_lib),
                    Some(false),
                    "Hardware defaults button must be hidden on the Library tab"
                );
                let cancel_lib =
                    test_driver::find_widget(WidgetKind::Button, "Cancel").expect("Cancel button");
                assert!(test_driver::click_button(cancel_lib));
                pump_briefly::<SettingsDialog>(&mut lstream).await;
                Ok::<(), anyhow::Error>(())
            })
            .await?;

            // 1c. When opened from a cache-too-small notice, applying hardware
            //     defaults must NOT lower `render_cache_bytes` below the current value.
            Box::pin(async {
                let high_limit = 100u64 * 1024 * 1024 * 1024;
                let mut notice_settings = cfg.settings.clone();
                notice_settings.render_cache_bytes = high_limit;
                test_driver::reset();
                let notice_owner = Child::<Window>::init(()).await?;
                let mut notice_dlg = Root::<SettingsDialog>::init(SettingsDialogInit {
                    owner: notice_owner.as_window(),
                    settings: notice_settings,
                    initial_category: Some("performance"),
                    notice: Some("Render disk cache is too small for this folder.".to_owned()),
                })
                .await?;
                let mut nstream = pin!(notice_dlg.run());
                pump_briefly::<SettingsDialog>(&mut nstream).await;
                let reset_btn2 = test_driver::find_widget(
                    WidgetKind::Button,
                    "Use Recommended Hardware Defaults",
                )
                .expect("Use Recommended Hardware Defaults button must exist");
                assert!(test_driver::click_button(reset_btn2));
                assert!(
                    pump_until::<SettingsDialog>(
                        &mut nstream,
                        std::time::Duration::from_secs(2),
                        || {
                            test_driver::find_widgets_by_kind(WidgetKind::Label)
                                .into_iter()
                                .any(|id| {
                                    test_driver::widget_text(id).is_some_and(|t| {
                                        t.contains(
                                            "Applied recommended performance & cache defaults for",
                                        )
                                    })
                                })
                        }
                    )
                    .await
                );
                let save_btn2 =
                    test_driver::find_widget(WidgetKind::Button, "Save").expect("Save button");
                assert!(test_driver::click_button(save_btn2));
                let timeout2 = pin!(compio::time::sleep(std::time::Duration::from_secs(2)));
                let nres = match futures::future::select(nstream.next(), timeout2).await {
                    futures::future::Either::Left((Some(RunEvent::Event(r)), _)) => Some(r),
                    _ => None,
                };
                match nres {
                    Some(SettingsDialogResult::Saved(saved)) => {
                        assert!(
                            saved.render_cache_bytes >= high_limit,
                            "Reset under cache-too-small notice must not lower render_cache_bytes"
                        );
                    }
                    other => panic!("expected Saved after notice Reset, got {other:?}"),
                }
                Ok::<(), anyhow::Error>(())
            })
            .await?;

            // 2. Live parallelism reconfiguration via Settings (no restart needed)
            //    followed by end-to-end sliding-window Ensure Thumbnails over 40 photos.
            Box::pin(async {
                test_driver::reset();
                let mut app_cfg = test_config(root.path(), cache.path());
                app_cfg.settings.job_parallelism = 1;
                app_cfg.settings.raw_parallelism = 1;
                let mut root_comp = Root::<AppWindow>::init(app_cfg).await?;
                let mut stream = pin!(root_comp.run());
                let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];
                let find_node = |name: &str| {
                    test_driver::tree_nodes(tree)
                        .into_iter()
                        .find(|n| n.text == name)
                };
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                        find_node("LargeAlbum").is_some()
                    })
                    .await
                );

                // Open Settings from the menu bar, switch to Performance, click
                // "Use Recommended Hardware Defaults", and Save — worker counts
                // must apply live without any restart notice.
                let settings_item = test_driver::find_menu_item_by_text("Settings…")
                    .expect("Settings… menu item");
                assert!(test_driver::trigger_menu_item(settings_item));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                        test_driver::find_widget(WidgetKind::Button, "Save")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                    })
                    .await
                );
                let cat_list = test_driver::find_widgets_by_kind(WidgetKind::ListBox)
                    .into_iter()
                    .rfind(|&id| test_driver::widget_visible(id) == Some(true))
                    .expect("Settings category ListBox");
                assert!(test_driver::select_list_item(cat_list, 1, true));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::find_widget(
                            WidgetKind::Button,
                            "Use Recommended Hardware Defaults",
                        )
                        .and_then(test_driver::widget_visible)
                            == Some(true)
                    })
                    .await
                );
                let hw_btn = test_driver::find_widget(
                    WidgetKind::Button,
                    "Use Recommended Hardware Defaults",
                )
                .unwrap();
                assert!(test_driver::click_button(hw_btn));
                pump_briefly::<AppWindow>(&mut stream).await;
                let save_btn =
                    test_driver::find_widget(WidgetKind::Button, "Save").expect("Save button");
                assert!(test_driver::click_button(save_btn));
                pump_briefly::<AppWindow>(&mut stream).await;
                assert!(
                    !test_driver::find_widgets_by_kind(WidgetKind::Label)
                        .into_iter()
                        .any(|id| {
                            test_driver::widget_text(id)
                                .is_some_and(|t| t.contains("Restart Rekesz"))
                        }),
                    "Changing thread counts live must not require restarting Rekesz"
                );

                let album_id = find_node("LargeAlbum").unwrap().id;
                assert!(test_driver::tree_context_menu(
                    tree,
                    Some(album_id),
                    Point::new(10.0, 10.0),
                ));
                pump_briefly::<AppWindow>(&mut stream).await;
                let ensure_item =
                    test_driver::find_menu_item_by_text("Ensure Thumbnails").unwrap();
                assert!(test_driver::trigger_menu_item(ensure_item));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(10), || {
                        test_driver::find_widget(
                            WidgetKind::Label,
                            "Ensured all 40 thumbnails for “LargeAlbum”.",
                        )
                        .is_some()
                    })
                    .await,
                    "Sliding-window Ensure Thumbnails must finish all 40 thumbnails"
                );

                let probe_broker = rekesz::scheduler::ResourceBroker::new(1, 1, 1);
                let probe = rekesz::preview::PreviewRenderer::with_broker(
                    cache.path().to_path_buf(),
                    probe_broker,
                    4,
                );
                let variant = rekesz::rendering::RenderVariant::Thumbnail {
                    width: rekesz::controller::DEFAULT_THUMBNAIL_WIDTH,
                };
                let identity = rekesz::rendering::RenderIdentity::default();
                for p in &paths {
                    assert!(
                        probe.has_disk_cache(p, variant, identity),
                        "thumbnail missing on disk for {}",
                        p.display()
                    );
                }
                Ok::<(), anyhow::Error>(())
            })
            .await?;

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_selection_editor_click_space_and_hold_preview() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let img_a = root.path().join("a.png");
        let img_b = root.path().join("b.png");
        image::RgbaImage::from_pixel(640, 480, image::Rgba([60, 120, 200, 255]))
            .save(&img_a)
            .unwrap();
        image::RgbaImage::from_pixel(480, 640, image::Rgba([200, 110, 70, 255]))
            .save(&img_b)
            .unwrap();
        let config = test_config(root.path(), cache.path());

        test_driver::reset();
        let app = App::builder()
            .name("rekesz-sel-hold-preview-test")
            .build()
            .unwrap();
        app.block_on(async move {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());

            let loaded =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Label, "2 photos").is_some()
                })
                .await;
            assert!(loaded, "grid must load and display 2 photos");

            // Enter selection editing mode via Quick +.
            let sel_quick =
                test_driver::find_widget(WidgetKind::Button, "Quick +").expect("Quick + button");
            assert!(test_driver::click_button(sel_quick));
            let editor_banner = |expected: &str| {
                test_driver::find_widgets_by_kind(WidgetKind::Label)
                    .into_iter()
                    .any(|id| {
                        test_driver::widget_visible(id) == Some(true)
                            && test_driver::widget_text(id).is_some_and(|t| t.contains(expected))
                    })
            };
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    editor_banner("Editing selection “Selection 1” (0 photos)")
                        && editor_banner("hold click to preview")
                })
                .await,
                "Quick + must enter selection editor mode with updated banner hint"
            );

            let canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)[0];
            let canvas_rect = test_driver::widget_rect(canvas).expect("workspace canvas rect");
            let metrics = super::GridMetrics::compute(
                canvas_rect.size,
                2,
                rekesz::controller::DEFAULT_THUMBNAIL_WIDTH,
            );
            let tile0_rect = metrics.tile_rect(0, 0.0);
            let tile1_rect = metrics.tile_rect(1, 0.0);
            let tile0_center = Point::new(
                tile0_rect.origin.x + tile0_rect.size.width * 0.5,
                tile0_rect.origin.y + tile0_rect.size.height * 0.5,
            );
            let tile1_center = Point::new(
                tile1_rect.origin.x + tile1_rect.size.width * 0.5,
                tile1_rect.origin.y + tile1_rect.size.height * 0.5,
            );

            // 1. Short click on tile 0 toggles membership on release.
            assert!(test_driver::canvas_mouse_down(
                canvas,
                MouseEvent::new(tile0_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(
                editor_banner("Editing selection “Selection 1” (0 photos)"),
                "MouseDown alone must not toggle before release so press-and-hold can preview"
            );
            assert!(test_driver::canvas_mouse_up(
                canvas,
                MouseEvent::new(tile0_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    editor_banner("Editing selection “Selection 1” (1 photo)")
                })
                .await,
                "short click on tile 0 must toggle selection to 1 photo"
            );

            // 2. Press on tile 1, drag off before HOLD_PREVIEW_DELAY, wait past the
            //    delay, then drag back and release -> must neither open preview nor toggle.
            let expected_variant = rekesz::controller::quick_preview_variant(
                canvas_rect.size.width,
                canvas_rect.size.height,
                1.0,
            );
            let probe_broker = rekesz::scheduler::ResourceBroker::new(1, 1, 1);
            let probe = rekesz::preview::PreviewRenderer::with_broker(
                cache.path().to_path_buf(),
                probe_broker,
                4,
            );
            let identity = rekesz::rendering::RenderIdentity::default();
            assert!(
                !probe.has_disk_cache(&img_b, expected_variant, identity),
                "preview variant should not exist before holding on tile 1"
            );

            assert!(test_driver::canvas_mouse_down(
                canvas,
                MouseEvent::new(tile1_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_mouse_move(
                canvas,
                MouseMoveEvent::new(Point::new(2.0, 2.0), Modifiers::empty()),
            ));
            // Wait strictly past HOLD_PREVIEW_DELAY (250ms) to verify timer was cancelled.
            let drag_off_opened =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_millis(380), || {
                    probe.has_disk_cache(&img_b, expected_variant, identity)
                })
                .await;
            assert!(
                !drag_off_opened,
                "dragging off tile 1 before HOLD_PREVIEW_DELAY must cancel the hold preview timer"
            );
            assert!(test_driver::canvas_mouse_up(
                canvas,
                MouseEvent::new(tile1_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(
                editor_banner("Editing selection “Selection 1” (1 photo)"),
                "dragging off a tile and later releasing must not toggle membership"
            );

            // 2b. Pressing Space or arrow keys during the <250ms press window must not
            //     double-toggle or desync focus before release.
            assert!(test_driver::canvas_mouse_down(
                canvas,
                MouseEvent::new(tile0_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Char(' '), Modifiers::empty(), false),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Right, Modifiers::empty(), false),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_mouse_up(
                canvas,
                MouseEvent::new(tile0_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    editor_banner("Editing selection “Selection 1” (0 photos)")
                })
                .await,
                "Space during the press window must be ignored so release toggles exactly once"
            );
            // Re-toggle tile 0 back ON so tile 0 is selected before step 3.
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Char(' '), Modifiers::empty(), false),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    editor_banner("Editing selection “Selection 1” (1 photo)")
                })
                .await,
                "Right arrow during press window must have been ignored so tile 0 remains focused"
            );

            // 3. Press and hold on tile 1 opens the large preview (rendering its
            //    Preview variant) WITHOUT toggling membership on hold or release.

            assert!(test_driver::canvas_mouse_down(
                canvas,
                MouseEvent::new(tile1_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            let preview_rendered =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(4), || {
                    probe.has_disk_cache(&img_b, expected_variant, identity)
                })
                .await;
            assert!(
                preview_rendered,
                "holding left mouse button on tile 1 must open hold preview and render its Preview variant"
            );
            assert!(
                editor_banner("Editing selection “Selection 1” (1 photo)"),
                "opening hold preview must not toggle tile 1 membership"
            );

            // Pressing Space while holding the preview toggles tile 1 live.
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Char(' '), Modifiers::empty(), false),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    editor_banner("Editing selection “Selection 1” (2 photos)")
                })
                .await,
                "pressing Space while hold preview is open must toggle the previewed photo"
            );

            // Releasing the mouse button closes the preview without toggling again.
            assert!(test_driver::canvas_mouse_up(
                canvas,
                MouseEvent::new(tile1_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(
                editor_banner("Editing selection “Selection 1” (2 photos)"),
                "releasing after hold preview must dismiss without toggling selection"
            );

            // 4. Esc while hold preview is open dismisses only the preview and stays in editor mode.
            assert!(test_driver::canvas_mouse_down(
                canvas,
                MouseEvent::new(tile0_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            let preview_a_rendered =
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(4), || {
                    probe.has_disk_cache(&img_a, expected_variant, identity)
                })
                .await;
            assert!(preview_a_rendered, "holding on tile 0 must open hold preview");

            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Esc, Modifiers::empty(), false),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(
                editor_banner("Editing selection “Selection 1” (2 photos)"),
                "first Esc while hold preview is open must dismiss preview while staying in editor mode"
            );
            // Release after Esc dismissal must be a no-op (no accidental toggle).
            assert!(test_driver::canvas_mouse_up(
                canvas,
                MouseEvent::new(tile0_center, MouseButton::Left, Modifiers::empty(), 1),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(
                editor_banner("Editing selection “Selection 1” (2 photos)"),
                "mouse release after Esc-dismissed hold preview must not toggle selection"
            );

            // 5. Space in selection editor grid toggles the focused tile (tile 0).
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Char(' '), Modifiers::empty(), false),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    editor_banner("Editing selection “Selection 1” (1 photo)")
                })
                .await,
                "pressing Space in selection editor must toggle the focused tile"
            );

            // Second Esc (with no hold preview open) exits selection editor mode.
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Esc, Modifiers::empty(), false),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    !editor_banner("Editing selection “Selection 1”")
                })
                .await,
                "Esc with no hold preview open must exit selection editor mode"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }

    #[test]
    fn winio_stub_recursive_view_and_selection_editor_order_by_capture_time() {
        let older =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let newer =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let setup_recursive_tree =
            |root: &std::path::Path| -> (std::path::PathBuf, std::path::PathBuf) {
                let sub1 = root.join("Sub1");
                let sub2 = root.join("Sub2");
                std::fs::create_dir_all(&sub1).unwrap();
                std::fs::create_dir_all(&sub2).unwrap();
                let a_path = sub1.join("a.png");
                let b_path = sub2.join("b.png");
                write_tiny_png(&a_path);
                write_tiny_png(&b_path);
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&a_path)
                    .unwrap()
                    .set_modified(older)
                    .unwrap();
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&b_path)
                    .unwrap()
                    .set_modified(newer)
                    .unwrap();
                std::fs::write(
                sub1.join("a.xmp"),
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:DateTimeOriginal="2022-05-01T12:00:00"/></rdf:RDF></x:xmpmeta>"#,
            )
            .unwrap();
                std::fs::write(
                sub2.join("b.xmp"),
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:DateTimeOriginal="2020-05-01T12:00:00"/></rdf:RDF></x:xmpmeta>"#,
            )
            .unwrap();
                (a_path, b_path)
            };

        // Part A: General recursive view surfaces and applies "Order by capture time".
        {
            let root = tempfile::tempdir().unwrap();
            let cache = tempfile::tempdir().unwrap();
            let (_a_path, _b_path) = setup_recursive_tree(root.path());
            let config = test_config(root.path(), cache.path());
            test_driver::reset();
            let app = App::builder()
                .name("rekesz-recursive-order-general")
                .build()
                .unwrap();
            app.block_on(async move {
                let mut root_comp = Root::<AppWindow>::init(config).await?;
                let mut stream = pin!(root_comp.run());
                let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                        test_driver::tree_nodes(tree)
                            .iter()
                            .any(|n| n.text == "Sub1")
                    })
                    .await,
                    "subfolders must load in tree"
                );
                pump_briefly::<AppWindow>(&mut stream).await;

                // Click the canvas CTA "Show images from all subdirectories".
                let canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)[0];
                let rect = test_driver::widget_rect(canvas).expect("workspace canvas rect");
                let cta_pt = Point::new(rect.size.width * 0.5, rect.size.height * 0.5 + 16.0);
                assert!(test_driver::canvas_mouse_down(
                    canvas,
                    MouseEvent::new(cta_pt, MouseButton::Left, Modifiers::empty(), 1),
                ));

                // Both "Order by capture time" and "Exit recursive view" must appear
                // with non-overlapping banner geometry.
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(4), || {
                        test_driver::find_widget(WidgetKind::Button, "Order by capture time")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                            && test_driver::find_widget(WidgetKind::Button, "Exit recursive view")
                                .and_then(test_driver::widget_visible)
                                == Some(true)
                    })
                    .await,
                    "recursive view must show both 'Order by capture time' and 'Exit recursive view'"
                );
                let order_btn_r = test_driver::widget_rect(
                    test_driver::find_widget(WidgetKind::Button, "Order by capture time").unwrap(),
                )
                .unwrap();
                let exit_btn_r = test_driver::widget_rect(
                    test_driver::find_widget(WidgetKind::Button, "Exit recursive view").unwrap(),
                )
                .unwrap();
                let banner_lbl_r = test_driver::find_widgets_by_kind(WidgetKind::Label)
                    .into_iter()
                    .find(|&id| {
                        test_driver::widget_text(id)
                            .is_some_and(|t| t.contains("across subdirectories"))
                    })
                    .and_then(test_driver::widget_rect)
                    .unwrap();
                assert!(
                    banner_lbl_r.origin.x + banner_lbl_r.size.width <= order_btn_r.origin.x + 1.0,
                    "banner label must not overlap 'Order by capture time' button"
                );
                assert!(
                    order_btn_r.origin.x + order_btn_r.size.width <= exit_btn_r.origin.x + 1.0,
                    "'Order by capture time' must not overlap 'Exit recursive view'"
                );

                // Focus tile 0 (a.png) before reordering and verify remap keeps focus on a.png!
                let window_id = test_driver::find_widgets_by_kind(WidgetKind::Window)[0];
                assert!(test_driver::canvas_key_down(
                    canvas,
                    KeyEvent::new(KeyCode::Home, Modifiers::empty(), false),
                ));
                pump_briefly::<AppWindow>(&mut stream).await;

                // Click "Order by capture time" -> reorders to [b.png, a.png], hides button,
                // and remaps focus to index 1 (still a.png).
                let order_btn =
                    test_driver::find_widget(WidgetKind::Button, "Order by capture time").unwrap();
                assert!(test_driver::click_button(order_btn));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::widget_visible(order_btn) == Some(false)
                            && test_driver::find_widget(WidgetKind::Button, "Exit recursive view")
                                .and_then(test_driver::widget_visible)
                                == Some(true)
                    })
                    .await,
                    "applying capture-time order must hide the reorder button while keeping recursive view active"
                );

                // Pressing Enter without Home opens the remapped focused photo (a.png).
                assert!(test_driver::canvas_key_down(
                    canvas,
                    KeyEvent::new(KeyCode::Enter, Modifiers::empty(), false),
                ));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::widget_text(window_id).as_deref() == Some("Rekesz — a.png")
                    })
                    .await,
                    "capture-time reorder must remap focused selection so a.png stays focused"
                );
                assert!(test_driver::canvas_key_down(
                    canvas,
                    KeyEvent::new(KeyCode::Esc, Modifiers::empty(), false),
                ));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::find_widget(WidgetKind::Button, "Exit recursive view")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                    })
                    .await
                );

                // Verify tile 0 is now b.png (earlier EXIF DateTimeOriginal).
                assert!(test_driver::canvas_key_down(
                    canvas,
                    KeyEvent::new(KeyCode::Home, Modifiers::empty(), false),
                ));
                pump_briefly::<AppWindow>(&mut stream).await;
                assert!(test_driver::canvas_key_down(
                    canvas,
                    KeyEvent::new(KeyCode::Enter, Modifiers::empty(), false),
                ));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::widget_text(window_id).as_deref() == Some("Rekesz — b.png")
                    })
                    .await,
                    "reordered recursive view must place b.png first"
                );
                Ok::<(), anyhow::Error>(())
            })
            .unwrap();
        }

        // Part B: Recursive view in selection edit mode keeps "Order by capture time"
        // available alongside "Done" and applies the reorder in-place.
        {
            let root = tempfile::tempdir().unwrap();
            let cache = tempfile::tempdir().unwrap();
            let (_a_path, b_path) = setup_recursive_tree(root.path());
            let config = test_config(root.path(), cache.path());
            test_driver::reset();
            let app = App::builder()
                .name("rekesz-recursive-order-selection-edit")
                .build()
                .unwrap();
            app.block_on(async move {
                let mut root_comp = Root::<AppWindow>::init(config).await?;
                let mut stream = pin!(root_comp.run());
                let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                        test_driver::tree_nodes(tree)
                            .iter()
                            .any(|n| n.text == "Sub1")
                    })
                    .await
                );
                pump_briefly::<AppWindow>(&mut stream).await;

                // Enter recursive view via CTA click.
                let canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)[0];
                let rect = test_driver::widget_rect(canvas).expect("workspace canvas rect");
                let cta_pt = Point::new(rect.size.width * 0.5, rect.size.height * 0.5 + 16.0);
                assert!(test_driver::canvas_mouse_down(
                    canvas,
                    MouseEvent::new(cta_pt, MouseButton::Left, Modifiers::empty(), 1),
                ));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(4), || {
                        test_driver::find_widget(WidgetKind::Button, "Order by capture time")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                    })
                    .await
                );

                // Enter selection editing mode via Quick +.
                let sel_quick =
                    test_driver::find_widget(WidgetKind::Button, "Quick +").expect("Quick +");
                assert!(test_driver::click_button(sel_quick));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::find_widget(WidgetKind::Button, "Order by capture time")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                            && test_driver::find_widget(WidgetKind::Button, "Done")
                                .and_then(test_driver::widget_visible)
                                == Some(true)
                    })
                    .await,
                    "selection edit mode inside recursive view must show both 'Order by capture time' and 'Done'"
                );

                // Click "Order by capture time" while still in selection edit mode.
                let order_btn =
                    test_driver::find_widget(WidgetKind::Button, "Order by capture time").unwrap();
                assert!(test_driver::click_button(order_btn));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::widget_visible(order_btn) == Some(false)
                            && test_driver::find_widget(WidgetKind::Button, "Done")
                                .and_then(test_driver::widget_visible)
                                == Some(true)
                    })
                    .await,
                    "reordering inside selection edit mode must keep selection edit mode active"
                );

                // Focus tile 0 (Home) and press Space -> must select b.png (now first).
                assert!(test_driver::canvas_key_down(
                    canvas,
                    KeyEvent::new(KeyCode::Home, Modifiers::empty(), false),
                ));
                pump_briefly::<AppWindow>(&mut stream).await;
                assert!(test_driver::canvas_key_down(
                    canvas,
                    KeyEvent::new(KeyCode::Char(' '), Modifiers::empty(), false),
                ));
                let saved_b =
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                        rekesz::catalog::selections::load_album_selections(root.path())
                            .ok()
                            .and_then(|map| map.get(root.path()).cloned())
                            .is_some_and(|list| {
                                list.first()
                                    .is_some_and(|sel| sel.members == vec![b_path.clone()])
                            })
                    })
                    .await;
                assert!(
                    saved_b,
                    "after capture-time reorder in selection edit mode, tile 0 must be b.png"
                );

                // Click Done -> exits selection editor into Selection Viewer over recursive view
                // (showing filtered count "1 photo in “Selection 1”") and restores "Exit recursive view".
                let done_btn = test_driver::find_widget(WidgetKind::Button, "Done").unwrap();
                assert!(test_driver::click_button(done_btn));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::find_widget(WidgetKind::Button, "Exit recursive view")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                            && test_driver::find_widgets_by_kind(WidgetKind::Label)
                                .into_iter()
                                .any(|id| {
                                    test_driver::widget_text(id).is_some_and(|t| {
                                        t.contains("Showing 1 photo in “Selection 1”")
                                    })
                                })
                    })
                    .await,
                    "exiting selection edit mode must show filtered recursive viewer banner"
                );

                // Clicking "Exit recursive view" while viewing a non-empty selection
                // keeps showing that selection's subfolder photos directly (without
                // needing recursive view), while clicking "All" returns to the empty parent.
                let exit_btn =
                    test_driver::find_widget(WidgetKind::Button, "Exit recursive view").unwrap();
                assert!(test_driver::click_button(exit_btn));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::widget_visible(exit_btn) == Some(false)
                            && test_driver::find_widget(WidgetKind::Label, "1 photo").is_some()
                    })
                    .await,
                    "exiting recursive view while viewing a selection must keep showing its photos"
                );
                let all_btn =
                    test_driver::find_widget(WidgetKind::ToggleButton, "All").expect("All");
                assert!(test_driver::click_button(all_btn));
                assert!(
                    pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                        test_driver::widget_checked(all_btn) == Some(true)
                            && test_driver::find_widget(WidgetKind::Label, "0 photos").is_some()
                    })
                    .await,
                    "clicking All on empty parent folder must return to 0 direct photos"
                );

                Ok::<(), anyhow::Error>(())
            })
            .unwrap();
        }
    }

    #[test]
    fn winio_stub_parent_node_selection_shows_subdirectory_members_without_recursive_scan() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let year = root.path().join("2026");
        let jan = year.join("Jan");
        let aug = year.join("Aug");
        let nov = year.join("Nov");
        std::fs::create_dir_all(&jan).unwrap();
        std::fs::create_dir_all(&aug).unwrap();
        std::fs::create_dir_all(&nov).unwrap();

        let early = jan.join("early.png");
        let late = aug.join("late.png");
        let unselected = nov.join("unselected.png");
        let deleted = year.join("Feb").join("deleted.png");
        write_tiny_png(&early);
        write_tiny_png(&late);
        write_tiny_png(&unselected);
        std::fs::write(
            jan.join("early.xmp"),
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:DateTimeOriginal="2026-01-10T09:00:00"/></rdf:RDF></x:xmpmeta>"#,
        )
        .unwrap();
        std::fs::write(
            aug.join("late.xmp"),
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:DateTimeOriginal="2026-08-20T18:30:00"/></rdf:RDF></x:xmpmeta>"#,
        )
        .unwrap();

        // Persist a saved selection on the parent node `2026` containing subfolder photos
        // (stored out of chronological order plus one dangling deleted path).
        rekesz::catalog::selections::save_album_selections(
            root.path(),
            &year,
            &[rekesz::catalog::selections::AlbumSelection {
                name: "Best of 2026".to_owned(),
                members: vec![late.clone(), early.clone(), deleted],
                created_at: "2026-09-01T00:00:00Z".to_owned(),
            }],
        )
        .unwrap();

        let config = test_config(root.path(), cache.path());
        test_driver::reset();
        let app = App::builder()
            .name("rekesz-parent-selection-viewer-test")
            .build()
            .unwrap();
        app.block_on(async move {
            let mut root_comp = Root::<AppWindow>::init(config).await?;
            let mut stream = pin!(root_comp.run());
            let tree = test_driver::find_widgets_by_kind(WidgetKind::TreeView)[0];
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::tree_nodes(tree)
                        .iter()
                        .any(|n| n.text == "2026")
                })
                .await,
                "2026 parent node must appear in album tree"
            );

            // Select parent node `2026`: in All mode it must NOT auto-load subfolders.
            let year_id = test_driver::tree_nodes(tree)
                .into_iter()
                .find(|n| n.text == "2026")
                .unwrap()
                .id;
            assert!(test_driver::tree_select(tree, Some(year_id)));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(3), || {
                    test_driver::find_widget(WidgetKind::Label, "0 photos").is_some()
                        && test_driver::find_widget(WidgetKind::ToggleButton, "Best of 2026 (3)")
                            .and_then(test_driver::widget_visible)
                            == Some(true)
                })
                .await,
                "2026 parent node must show 0 direct photos in All mode and display its saved selection chip"
            );

            // Clicking the saved selection chip must immediately display its live
            // subdirectory photos (pruning the dangling path and ordering by capture time),
            // without entering full recursive view.
            let sel_chip =
                test_driver::find_widget(WidgetKind::ToggleButton, "Best of 2026 (3)").unwrap();
            assert!(test_driver::click_button(sel_chip));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(4), || {
                    test_driver::find_widget(WidgetKind::Label, "2 photos").is_some()
                        && test_driver::find_widget(WidgetKind::Button, "Exit recursive view")
                            .and_then(test_driver::widget_visible)
                            != Some(true)
                })
                .await,
                "selecting a saved selection on a parent node must show its 2 live subfolder photos without opening recursive view"
            );

            // Verify chronological order: tile 0 must be early.png, tile 1 must be late.png.
            let canvas = test_driver::find_widgets_by_kind(WidgetKind::Canvas)[0];
            let window_id = test_driver::find_widgets_by_kind(WidgetKind::Window)[0];
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Home, Modifiers::empty(), false),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Enter, Modifiers::empty(), false),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_text(window_id).as_deref() == Some("Rekesz — early.png")
                })
                .await,
                "tile 0 in parent selection viewer must be early.png (capture-time ordered)"
            );
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Right, Modifiers::empty(), false),
            ));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::widget_text(window_id).as_deref() == Some("Rekesz — late.png")
                })
                .await,
                "tile 1 in parent selection viewer must be late.png"
            );
            assert!(test_driver::canvas_key_down(
                canvas,
                KeyEvent::new(KeyCode::Esc, Modifiers::empty(), false),
            ));
            pump_briefly::<AppWindow>(&mut stream).await;

            // Clicking All returns cleanly to 0 direct photos on 2026.
            let all_btn = test_driver::find_widget(WidgetKind::ToggleButton, "All").unwrap();
            assert!(test_driver::click_button(all_btn));
            assert!(
                pump_until::<AppWindow>(&mut stream, std::time::Duration::from_secs(2), || {
                    test_driver::find_widget(WidgetKind::Label, "0 photos").is_some()
                })
                .await,
                "returning to All on 2026 must restore 0 direct photos"
            );

            Ok::<(), anyhow::Error>(())
        })
        .unwrap();
    }
}
