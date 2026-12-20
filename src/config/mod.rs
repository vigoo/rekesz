use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(test)]
use std::ffi::OsString;

use anyhow::{Context as _, Result, bail};
use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};

use crate::discovery::RawJpegPreference;

pub const DEFAULT_IMAGE_CACHE_SIZE: usize = 8;
pub const DEFAULT_RENDER_CACHE_BYTES: u64 = 32 * 1024 * 1024 * 1024;
pub const DEFAULT_MAP_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_JOB_PARALLELISM: usize = 64;

/// Round disk-cache size stops (in GiB) exposed by the Settings slider and
/// targeted by hardware-aware defaults.
pub const RENDER_CACHE_PRESETS_GIB: &[u64] =
    &[1, 2, 4, 8, 10, 16, 24, 32, 48, 64, 96, 128, 192, 256, 512];

/// Returns the smallest [`RENDER_CACHE_PRESETS_GIB`] stop strictly larger than
/// `bytes`, or steps up by 64 GiB if `bytes` is already at or above the top
/// preset.
pub fn next_render_cache_preset_above(bytes: u64) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    for &gib in RENDER_CACHE_PRESETS_GIB {
        let stop = gib * GIB;
        if stop > bytes {
            return stop;
        }
    }
    bytes.div_ceil(GIB).saturating_add(64).saturating_mul(GIB)
}

/// Builds the sorted list of slider stop byte capacities for Settings,
/// including all [`RENDER_CACHE_PRESETS_GIB`] presets plus any custom
/// non-preset values so custom limits (`< 1 GiB`, between stops, or `> 512 GiB`)
/// are preserved losslessly and neighboring presets remain directly selectable.
pub fn render_cache_slider_stops(extra_bytes: &[u64]) -> Vec<u64> {
    const GIB: u64 = 1024 * 1024 * 1024;
    let mut stops: Vec<u64> = RENDER_CACHE_PRESETS_GIB
        .iter()
        .map(|&gib| gib * GIB)
        .collect();
    for &value in extra_bytes {
        if value > 0 && !stops.contains(&value) {
            stops.push(value);
        }
    }
    stops.sort_unstable();
    stops
}

/// Returns the byte capacity for the `index`-th [`RENDER_CACHE_PRESETS_GIB`]
/// slider stop (clamped to the valid range).
pub const fn render_cache_preset_bytes(index: usize) -> u64 {
    let clamped = if index >= RENDER_CACHE_PRESETS_GIB.len() {
        RENDER_CACHE_PRESETS_GIB.len() - 1
    } else {
        index
    };
    RENDER_CACHE_PRESETS_GIB[clamped] * 1024 * 1024 * 1024
}

/// Returns the index in [`RENDER_CACHE_PRESETS_GIB`] closest to `bytes`.
pub fn nearest_render_cache_preset_index(bytes: u64) -> usize {
    const GIB: u64 = 1024 * 1024 * 1024;
    RENDER_CACHE_PRESETS_GIB
        .iter()
        .enumerate()
        .min_by_key(|(_, gib)| bytes.abs_diff((*gib) * GIB))
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

/// Formats a render disk cache byte limit cleanly for the Settings slider
/// readout (e.g. `"16 GiB"`, `"32 GiB"`, `"256 MiB"`).
pub fn format_render_cache_limit(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{} MiB", bytes.div_ceil(MIB))
    } else {
        format!("{} KiB", bytes.div_ceil(KIB).max(1))
    }
}

