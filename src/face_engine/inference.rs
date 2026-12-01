//! ONNX Runtime YuNet face detection and SFace embedding inference + device selection.

use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
#[cfg(not(test))]
use image::Rgb;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use ort::{environment::Environment, session::Session, value::Tensor};

use crate::{catalog, config::FaceGpuPolicy};

use super::{
    SFACE_EMBEDDING_DIM, YUNET_CONFIDENCE_THRESHOLD,
    alignment::{PixelFace, align_face},
    analysis::intersection_over_union,
};

const YUNET: &[u8] = include_bytes!("../../assets/face/face_detection_yunet_2023mar.onnx");
const SFACE: &[u8] = include_bytes!("../../assets/face/face_recognition_sface_2021dec.onnx");

/// Targets whose bundled ONNX Runtime build ships the CUDA execution
/// provider; mirrors the target-scoped `ort/cuda` dependency in Cargo.toml.
#[cfg_attr(test, allow(dead_code))]
const CUDA_EP_COMPILED: bool = cfg!(all(
    any(target_os = "linux", target_os = "windows"),
    target_arch = "x86_64"
));

/// Which device the bundled face models run on.
#[cfg_attr(test, allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FaceComputeDevice {
    Cpu,
    Cuda,
}

#[cfg_attr(test, allow(dead_code))]
impl FaceComputeDevice {
    fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
        }
    }
}

/// The automatic device probe's verdict, process-wide, so every analysis
/// worker lands on the same device instead of each re-attempting (and
/// re-diagnosing) a failing CUDA session. The probe is unreferenced in test
/// builds, which pin the device to CPU for deterministic embeddings.
#[cfg_attr(test, allow(dead_code))]
static AUTO_COMPUTE_DEVICE: OnceLock<FaceComputeDevice> = OnceLock::new();

#[cfg(not(test))]
static BENCHMARKED_ENGINE: Mutex<Option<(FaceComputeDevice, FaceEngine)>> = Mutex::new(None);

#[cfg(test)]
pub(crate) static ORT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Debug, PartialEq)]
pub struct DetectedFace {
    pub bounds: [f32; 4],
    pub landmarks: [[f32; 2]; 5],
    pub confidence: f32,
}

pub struct FaceEngine {
    detector: Session,
    recognizer: Session,
}

impl FaceEngine {
    /// Builds the engine, honoring the configured GPU policy. `Auto` probes
    /// CUDA once per process and falls back to CPU when the driver, CUDA
    /// runtime, or cuDNN userland libraries are missing; `Off` pins CPU.
    pub fn with_gpu_policy(policy: FaceGpuPolicy) -> Result<Self> {
        let device = resolve_compute_device(policy);
        #[cfg(not(test))]
        if let Some(engine) = take_benchmarked_engine(device) {
            crate::trace::event(&format!(
                "face engine: reusing benchmarked {} inference sessions (policy {policy:?})",
                device.as_str(),
            ));
            return Ok(engine);
        }
        let (engine, actual_device) = match Self::build(device) {
            Ok(engine) => (engine, device),
            Err(error) if policy == FaceGpuPolicy::Auto && device != FaceComputeDevice::Cpu => {
                crate::trace::slow_event(&format!(
                    "face engine: {} session failed ({error:#}); falling back to cpu",
                    device.as_str(),
                ));
                (Self::build(FaceComputeDevice::Cpu)?, FaceComputeDevice::Cpu)
            }
            Err(error) => return Err(error),
        };
        crate::trace::event(&format!(
            "face engine: {} inference sessions (policy {policy:?})",
            actual_device.as_str(),
        ));
        Ok(engine)
    }

    /// Builds a CPU-pinned engine for offline calibration extraction, verifying
    /// the bundled ONNX models without requiring the policy JSON artifact.
    pub fn for_calibration() -> Result<Self> {
        validate_packaged_model_binaries()?;
        Ok(Self {
            detector: build_inference_session(
                YUNET,
                FaceComputeDevice::Cpu,
                "YuNet face detector",
            )?,
            recognizer: build_inference_session(SFACE, FaceComputeDevice::Cpu, "SFace recognizer")?,
        })
    }

    fn build(device: FaceComputeDevice) -> Result<Self> {
        validate_packaged_face_assets()?;
        Ok(Self {
            detector: build_inference_session(YUNET, device, "YuNet face detector")?,
            recognizer: build_inference_session(SFACE, device, "SFace recognizer")?,
        })
    }

