use std::sync::{Arc, atomic::AtomicBool};

use image::GenericImageView;

use super::{LinearRenderOptions, downsample_linear, render_linear, render_linear_with_exposure};
use crate::{
    catalog::{DetailRecipe, DevelopRecipe, MonochromeRecipe},
    rendering::photographic::{PhotographicSettings, rawler_stage::LinearRgb},
};
use test_r::test;

#[test]
fn authored_linear_pipeline_has_stable_pixels_and_metadata() {
    let width = 7;
    let height = 5;
    let pixels = (0..width * height)
        .map(|index| {
            let x = (index % width) as f32 / (width - 1) as f32;
            let y = (index / width) as f32 / (height - 1) as f32;
            [0.02 + x * 0.8, 0.03 + y * 0.6, 0.04 + (x + y) * 0.25]
        })
        .collect();
    let recipe = DevelopRecipe {
        exposure_ev: Some(0.35),
        contrast: Some(12.0),
        highlights: Some(-18.0),
        shadows: Some(21.0),
        whites: Some(7.0),
        blacks: Some(-5.0),
        texture: Some(8.0),
        dehaze: Some(3.0),
        saturation: Some(9.0),
        vibrance: Some(14.0),
        detail: Some(DetailRecipe {
            sharpening: 25.0,
            sharpen_radius: 1.0,
            sharpen_detail: 20.0,
            luminance_noise_reduction: 5.0,
            ..DetailRecipe::default()
        }),
        monochrome: Some(MonochromeRecipe {
            mixer: [2.0, -1.0, 3.0, 0.0, -2.0, 1.0, 4.0, -3.0],
        }),
        parametric_curve: Some([5.0, -3.0, 4.0, -2.0]),
        ..DevelopRecipe::default()
    };
    let (image, metadata) = render_linear(
        LinearRgb {
            width,
            height,
            pixels,
        },
        Some(image::metadata::Orientation::Rotate90),
        &PhotographicSettings::default(),
        Some(&recipe),
        &Arc::new(AtomicBool::new(false)),
    )
    .unwrap();

    let hash = image
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    assert_eq!(image.dimensions(), (height, width));
    assert_eq!(hash, 10_421_714_253_528_858_758);
    assert_eq!(metadata.automatic_exposure_stops, 0.0);
    assert!((metadata.total_exposure_stops - 1.1).abs() < f32::EPSILON);
    assert_eq!(metadata.orientation_applied, Some(6));
}

#[test]
fn downsample_linear_parallel_path_preserves_gradients_and_observes_cancellation() {
    let width = 320_u32;
    let height = 240_u32;
    let pixels: Vec<[f32; 3]> = (0..width * height)
        .map(|i| {
            let x = (i % width) as f32 / width as f32;
            let y = (i / width) as f32 / height as f32;
            [x, y, 0.5]
        })
        .collect();
    let linear = LinearRgb {
        width,
        height,
        pixels: pixels.clone(),
    };
    let cancelled = AtomicBool::new(false);
    let down = downsample_linear(linear, 160, &cancelled).unwrap();
    assert_eq!((down.width, down.height), (160, 120));
    assert_eq!(down.pixels.len(), 160 * 120);
    // Constant channel stays 0.5 everywhere; linear ramp stays monotonic.
    for px in &down.pixels {
        assert!(
            (px[2] - 0.5).abs() < 1e-5,
            "constant channel drifted: {px:?}"
        );
    }
    assert!(down.pixels[0][0] < down.pixels[159][0]);
    assert!(down.pixels[0][1] < down.pixels[119 * 160][1]);

    // Cancelled request fails promptly.
    let cancelled = AtomicBool::new(true);
    let err = downsample_linear(
        LinearRgb {
            width,
            height,
            pixels: pixels.clone(),
        },
        160,
        &cancelled,
    );
    assert!(err.is_err());

    // Precomputing auto-exposure before box downsampling preserves exact
    // full-resolution exposure stops on baseline renders.
    let settings = PhotographicSettings::default();
    let not_cancelled = Arc::new(AtomicBool::new(false));
    let full_exposure = crate::rendering::photographic::exposure::exposure_multiplier(
        &pixels,
        settings.auto_exposure,
        &not_cancelled,
    )
    .unwrap();
    let (_, full_meta) = render_linear(
        LinearRgb {
            width,
            height,
            pixels,
        },
        None,
        &settings,
        None,
        &not_cancelled,
    )
    .unwrap();
    let (_, down_meta) = render_linear_with_exposure(
        down,
        None,
        &settings,
        None,
        &LinearRenderOptions {
            precomputed_automatic: Some(full_exposure),
            ..LinearRenderOptions::default()
        },
        &not_cancelled,
    )
    .unwrap();
    assert_eq!(
        down_meta.automatic_exposure_stops,
        full_meta.automatic_exposure_stops
    );
}