/// Formats a *minimum recommended* render disk cache byte limit without ever
/// rounding down (e.g. `16 GiB + 1 MiB` formats as `"16.1 GiB"`, never `"16.0 GiB"`).
pub fn format_render_cache_limit_ceil(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= GIB {
        let tenths = ((bytes as f64 / GIB as f64) * 10.0).ceil() / 10.0;
        format!("{tenths:.1} GiB")
    } else if bytes >= MIB {
        format!("{} MiB", bytes.div_ceil(MIB))
    } else {
        format!("{} KiB", bytes.div_ceil(KIB).max(1))
    }
}
pub const DEFAULT_FACE_WORKER_MEMORY_BYTES: u64 = 768 * 1024 * 1024;
const RAW_MEMORY_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
const ESTIMATED_RAW_WORKING_SET_BYTES: u64 = 768 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum PairPreference {
    Raw,
    Jpeg,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum OnlineMapPermission {
    #[default]
    Unknown,
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MapSwitcherPlacement {
    #[default]
    Header,
    Floating,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum FaceCropDiskCachePolicy {
    #[default]
    MemoryOnly,
    Disk,
}

/// How face inference picks its device. `Auto` benchmarks both devices once
/// at startup — CUDA only when the driver, CUDA runtime, and cuDNN are all
/// present — and keeps the faster one (these models are small enough that a
/// latency-bound GPU can lose to the CPU); `Off` pins the CPU.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum FaceGpuPolicy {
    #[default]
    Auto,
    Off,
}

/// Controls how strict automatic face-recognition suggestions are.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum FaceRecognitionSensitivity {
    Conservative,
    #[default]
    Balanced,
    Broad,
}

impl FaceRecognitionSensitivity {
    pub const ALL: [Self; 3] = [Self::Conservative, Self::Balanced, Self::Broad];

    pub fn policy(self) -> crate::catalog::recognition::RecognitionPolicy {
        match self {
            Self::Conservative => crate::catalog::recognition::RecognitionPolicy {
                absolute_threshold: 0.56,
                nearest_exemplar_threshold: 0.50,
                second_best_margin: 0.12,
            },
            Self::Balanced => crate::catalog::recognition::RecognitionPolicy {
                absolute_threshold: 0.46,
                nearest_exemplar_threshold: 0.42,
                second_best_margin: 0.08,
            },
            Self::Broad => crate::catalog::recognition::RecognitionPolicy {
                absolute_threshold: 0.38,
                nearest_exemplar_threshold: 0.35,
                second_best_margin: 0.05,
            },
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Conservative => "Conservative",
            Self::Balanced => "Balanced",
            Self::Broad => "Broad",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Conservative => "Fewest wrong suggestions; requires a closer match.",
            Self::Balanced => "Balanced recall and precision for review queues.",
            Self::Broad => "Finds more matches across angles, lighting, and age.",
        }
    }
}

impl From<PairPreference> for RawJpegPreference {
    fn from(value: PairPreference) -> Self {
        match value {
            PairPreference::Raw => Self::Raw,
            PairPreference::Jpeg => Self::Jpeg,
        }
    }
}

impl From<RawJpegPreference> for PairPreference {
    fn from(value: RawJpegPreference) -> Self {
        match value {
            RawJpegPreference::Raw => Self::Raw,
            RawJpegPreference::Jpeg => Self::Jpeg,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub struct AppSettings {
    pub root: PathBuf,
    pub image_cache_size: usize,
    pub pair_preference: PairPreference,
    pub cache_root: PathBuf,
    #[serde(default = "default_render_cache_bytes")]
    pub render_cache_bytes: u64,
    pub job_parallelism: usize,
    pub raw_parallelism: usize,
    #[serde(default)]
    pub online_map_permission: OnlineMapPermission,
    #[serde(default = "default_map_cache_bytes")]
    pub map_cache_bytes: u64,
    #[serde(default)]
    pub map_switcher_placement: MapSwitcherPlacement,
    #[serde(default = "default_true")]
    pub automatic_face_analysis: bool,
    #[serde(default = "default_face_workers")]
    pub face_workers: usize,
    #[serde(default = "default_face_worker_memory_bytes")]
    pub face_worker_memory_bytes: u64,
    #[serde(default)]
    pub face_crop_disk_cache: FaceCropDiskCachePolicy,
    #[serde(default)]
    pub face_gpu: FaceGpuPolicy,
    #[serde(default)]
    pub face_recognition_sensitivity: FaceRecognitionSensitivity,
    #[serde(default)]
    pub import_recent_sources: Vec<PathBuf>,
    #[serde(default)]
    pub import_destination_preset: crate::import::DestinationPreset,
    #[serde(default)]
    pub import_include_duplicates: bool,
    #[serde(default = "default_scan_dpi")]
    pub import_scan_dpi: u32,
    #[serde(default)]
    pub import_scan_color: ScanColorMode,
    #[serde(default)]
    pub export: crate::export::ExportSettings,
}

/// Color mode of the scan panel, persisted across restarts.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ScanColorMode {
    #[default]
    Rgb,
    Gray,
    BlackAndWhite,
}

impl ScanColorMode {
    /// The label shown in the scan panel's color-mode combobox.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rgb => "Color",
            Self::Gray => "Grayscale",
            Self::BlackAndWhite => "Black & white",
        }
    }

    /// The eSCL ColorMode written into the ScanSettings.
    pub fn to_escl(self) -> crate::sources::scanner::escl::ColorMode {
        match self {
            Self::Rgb => crate::sources::scanner::escl::ColorMode::Rgb24,
            Self::Gray => crate::sources::scanner::escl::ColorMode::Grayscale8,
            Self::BlackAndWhite => crate::sources::scanner::escl::ColorMode::BlackAndWhite1,
        }
    }
}

fn default_scan_dpi() -> u32 {
    300
}

#[derive(Clone, Debug)]
pub struct Config {
    pub settings: AppSettings,
    pub settings_path: PathBuf,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliPairPreference {
    #[value(alias = "cr3")]
    Raw,
    #[value(alias = "jpg")]
    Jpeg,
}

#[derive(Debug, Parser)]
#[command(version, about = "Browse and develop a directory of photographs")]
struct Cli {
    /// Picture-library root directory.
    root: Option<PathBuf>,
    #[arg(long)]
    image_cache_size: Option<usize>,
    #[arg(long, alias = "render-parallelism")]
    job_parallelism: Option<usize>,
    #[arg(long)]
    raw_parallelism: Option<usize>,
    #[arg(long)]
    cache_root: Option<PathBuf>,
    #[arg(long = "cr3-jpeg-preference", value_enum)]
    pair_preference: Option<CliPairPreference>,
}

#[cfg(test)]
pub fn from_args(args: impl IntoIterator<Item = OsString>) -> Result<Config> {
    from_args_with_dirs(args, project_dirs()?)
}

pub fn from_env() -> Result<Config> {
    from_cli(Cli::parse(), project_dirs()?)
}

/// Loads Rekesz's persisted configuration using default CLI options (no process argv parsing).
pub fn load_default() -> Result<Config> {
    from_cli(Cli::try_parse_from(["rekesz"])?, project_dirs()?)
}

#[cfg(test)]
fn from_args_with_dirs(
    args: impl IntoIterator<Item = OsString>,
    dirs: directories::ProjectDirs,
) -> Result<Config> {
    from_cli(Cli::try_parse_from(args)?, dirs)
}

fn from_cli(cli: Cli, dirs: directories::ProjectDirs) -> Result<Config> {
    let settings_path = dirs.config_dir().join("settings.json");
    let mut settings =
        if settings_path.exists() {
            serde_json::from_slice::<AppSettings>(&fs::read(&settings_path).with_context(|| {
                format!("cannot read settings from {}", settings_path.display())
            })?)
            .with_context(|| format!("invalid settings in {}", settings_path.display()))?
        } else {
            defaults(&dirs)?
        };

    if let Some(root) = cli.root {
        settings.root = absolute(root)?;
    }
    if let Some(value) = cli.image_cache_size {
        settings.image_cache_size = value;
    }
    if let Some(value) = cli.job_parallelism {
        settings.job_parallelism = value;
    }
    if let Some(value) = cli.raw_parallelism {
        settings.raw_parallelism = value;
    }
    if let Some(value) = cli.cache_root {
        settings.cache_root = absolute(value)?;
    }
    if let Some(value) = cli.pair_preference {
        settings.pair_preference = match value {
            CliPairPreference::Raw => PairPreference::Raw,
            CliPairPreference::Jpeg => PairPreference::Jpeg,
        };
    }
    validate(&mut settings)?;
    Ok(Config {
        settings,
        settings_path,
    })
}

pub fn save(path: &std::path::Path, settings: &AppSettings) -> Result<()> {
    let mut validated = settings.clone();
    validate(&mut validated)?;
    let parent = path
        .parent()
        .context("settings path has no parent directory")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("cannot create settings directory {}", parent.display()))?;
    let bytes = serde_json::to_vec_pretty(&validated)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".settings-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| format!("cannot create temporary settings in {}", parent.display()))?;
    use std::io::Write as _;
    temp.write_all(&bytes)
        .and_then(|_| temp.as_file().sync_all())
        .with_context(|| format!("cannot write temporary settings for {}", path.display()))?;
    temp.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("cannot persist settings to {}", path.display()))?;
    Ok(())
}