    pub fn detect(&mut self, image: &DynamicImage) -> Result<Vec<DetectedFace>> {
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 {
            return Ok(Vec::new());
        }
        let scale = (640.0 / width as f32).min(640.0 / height as f32);
        let resized_width = (width as f32 * scale).round().clamp(1.0, 640.0) as u32;
        let resized_height = (height as f32 * scale).round().clamp(1.0, 640.0) as u32;
        let padded_width = 640;
        let padded_height = 640;
        let plane = padded_width as usize * padded_height as usize;
        let mut input = vec![0.0_f32; plane * 3];
        if let Some(rgb) = image.as_rgb8() {
            let resized =
                image::imageops::resize(rgb, resized_width, resized_height, FilterType::Triangle);
            for (x, y, pixel) in resized.enumerate_pixels() {
                let index = y as usize * padded_width as usize + x as usize;
                input[index] = f32::from(pixel[2]);
                input[plane + index] = f32::from(pixel[1]);
                input[plane * 2 + index] = f32::from(pixel[0]);
            }
        } else if let Some(rgba) = image.as_rgba8() {
            let resized =
                image::imageops::resize(rgba, resized_width, resized_height, FilterType::Triangle);
            for (x, y, pixel) in resized.enumerate_pixels() {
                let index = y as usize * padded_width as usize + x as usize;
                input[index] = f32::from(pixel[2]);
                input[plane + index] = f32::from(pixel[1]);
                input[plane * 2 + index] = f32::from(pixel[0]);
            }
        } else {
            let owned_rgb = image.to_rgb8();
            let resized = image::imageops::resize(
                &owned_rgb,
                resized_width,
                resized_height,
                FilterType::Triangle,
            );
            for (x, y, pixel) in resized.enumerate_pixels() {
                let index = y as usize * padded_width as usize + x as usize;
                input[index] = f32::from(pixel[2]);
                input[plane + index] = f32::from(pixel[1]);
                input[plane * 2 + index] = f32::from(pixel[0]);
            }
        }
        let tensor = Tensor::from_array((
            [1_usize, 3, padded_height as usize, padded_width as usize],
            input,
        ))?;
        let output = self.detector.run(ort::inputs![tensor])?;
        let names = [
            "cls_8", "cls_16", "cls_32", "obj_8", "obj_16", "obj_32", "bbox_8", "bbox_16",
            "bbox_32", "kps_8", "kps_16", "kps_32",
        ];
        let mut values = Vec::with_capacity(names.len());
        for name in names {
            let tensor = output
                .get(name)
                .with_context(|| format!("YuNet output missing tensor {name}"))?;
            values.push(
                tensor
                    .try_extract_tensor::<f32>()
                    .with_context(|| format!("read YuNet output {name}"))?
                    .1,
            );
        }
        let mut candidates = Vec::new();
        for (level, stride) in [8_u32, 16, 32].into_iter().enumerate() {
            let columns = padded_width / stride;
            let rows = padded_height / stride;
            let cells = (rows * columns) as usize;
            let cls = values[level];
            let obj = values[level + 3];
            let boxes = values[level + 6];
            let points = values[level + 9];
            anyhow::ensure!(
                cls.len() >= cells
                    && obj.len() >= cells
                    && boxes.len() >= cells * 4
                    && points.len() >= cells * 10,
                "YuNet output tensors smaller than expected grid for stride {stride}"
            );
            for row in 0..rows {
                for column in 0..columns {
                    let index = (row * columns + column) as usize;
                    let cls_score = cls[index];
                    let obj_score = obj[index];
                    if !cls_score.is_finite() || !obj_score.is_finite() {
                        continue;
                    }
                    let confidence = (cls_score.clamp(0.0, 1.0) * obj_score.clamp(0.0, 1.0)).sqrt();
                    if !confidence.is_finite() || confidence < YUNET_CONFIDENCE_THRESHOLD {
                        continue;
                    }
                    let cx = (column as f32 + boxes[index * 4]) * stride as f32;
                    let cy = (row as f32 + boxes[index * 4 + 1]) * stride as f32;
                    let box_width = boxes[index * 4 + 2].exp() * stride as f32;
                    let box_height = boxes[index * 4 + 3].exp() * stride as f32;
                    let bounds = [
                        cx - box_width / 2.0,
                        cy - box_height / 2.0,
                        cx + box_width / 2.0,
                        cy + box_height / 2.0,
                    ];
                    if !bounds.iter().all(|value| value.is_finite()) {
                        continue;
                    }
                    let mut landmarks = [[0.0; 2]; 5];
                    for (point_index, point) in landmarks.iter_mut().enumerate() {
                        point[0] =
                            (points[index * 10 + point_index * 2] + column as f32) * stride as f32;
                        point[1] =
                            (points[index * 10 + point_index * 2 + 1] + row as f32) * stride as f32;
                    }
                    if !landmarks
                        .iter()
                        .all(|point| point[0].is_finite() && point[1].is_finite())
                    {
                        continue;
                    }
                    candidates.push(PixelFace {
                        bounds,
                        landmarks,
                        confidence,
                    });
                }
            }
        }
        candidates.sort_by(|left, right| right.confidence.total_cmp(&left.confidence));
        let mut kept: Vec<PixelFace> = Vec::new();
        for face in candidates {
            if kept
                .iter()
                .all(|other| intersection_over_union(face.bounds, other.bounds) <= 0.3)
            {
                kept.push(face);
            }
        }
        Ok(kept
            .into_iter()
            .filter_map(|face| face.normalized(resized_width, resized_height))
            .collect())
    }

