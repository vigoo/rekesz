use std::{fs, path::PathBuf};

#[cfg(test)]
use std::ffi::OsString;

use anyhow::{Context as _, Result, bail};
use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};

use crate::discovery::RawJpegPreference;

pub const DEFAULT_IMAGE_CACHE_SIZE: usize = 8;
pub const DEFAULT_MAP_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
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
    let job_parallelism = std::thread::available_parallelism()
        .map(|count| count.get().min(8))
        .unwrap_or(1);
    Ok(AppSettings {
        root: std::env::current_dir()?,
        image_cache_size: DEFAULT_IMAGE_CACHE_SIZE,
        pair_preference: PairPreference::Raw,
        import_recent_sources: Vec::new(),
        import_destination_preset: Default::default(),
        import_include_duplicates: false,
        import_scan_dpi: default_scan_dpi(),
        import_scan_color: Default::default(),
        export: Default::default(),
        cache_root: dirs.cache_dir().to_path_buf(),
        job_parallelism,
        raw_parallelism: default_raw_parallelism(job_parallelism),
        online_map_permission: OnlineMapPermission::Unknown,
        map_cache_bytes: DEFAULT_MAP_CACHE_BYTES,
        map_switcher_placement: MapSwitcherPlacement::Header,
        automatic_face_analysis: true,
        face_workers: default_face_workers(),
        face_worker_memory_bytes: DEFAULT_FACE_WORKER_MEMORY_BYTES,
        face_crop_disk_cache: FaceCropDiskCachePolicy::MemoryOnly,
        face_gpu: FaceGpuPolicy::Auto,
        face_recognition_sensitivity: FaceRecognitionSensitivity::default(),
    })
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
    if settings.face_workers == 0 {
        bail!("face workers must be at least 1");
    }
    if settings.face_worker_memory_bytes < 64 * 1024 * 1024 {
        bail!("face worker memory limit must be at least 64 MiB");
    }
    if settings.import_scan_dpi == 0 {
        bail!("scan DPI must be at least 1");
    }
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