fn defaults(dirs: &directories::ProjectDirs) -> Result<AppSettings> {
    let cache_root = dirs.cache_dir().to_path_buf();
    let profile = HardwareProfile::detect(&cache_root);
    let rec = profile.recommended();
    Ok(AppSettings {
        root: std::env::current_dir()?,
        image_cache_size: rec.image_cache_size,
        pair_preference: PairPreference::Raw,
        import_recent_sources: Vec::new(),
        import_destination_preset: Default::default(),
        import_include_duplicates: false,
        import_scan_dpi: default_scan_dpi(),
        import_scan_color: Default::default(),
        export: Default::default(),
        cache_root,
        render_cache_bytes: rec.render_cache_bytes,
        job_parallelism: rec.job_parallelism,
        raw_parallelism: rec.raw_parallelism,
        online_map_permission: OnlineMapPermission::Unknown,
        map_cache_bytes: rec.map_cache_bytes,
        map_switcher_placement: MapSwitcherPlacement::Header,
        automatic_face_analysis: true,
        face_workers: rec.face_workers,
        face_worker_memory_bytes: rec.face_worker_memory_bytes,
        face_crop_disk_cache: FaceCropDiskCachePolicy::MemoryOnly,
        face_gpu: FaceGpuPolicy::Auto,
        face_recognition_sensitivity: FaceRecognitionSensitivity::default(),
    })
}