    pub fn embedding(&mut self, image: &DynamicImage, face: &DetectedFace) -> Result<Vec<f32>> {
        let aligned = align_face(image, face)?;
        let plane = 112 * 112;
        let mut input = vec![0.0_f32; plane * 3];
        for (x, y, pixel) in aligned.enumerate_pixels() {
            let index = (y * 112 + x) as usize;
            input[index] = f32::from(pixel[0]);
            input[plane + index] = f32::from(pixel[1]);
            input[plane * 2 + index] = f32::from(pixel[2]);
        }
        let tensor = Tensor::from_array(([1_usize, 3, 112, 112], input))?;
        let output = self.recognizer.run(ort::inputs![tensor])?;
        let (_, first_output) = output
            .iter()
            .next()
            .context("SFace recognizer returned no output tensor")?;
        let mut embedding = first_output.try_extract_tensor::<f32>()?.1.to_vec();
        anyhow::ensure!(
            embedding.len() == SFACE_EMBEDDING_DIM,
            "SFace recognizer returned {} dimensions, expected {SFACE_EMBEDDING_DIM}",
            embedding.len()
        );
        catalog::recognition_policy::normalize(&mut embedding)
            .context("face recognizer returned a zero or non-finite embedding")?;
        Ok(embedding)
    }
}

/// Picks the inference device for the configured policy. `Auto` benchmarks
/// both devices once per process (CUDA only when the whole stack — driver,
/// CUDA runtime, cuDNN, execution provider — initializes) and keeps the
/// faster one: these models are small enough that a latency-bound GPU can
/// lose to the CPU. Any failure falls back to CPU with a diagnostic. Face
/// tests are pinned to CPU so their embeddings stay deterministic regardless
/// of the host GPU.
pub(super) fn resolve_compute_device(policy: FaceGpuPolicy) -> FaceComputeDevice {
    #[cfg(test)]
    {
        let _ = policy;
        FaceComputeDevice::Cpu
    }
    #[cfg(not(test))]
    match policy {
        FaceGpuPolicy::Off => FaceComputeDevice::Cpu,
        FaceGpuPolicy::Auto => {
            if !CUDA_EP_COMPILED {
                FaceComputeDevice::Cpu
            } else {
                *AUTO_COMPUTE_DEVICE.get_or_init(benchmark_auto_device)
            }
        }
    }
}

#[cfg(not(test))]
pub(super) fn take_benchmarked_engine(device: FaceComputeDevice) -> Option<FaceEngine> {
    let mut slot = BENCHMARKED_ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.as_ref().is_some_and(|(d, _)| *d == device) {
        slot.take().map(|(_, engine)| engine)
    } else {
        None
    }
}

/// One-time `Auto` probe: time a full YuNet + SFace pass on each device,
/// keep the faster device, and stash the winning `FaceEngine` for reuse by
/// the first worker instead of discarding both sessions and building a third.
#[cfg(not(test))]
pub(super) fn benchmark_auto_device() -> FaceComputeDevice {
    let describe = |result: &Result<(std::time::Duration, FaceEngine)>| match result {
        Ok((duration, _)) => format!("{}ms", duration.as_millis()),
        Err(error) => format!("failed ({error:#})"),
    };
    let cpu = benchmark_device(FaceComputeDevice::Cpu);
    let cuda = benchmark_device(FaceComputeDevice::Cuda);
    let cpu_desc = describe(&cpu);
    let cuda_desc = describe(&cuda);
    match (cpu, cuda) {
        (Ok((cpu_time, cpu_engine)), Ok((cuda_time, cuda_engine))) => {
            let (device, winner) = if cuda_time < cpu_time {
                (FaceComputeDevice::Cuda, cuda_engine)
            } else {
                (FaceComputeDevice::Cpu, cpu_engine)
            };
            *BENCHMARKED_ENGINE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((device, winner));
            crate::trace::slow_event(&format!(
                "face engine: auto device benchmark · cpu {cpu_desc} · cuda {cuda_desc} per photo (YuNet+SFace) → {}",
                device.as_str(),
            ));
            device
        }
        (Ok((_, cpu_engine)), Err(_)) => {
            *BENCHMARKED_ENGINE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some((FaceComputeDevice::Cpu, cpu_engine));
            crate::trace::slow_event(&format!(
                "face engine: auto device benchmark · cpu {cpu_desc} · cuda {cuda_desc} → cpu fallback",
            ));
            FaceComputeDevice::Cpu
        }
        _ => {
            crate::trace::slow_event(&format!(
                "face engine: auto device benchmark · cpu {cpu_desc} · cuda {cuda_desc} → cpu fallback",
            ));
            FaceComputeDevice::Cpu
        }
    }
}