/// Detected host hardware capabilities (CPU cores/threads, RAM, and cache
/// volume free space) gathered via the `sysinfo` crate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HardwareProfile {
    pub physical_cores: usize,
    pub logical_cpus: usize,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub cache_disk_available_bytes: Option<u64>,
}

/// Performance and cache defaults derived from a [`HardwareProfile`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HardwareRecommendations {
    pub image_cache_size: usize,
    pub render_cache_bytes: u64,
    pub job_parallelism: usize,
    pub raw_parallelism: usize,
    pub face_workers: usize,
    pub face_worker_memory_bytes: u64,
    pub map_cache_bytes: u64,
}

impl HardwareProfile {
    pub fn detect(cache_root: &Path) -> Self {
        let system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing()
                .with_cpu(sysinfo::CpuRefreshKind::nothing())
                .with_memory(sysinfo::MemoryRefreshKind::nothing().with_ram()),
        );
        let host_logical = system.cpus().len().max(1);
        // Respect OS CPU affinity and cgroup quotas reported by
        // `available_parallelism()` when smaller than total host CPUs.
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get().min(host_logical))
            .unwrap_or(host_logical)
            .max(1);
        let physical_cores = sysinfo::System::physical_core_count()
            .unwrap_or(logical_cpus)
            .clamp(1, logical_cpus);
        let total_memory_bytes = system.total_memory();
        let available_memory_bytes = system.available_memory();
        let cache_disk_available_bytes = detect_volume_available_space(cache_root);
        Self {
            physical_cores,
            logical_cpus,
            total_memory_bytes,
            available_memory_bytes,
            cache_disk_available_bytes,
        }
    }

    pub fn recommended(&self) -> HardwareRecommendations {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * 1024 * 1024;
        const RAW_PER_WORKER_BYTES: u64 = GIB;
        const MAX_AUTO_JOB_PARALLELISM: usize = 32;

        let logical = self.logical_cpus.max(1);
        let physical = self.physical_cores.clamp(1, logical);
        let ram = self.total_memory_bytes.max(self.available_memory_bytes);

        // `RenderScheduler` and `ResourceBroker` already keep 1 slot reserved
        // for foreground UI work when parallelism > 1, so sizing workers to
        // `logical` (bounded at 32 for very large servers) saturates desktop
        // and workstation CPUs during background batches while preserving
        // interactive responsiveness.
        let job_parallelism = logical.min(MAX_AUTO_JOB_PARALLELISM);

        // Bound concurrent RAW decodes by RAM so low-RAM hosts do not swap
        // while high-RAM machines can utilize all worker threads.
        let raw_reserve = if ram >= 4 * GIB {
            (ram / 4).max(2 * GIB)
        } else {
            RAW_MEMORY_RESERVE_BYTES
        };
        let raw_ram_limit = usize::try_from(
            ram.saturating_sub(raw_reserve)
                .checked_div(RAW_PER_WORKER_BYTES)
                .unwrap_or(0),
        )
        .unwrap_or(usize::MAX)
        .max(1);
        let raw_parallelism = logical.min(raw_ram_limit).min(job_parallelism).max(1);

        let image_cache_size = if ram >= 32 * GIB {
            24
        } else if ram >= 16 * GIB {
            16
        } else if ram >= 8 * GIB {
            12
        } else {
            DEFAULT_IMAGE_CACHE_SIZE
        };

        let render_cache_bytes = match self.cache_disk_available_bytes {
            Some(free) if free >= 3 * GIB => {
                // Target ~1/3 of free space on the cache volume (capped at
                // 128 GiB and never exceeding half of free space), snapped to
                // the closest round slider preset.
                let max_auto = (free / 2).min(128 * GIB);
                let target = (free / 3).min(max_auto);
                RENDER_CACHE_PRESETS_GIB
                    .iter()
                    .map(|&gib| gib * GIB)
                    .filter(|&preset| preset <= max_auto)
                    .min_by_key(|&preset| target.abs_diff(preset))
                    .unwrap_or(GIB)
            }
            Some(free) => ((free / 3) / MIB * MIB).clamp(256 * MIB, GIB),
            None => DEFAULT_RENDER_CACHE_BYTES,
        };

        let map_cache_bytes = match self.cache_disk_available_bytes {
            Some(free) if free >= 100 * GIB => 2 * GIB,
            _ => DEFAULT_MAP_CACHE_BYTES,
        };

        let face_cpu_limit = (physical / 2).clamp(1, 4);
        let face_ram_reserve = (ram / 4).max(512 * MIB);
        let face_ram_limit = usize::try_from(
            ram.saturating_sub(face_ram_reserve)
                .checked_div(DEFAULT_FACE_WORKER_MEMORY_BYTES)
                .unwrap_or(0),
        )
        .unwrap_or(usize::MAX)
        .max(1);
        let face_workers = face_cpu_limit
            .min(face_ram_limit)
            .min(job_parallelism)
            .max(1);

        HardwareRecommendations {
            image_cache_size,
            render_cache_bytes,
            job_parallelism,
            raw_parallelism,
            face_workers,
            face_worker_memory_bytes: DEFAULT_FACE_WORKER_MEMORY_BYTES,
            map_cache_bytes,
        }
    }

    pub fn summary(&self) -> String {
        const GIB: f64 = (1024_u64 * 1024 * 1024) as f64;
        let logical = self.logical_cpus.max(1);
        let physical = self.physical_cores.clamp(1, logical);
        let core_word = if physical == 1 { "core" } else { "cores" };
        let cpu = if physical != logical {
            format!("{physical} {core_word} / {logical} threads")
        } else {
            format!("{physical} {core_word}")
        };
        let ram = self.total_memory_bytes.max(self.available_memory_bytes);
        if ram > 0 {
            format!("{cpu}, {:.1} GiB RAM", ram as f64 / GIB)
        } else {
            cpu
        }
    }
}

impl AppSettings {
    /// Resets hardware-dependent performance and cache settings (`image_cache_size`,
    /// `render_cache_bytes`, `job_parallelism`, `raw_parallelism`, `face_workers`,
    /// `face_worker_memory_bytes`, `map_cache_bytes`) to values recommended for
    /// `profile`, preserving user preferences such as library/cache paths,
    /// `pair_preference`, `online_map_permission`, face/import policies, and
    /// export presets.
    pub fn apply_hardware_defaults(&mut self, profile: &HardwareProfile) {
        let rec = profile.recommended();
        self.image_cache_size = rec.image_cache_size;
        self.render_cache_bytes = rec.render_cache_bytes;
        self.job_parallelism = rec.job_parallelism;
        self.raw_parallelism = rec.raw_parallelism;
        self.face_workers = rec.face_workers;
        self.face_worker_memory_bytes = rec.face_worker_memory_bytes;
        self.map_cache_bytes = rec.map_cache_bytes;
    }
}

/// Normalizes a path for mount-point prefix matching across platforms: strips
/// Windows extended-length verbatim prefixes (`\\?\`) so canonicalized paths
/// match `sysinfo::Disk::mount_point()`.
fn normalize_for_mount_match(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path.to_path_buf()
}

fn detect_volume_available_space(path: &Path) -> Option<u64> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let existing = abs.ancestors().find(|ancestor| ancestor.exists())?;
    let target = normalize_for_mount_match(
        &fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf()),
    );
    let disks = sysinfo::Disks::new_with_refreshed_list_specifics(
        sysinfo::DiskRefreshKind::nothing().with_storage(),
    );
    disks
        .iter()
        .filter(|disk| disk.total_space() > 0)
        .filter_map(|disk| {
            let mount = disk.mount_point();
            let canonical_mount = normalize_for_mount_match(
                &fs::canonicalize(mount).unwrap_or_else(|_| mount.to_path_buf()),
            );
            if target.starts_with(&canonical_mount) {
                Some((canonical_mount.as_os_str().len(), disk.available_space()))
            } else {
                None
            }
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, avail)| avail)
}