/// Average steady-state duration of one YuNet + SFace pass on `device`,
/// returning the warmed `FaceEngine` so the winning session can be reused.
#[cfg(not(test))]
fn benchmark_device(device: FaceComputeDevice) -> Result<(std::time::Duration, FaceEngine)> {
    const WARMUP_RUNS: usize = 4;
    const TIMED_RUNS: usize = 5;
    let mut engine = FaceEngine::build(device)?;
    let frame = DynamicImage::ImageRgb8(image::RgbImage::from_fn(640, 480, |x, y| {
        Rgb([
            (x * 255 / 640) as u8,
            (y * 255 / 480) as u8,
            ((x + y) % 256) as u8,
        ])
    }));
    let synthetic_face = DetectedFace {
        bounds: [0.25, 0.20, 0.75, 0.80],
        landmarks: [
            [0.40, 0.40],
            [0.60, 0.40],
            [0.50, 0.52],
            [0.42, 0.65],
            [0.58, 0.65],
        ],
        confidence: 0.99,
    };
    for _ in 0..WARMUP_RUNS {
        engine.detect(&frame)?;
        let _ = engine.embedding(&frame, &synthetic_face);
    }
    let started = std::time::Instant::now();
    for _ in 0..TIMED_RUNS {
        engine.detect(&frame)?;
        let _ = engine.embedding(&frame, &synthetic_face);
    }
    Ok((started.elapsed() / TIMED_RUNS as u32, engine))
}

/// ONNX Runtime allows exactly one environment per process (ort rc.14+), so
/// every inference session shares this one. `Environment` is an `Arc` handle,
/// which makes cloning it cheap.
static ORT_ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);

fn ort_environment() -> Result<Environment> {
    let mut current = ORT_ENVIRONMENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(env) = &*current {
        return Ok(env.clone());
    }
    let env = ort::init().build()?;
    *current = Some(env.clone());
    Ok(env)
}

fn build_inference_session(
    model: &[u8],
    device: FaceComputeDevice,
    label: &str,
) -> Result<Session> {
    // Bounded per-worker ORT pools: each session gets two intra-op threads,
    // so N workers use 2N ORT threads; the models are invoked sequentially
    // within each job.
    let env = ort_environment()?;
    let builder = Session::builder(&env)?
        .with_intra_threads(2)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?
        .with_inter_threads(1)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    // Registration errors must propagate (error_on_failure): ort otherwise
    // swallows a failed CUDA EP registration — its log line is compiled out
    // without the tracing feature — and silently commits the session on CPU.
    #[cfg(all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    ))]
    let mut builder = if device == FaceComputeDevice::Cuda {
        use ort::ep::cuda::ConvAlgorithmSearch;
        builder
            .with_execution_providers([ort::ep::CUDA::default()
                .with_device_id(0)
                // The analysis input shapes are fixed, so the exhaustive
                // first-run algorithm benchmarking buys nothing.
                .with_conv_algorithm_search(ConvAlgorithmSearch::Heuristic)
                .build()
                .error_on_failure()])
            .map_err(|error| anyhow::anyhow!(error.to_string()))?
    } else {
        builder
    };
    #[cfg(not(all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )))]
    let mut builder = builder;
    let _ = device;
    builder
        .commit_from_memory(model)
        .with_context(|| format!("load bundled {label}"))
}

pub(super) fn validate_packaged_model_binaries() -> Result<()> {
    // ONNX binaries and license files are verified against assets/face/MANIFEST.sha256
    // at compile time in build.rs; avoid hashing 39 MB of .rodata at runtime.
    if YUNET.is_empty() || SFACE.is_empty() {
        bail!("packaged face model bytes are empty; reinstall Rekesz");
    }
    Ok(())
}

pub fn validate_packaged_face_assets() -> Result<()> {
    static VALIDATED: OnceLock<Result<(), String>> = OnceLock::new();
    match VALIDATED.get_or_init(|| {
        validate_packaged_model_binaries().map_err(|error| format!("{error:#}"))?;
        catalog::recognition::validate_production_calibration_artifact()
            .map_err(|error| format!("validate packaged SFace production policy: {error:#}"))?;
        Ok(())
    }) {
        Ok(()) => Ok(()),
        Err(message) => bail!("{message}"),
    }
}