fn validate(settings: &mut AppSettings) -> Result<()> {
    if settings.image_cache_size == 0 {
        bail!("image cache size must be at least 1");
    }
    if settings.job_parallelism == 0 {
        bail!("job parallelism must be at least 1");
    }
    if settings.raw_parallelism == 0 {
        bail!("RAW parallelism must be at least 1");
    }
    if settings.map_cache_bytes == 0 {
        bail!("map cache size must be at least 1 byte");
    }
    if settings.render_cache_bytes == 0 {
        bail!("render cache size must be at least 1 byte");
    }
    if settings.face_workers == 0 {
        bail!("face workers must be at least 1");
    }
    if settings.face_worker_memory_bytes < 64 * 1024 * 1024 {
        bail!("face worker memory limit must be at least 64 MiB");
    }
    if settings.import_scan_dpi == 0 {
        bail!("scan DPI must be at least 1");
    }
    settings.job_parallelism = settings.job_parallelism.min(MAX_JOB_PARALLELISM);
    settings.face_workers = settings.face_workers.min(settings.job_parallelism);
    settings.raw_parallelism = settings.raw_parallelism.min(settings.job_parallelism);
    settings.export.normalize();
    settings.root = absolute(settings.root.clone())?;
    settings.cache_root = absolute(settings.cache_root.clone())?;
    Ok(())
}

const fn default_map_cache_bytes() -> u64 {
    DEFAULT_MAP_CACHE_BYTES
}

const fn default_render_cache_bytes() -> u64 {
    DEFAULT_RENDER_CACHE_BYTES
}

const fn default_true() -> bool {
    true
}

const fn default_face_workers() -> usize {
    1
}

const fn default_face_worker_memory_bytes() -> u64 {
    DEFAULT_FACE_WORKER_MEMORY_BYTES
}

fn absolute(path: PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn project_dirs() -> Result<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "rekesz")
        .context("cannot determine the platform configuration directory")
}

pub fn default_raw_parallelism(job_parallelism: usize) -> usize {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing()
            .with_cpu(sysinfo::CpuRefreshKind::nothing())
            .with_memory(sysinfo::MemoryRefreshKind::nothing().with_ram()),
    );
    recommended_raw_parallelism(
        system.cpus().len(),
        system.available_memory(),
        job_parallelism,
    )
}

pub fn recommended_raw_parallelism(
    logical_cpus: usize,
    available_memory_bytes: u64,
    job_parallelism: usize,
) -> usize {
    let cpu_limit = logical_cpus.max(1).div_ceil(2);
    let memory_limit = available_memory_bytes
        .saturating_sub(RAW_MEMORY_RESERVE_BYTES)
        .checked_div(ESTIMATED_RAW_WORKING_SET_BYTES)
        .unwrap_or(0)
        .max(1) as usize;
    cpu_limit.min(memory_limit).min(job_parallelism).max(1)
}

#[cfg(test)]
mod tests;
