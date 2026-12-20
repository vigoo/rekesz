use std::sync::atomic::Ordering;

use super::*;
use crate::catalog::Crop;
use image::ImageBuffer;
use test_r::test;

#[test]
fn identity_recipe_is_pixel_identical() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([30, 60, 90, 255])));
    let (result, actions, warnings) =
        apply(&image, &DevelopRecipe::default(), &AtomicBool::new(false)).unwrap();
    assert_eq!(result.to_rgba8(), image.to_rgba8());
    assert_eq!((actions, warnings), (0, 0));
}

#[test]
fn exposure_brightens_and_curve_is_monotonic() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([64, 64, 64, 255])));
    let recipe = DevelopRecipe {
        exposure_ev: Some(1.0),
        tone_curve: Some(vec![[0.0, 0.0], [0.5, 0.4], [1.0, 1.0]]),
        ..DevelopRecipe::default()
    };
    let (result, actions, _) = apply(&image, &recipe, &AtomicBool::new(false)).unwrap();
    assert!(result.to_rgba8().get_pixel(0, 0)[0] > 64);
    assert_ne!(actions & actions::EXPOSURE, 0);
    assert!(
        sample_curve(recipe.tone_curve.as_ref().unwrap(), 0.25)
            < sample_curve(recipe.tone_curve.as_ref().unwrap(), 0.75)
    );
}

#[test]
fn crop_changes_dimensions_and_cancellation_is_observed() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(100, 80, Rgba([1, 2, 3, 255])));
    let recipe = DevelopRecipe {
        crop: Some(Crop {
            left: 0.25,
            top: 0.25,
            right: 0.75,
            bottom: 0.75,
            angle_degrees: 0.0,
            constrain_aspect: false,
        }),
        ..DevelopRecipe::default()
    };
    let (result, _, _) = apply(&image, &recipe, &AtomicBool::new(false)).unwrap();
    assert_eq!((result.width(), result.height()), (50, 40));
    assert!(apply(&image, &recipe, &AtomicBool::new(true)).is_err());
}

#[test]
fn phase_c_detail_monochrome_and_finishing_are_applied_and_reported() {
    let source = DynamicImage::ImageRgba8(RgbaImage::from_pixel(16, 16, Rgba([120, 80, 40, 255])));
    let recipe = DevelopRecipe {
        detail: Some(crate::catalog::DetailRecipe {
            sharpening: 20.0,
            ..crate::catalog::DetailRecipe::default()
        }),
        texture: Some(10.0),
        monochrome: Some(crate::catalog::MonochromeRecipe { mixer: [0.0; 8] }),
        vignette: Some(crate::catalog::VignetteRecipe {
            amount: -20.0,
            midpoint: 50.0,
            feather: 50.0,
            roundness: 0.0,
        }),
        parametric_curve: Some([5.0, 0.0, 0.0, 0.0]),
        ..DevelopRecipe::default()
    };
    let (output, actions, warnings) = apply(&source, &recipe, &AtomicBool::new(false)).unwrap();
    let pixel = output.to_rgba8().get_pixel(8, 8).to_owned();

    assert_eq!(pixel[0], pixel[1]);
    assert_eq!(pixel[1], pixel[2]);
    assert_ne!(actions & actions::DETAIL, 0);
    assert_ne!(actions & actions::MONOCHROME, 0);
    assert_ne!(actions & actions::VIGNETTE, 0);
    assert_ne!(warnings & warnings::APPROXIMATED, 0);
}

#[test]
fn every_monochrome_hue_sector_changes_its_matching_colour() {
    let colours = [
        [255, 0, 0, 255],
        [255, 191, 0, 255],
        [128, 255, 0, 255],
        [0, 255, 64, 255],
        [0, 255, 255, 255],
        [0, 64, 255, 255],
        [128, 0, 255, 255],
        [255, 0, 191, 255],
    ];
    for (sector, colour) in colours.into_iter().enumerate() {
        let mut baseline = RgbaImage::from_pixel(1, 1, Rgba(colour));
        let mut adjusted = baseline.clone();
        Monochrome::new(crate::catalog::MonochromeRecipe { mixer: [0.0; 8] })
            .apply(&mut baseline, &AtomicBool::new(false))
            .unwrap();
        let mut mixer = [0.0; 8];
        mixer[sector] = 50.0;
        Monochrome::new(crate::catalog::MonochromeRecipe { mixer })
            .apply(&mut adjusted, &AtomicBool::new(false))
            .unwrap();
        assert_ne!(baseline, adjusted, "sector {sector} was ignored");
    }
}

#[test]
fn parametric_curve_is_continuous_across_old_region_boundaries() {
    let mut image = RgbaImage::new(2, 1);
    image.put_pixel(0, 0, Rgba([127, 127, 127, 255]));
    image.put_pixel(1, 0, Rgba([128, 128, 128, 255]));
    ParametricCurve::new([100.0, -100.0, 100.0, -100.0])
        .apply(&mut image, &AtomicBool::new(false))
        .unwrap();
    assert!((i16::from(image.get_pixel(0, 0)[0]) - i16::from(image.get_pixel(1, 0)[0])).abs() < 8);
}

#[test]
fn cancellable_filter_observes_active_cancellation() {
    let image = RgbaImage::from_pixel(800, 800, Rgba([100, 120, 140, 255]));
    let cancelled = std::sync::Arc::new(AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    let worker = std::thread::spawn(move || cancellable_box_blur(&image, 3, &worker_cancelled));
    std::thread::sleep(std::time::Duration::from_millis(1));
    cancelled.store(true, Ordering::Release);
    assert!(worker.join().unwrap().is_err());
}

#[test]
fn phase_d_geometry_heal_and_grain_are_deterministic_and_reported() {
    let mut source = RgbaImage::from_pixel(12, 12, Rgba([80, 80, 80, 255]));
    source.put_pixel(2, 2, Rgba([220, 30, 30, 255]));
    let recipe = DevelopRecipe {
        upright_homography: Some([1.0, 0.0, 0.05, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        lens_distortion: Some(10.0),
        heal_spots: vec![crate::catalog::HealSpot {
            kind: crate::catalog::HealKind::Heal,
            destination: [0.5, 0.5],
            source: [2.0 / 12.0, 2.0 / 12.0],
            radius: 0.15,
            opacity: 1.0,
            feather: 0.0,
        }],
        grain: Some(crate::catalog::GrainRecipe {
            amount: 15.0,
            size: 30.0,
            roughness: 50.0,
            seed: 42,
        }),
        ..DevelopRecipe::default()
    };
    let source = DynamicImage::ImageRgba8(source);
    let first = apply(&source, &recipe, &AtomicBool::new(false)).unwrap();
    let second = apply(&source, &recipe, &AtomicBool::new(false)).unwrap();

    assert_eq!(first.0.to_rgba8(), second.0.to_rgba8());
    assert_ne!(first.1 & actions::UPRIGHT, 0);
    assert_ne!(first.1 & actions::LENS, 0);
    assert_ne!(first.1 & actions::HEAL, 0);
    assert_ne!(first.1 & actions::GRAIN, 0);
    assert_ne!(first.2 & warnings::APPROXIMATED, 0);
}

#[test]
fn singular_homography_is_rejected() {
    let image = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]));
    assert!(
        Homography::new([0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0])
            .apply(&mut image.clone(), &AtomicBool::new(false))
            .is_err()
    );
}

#[test]
fn clone_and_heal_have_distinct_semantics() {
    let mut source = RgbaImage::from_pixel(20, 20, Rgba([20, 30, 40, 255]));
    source.put_pixel(2, 2, Rgba([200, 50, 40, 255]));
    source.put_pixel(10, 10, Rgba([70, 90, 110, 255]));
    let base = crate::catalog::HealSpot {
        kind: crate::catalog::HealKind::Clone,
        destination: [10.0 / 19.0, 10.0 / 19.0],
        source: [2.0 / 19.0, 2.0 / 19.0],
        radius: 0.08,
        opacity: 1.0,
        feather: 0.0,
    };
    let mut cloned = source.clone();
    Heal::new(&[base])
        .apply(&mut cloned, &AtomicBool::new(false))
        .unwrap();
    let mut healed = source;
    Heal::new(&[crate::catalog::HealSpot {
        kind: crate::catalog::HealKind::Heal,
        ..base
    }])
    .apply(&mut healed, &AtomicBool::new(false))
    .unwrap();

    assert_ne!(cloned.get_pixel(10, 10), healed.get_pixel(10, 10));
    assert!(cloned.get_pixel(10, 10)[0] > healed.get_pixel(10, 10)[0]);
}

#[test]
fn heal_accepts_normalized_image_boundaries() {
    let mut image = RgbaImage::from_pixel(8, 8, Rgba([20, 30, 40, 255]));
    image.put_pixel(0, 0, Rgba([200, 100, 50, 255]));
    Heal::new(&[
        crate::catalog::HealSpot {
            kind: crate::catalog::HealKind::Clone,
            destination: [1.0, 1.0],
            source: [0.0, 0.0],
            radius: 0.01,
            opacity: 1.0,
            feather: 0.0,
        },
        crate::catalog::HealSpot {
            kind: crate::catalog::HealKind::Clone,
            destination: [0.0, 0.0],
            source: [1.0, 1.0],
            radius: 0.01,
            opacity: 1.0,
            feather: 0.0,
        },
    ])
    .apply(&mut image, &AtomicBool::new(false))
    .unwrap();
}

#[test]
fn phase_d_pixel_passes_observe_active_cancellation() {
    fn cancelled_during(
        operation: impl FnOnce(&AtomicBool) -> image::ImageResult<()> + Send + 'static,
    ) {
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let worker = std::thread::spawn(move || operation(&worker_cancelled));
        std::thread::sleep(std::time::Duration::from_millis(1));
        cancelled.store(true, Ordering::Release);
        assert!(worker.join().unwrap().is_err());
    }

    cancelled_during(|cancelled| {
        let mut image = RgbaImage::from_pixel(2_000, 2_000, Rgba([80, 90, 100, 255]));
        Heal::new(&[crate::catalog::HealSpot {
            kind: crate::catalog::HealKind::Clone,
            destination: [0.5, 0.5],
            source: [0.25, 0.25],
            radius: 0.5,
            opacity: 1.0,
            feather: 0.5,
        }])
        .apply(&mut image, cancelled)
    });
    cancelled_during(|cancelled| {
        LensDistortion::new(20.0).apply(&mut RgbaImage::new(2_000, 2_000), cancelled)
    });
    cancelled_during(|cancelled| {
        Homography::new([1.0, 0.0, 0.05, 0.0, 1.0, 0.05, 0.0, 0.0, 1.0])
            .apply(&mut RgbaImage::new(2_000, 2_000), cancelled)
    });
    cancelled_during(|cancelled| {
        let mut image = RgbaImage::new(2_000, 2_000);
        Grain::new(crate::catalog::GrainRecipe {
            amount: 20.0,
            size: 30.0,
            roughness: 50.0,
            seed: 1,
        })
        .apply(&mut image, cancelled)
    });
}

#[test]
fn grain_is_deterministic_per_asset_seed() {
    let source = RgbaImage::from_pixel(32, 32, Rgba([128, 128, 128, 255]));
    let grain = crate::catalog::GrainRecipe {
        amount: 20.0,
        size: 30.0,
        roughness: 50.0,
        seed: 1,
    };
    let mut first = source.clone();
    let mut repeat = source.clone();
    let mut other = source;
    Grain::new(grain)
        .apply(&mut first, &AtomicBool::new(false))
        .unwrap();
    Grain::new(grain)
        .apply(&mut repeat, &AtomicBool::new(false))
        .unwrap();
    Grain::new(crate::catalog::GrainRecipe { seed: 2, ..grain })
        .apply(&mut other, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(first, repeat);
    assert_ne!(first, other);
}

#[test]
fn clarity_at_zero_is_a_pixel_identical_noop() {
    let image = RgbaImage::from_pixel(16, 16, Rgba([90, 140, 200, 255]));
    let mut result = image.clone();
    Clarity::new(0.0)
        .apply(&mut result, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(result, image);
}

#[test]
fn clarity_keeps_neutral_gradients_neutral() {
    let mut image = RgbaImage::new(64, 64);
    for y in 0..64 {
        for x in 0..64 {
            let value = (x * 4) as u8;
            image.put_pixel(x, y, Rgba([value, value, value, 255]));
        }
    }
    let mut result = image.clone();
    Clarity::new(100.0)
        .apply(&mut result, &AtomicBool::new(false))
        .unwrap();
    for (original, adjusted) in image.pixels().zip(result.pixels()) {
        assert_eq!(adjusted[0], adjusted[1], "green diverged from red");
        assert_eq!(adjusted[1], adjusted[2], "blue diverged from green");
        let _ = original;
    }
}

#[test]
fn positive_clarity_increases_edge_contrast_and_negative_reduces_it() {
    let mut image = RgbaImage::new(270, 540);
    for y in 0..540 {
        for x in 0..270 {
            let value = if x < 135 { 51_u8 } else { 191_u8 };
            image.put_pixel(x, y, Rgba([value, value, value, 255]));
        }
    }
    let edge_difference = |image: &RgbaImage| {
        let before = i32::from(image.get_pixel(134, 270)[0]);
        let after = i32::from(image.get_pixel(135, 270)[0]);
        (after - before).abs()
    };
    let baseline = edge_difference(&image);
    let mut boosted = image.clone();
    Clarity::new(100.0)
        .apply(&mut boosted, &AtomicBool::new(false))
        .unwrap();
    assert!(
        edge_difference(&boosted) > baseline,
        "positive clarity must open the edge gap: {} -> {}",
        baseline,
        edge_difference(&boosted)
    );
    let mut flattened = image.clone();
    Clarity::new(-100.0)
        .apply(&mut flattened, &AtomicBool::new(false))
        .unwrap();
    assert!(
        edge_difference(&flattened) < baseline,
        "negative clarity must close the edge gap: {} -> {}",
        baseline,
        edge_difference(&flattened)
    );
}

#[test]
fn clarity_leaves_saturated_blacks_and_whites_untouched() {
    let mut image = RgbaImage::new(270, 540);
    for y in 0..540 {
        for x in 0..270 {
            let value = if y < 180 {
                0_u8
            } else if y < 360 {
                128_u8
            } else {
                255_u8
            };
            image.put_pixel(x, y, Rgba([value, value, value, 255]));
        }
    }
    let mut result = image.clone();
    Clarity::new(100.0)
        .apply(&mut result, &AtomicBool::new(false))
        .unwrap();
    for y in [0, 179, 360, 539] {
        for x in [0, 135, 269] {
            assert_eq!(
                result.get_pixel(x, y),
                image.get_pixel(x, y),
                "extreme tone at ({x},{y}) changed"
            );
        }
    }
}

#[test]
fn presence_at_zero_is_a_pixel_identical_noop() {
    let image = RgbaImage::from_pixel(16, 16, Rgba([90, 140, 200, 255]));
    let mut round_trip = image.clone();
    Presence::new(Some(0.0), Some(0.0))
        .apply(&mut round_trip, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(
        round_trip, image,
        "u8 to linear to u8 must round-trip exactly"
    );
}

#[test]
fn rotated_crop_preserves_lightroom_aspect_ratio_and_straightens_horizon() {
    // 300x400 portrait (3:4) with Lightroom's exact +3 deg inscribed 3:4 crop.
    let crop = crate::catalog::Crop {
        left: 0.065313,
        top: 0.014287,
        right: 0.934687,
        bottom: 0.985713,
        angle_degrees: 3.0,
        constrain_aspect: true,
    };
    let crop_box = resolve_display_crop_box(crop, 300, 400, Some(1)).expect("valid crop box");
    let aspect = crop_box.width() / crop_box.height();
    assert!(
        (aspect - 0.75).abs() < 1e-3,
        "expected 3:4 aspect ratio, got {aspect:.5}"
    );

    // Draw a line sloping down +3 deg to the right; straightening must make it horizontal.
    let mut image = RgbaImage::from_pixel(300, 400, Rgba([0, 0, 0, 255]));
    let tan3 = 3.0_f32.to_radians().tan();
    for x in 0..300_u32 {
        let y = (200.0 + (x as f32 - 150.0) * tan3).round() as i32;
        for dy in -1..=1 {
            let py = y + dy;
            if (0..400).contains(&py) {
                image.put_pixel(x, py as u32, Rgba([255, 255, 255, 255]));
            }
        }
    }
    let mut cropped = image;
    CropAction::new(crop, Some(1))
        .apply(&mut cropped, &AtomicBool::new(false))
        .unwrap();
    let mid_y = cropped.height() / 2;
    for x in [20, cropped.width() / 2, cropped.width() - 20] {
        let bright = (mid_y - 2..=mid_y + 2).any(|y| cropped.get_pixel(x, y)[0] > 180);
        assert!(bright, "straightened horizon missing near mid_y at x={x}");
    }
}

#[test]
fn oriented_crop_maps_sensor_coordinates_through_exif_orientation_8() {
    // 600x400 sensor rotated 90 deg CCW (EXIF orientation 8) -> 400x600 display.
    // Lightroom's CropLeft=0.12 (sensor left) corresponds to display bottom;
    // CropTop=0.07 (sensor top) corresponds to display left.
    let crop = crate::catalog::Crop {
        left: 0.040598,
        top: 0.146150,
        right: 0.959402,
        bottom: 0.853850,
        angle_degrees: -6.5099,
        constrain_aspect: true,
    };
    let crop_box = resolve_display_crop_box(crop, 400, 600, Some(8)).expect("valid crop box");
    let aspect = crop_box.width() / crop_box.height();
    assert!(
        (aspect - (2.0 / 3.0)).abs() < 1e-3,
        "expected 2:3 portrait aspect ratio, got {aspect:.5}"
    );
}

#[test]
fn color_runs_after_presence_so_negative_saturation_controls_dehazed_chroma() {
    let mut source = RgbaImage::new(32, 32);
    for y in 0..32 {
        for x in 0..32 {
            // Hazy bluish scene with moderate contrast.
            let base = if x < 16 { 110_u8 } else { 180_u8 };
            source.put_pixel(
                x,
                y,
                Rgba([base.saturating_sub(25), base, base.saturating_add(30), 255]),
            );
        }
    }
    let recipe = DevelopRecipe {
        dehaze: Some(50.0),
        saturation: Some(-100.0),
        ..DevelopRecipe::default()
    };
    let (rendered, _, _) = apply(
        &DynamicImage::ImageRgba8(source),
        &recipe,
        &AtomicBool::new(false),
    )
    .unwrap();
    let rgba = rendered.to_rgba8();
    for pixel in rgba.pixels() {
        let spread = pixel[0].max(pixel[1]).max(pixel[2]) - pixel[0].min(pixel[1]).min(pixel[2]);
        assert!(
            spread <= 2,
            "Saturation=-100 after Dehaze=+50 must stay neutral gray, got {pixel:?}"
        );
    }
}

#[test]
fn non_raw_negative_blacks_preserves_highlight_headroom_and_handles_low_key_whites() {
    let source =
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(16, 16, Rgba([220, 220, 220, 255])));
    let without_blacks = DevelopRecipe {
        exposure_ev: Some(1.0),
        whites: Some(-80.0),
        ..DevelopRecipe::default()
    };
    let tiny_blacks = DevelopRecipe {
        blacks: Some(-1.0),
        ..without_blacks.clone()
    };
    let (a, _, _) = apply(&source, &without_blacks, &AtomicBool::new(false)).unwrap();
    let (b, _, _) = apply(&source, &tiny_blacks, &AtomicBool::new(false)).unwrap();
    let diff = a.to_rgba8().get_pixel(8, 8)[0].abs_diff(b.to_rgba8().get_pixel(8, 8)[0]);
    assert!(
        diff <= 1,
        "Blacks=-1 must not discontinuously clip Exposure>0 headroom (diff={diff})"
    );
}

#[test]
fn vignette_roundness_feather_small_dimensions_and_nan_safety() {
    // 1x1 and 2x2 must succeed and preserve alpha.
    let mut one = RgbaImage::from_pixel(1, 1, Rgba([180, 180, 180, 123]));
    let v = Vignette::new(crate::catalog::VignetteRecipe {
        amount: -60.0,
        midpoint: 50.0,
        feather: 50.0,
        roundness: 0.0,
    });
    v.apply(&mut one, &AtomicBool::new(false)).unwrap();
    assert_eq!(one.get_pixel(0, 0)[3], 123);

    let mut two = RgbaImage::from_pixel(2, 2, Rgba([200, 200, 200, 200]));
    v.apply(&mut two, &AtomicBool::new(false)).unwrap();
    assert!(
        two.get_pixel(0, 0)[0] < 160,
        "2x2 corners must darken cleanly"
    );
    assert_eq!(two.get_pixel(0, 0)[3], 200);

    // Negative roundness is rectangular (convex, higher exponent -> larger radius
    // at edge midpoint (x=0, y=mid)), positive roundness is circular (smaller
    // darkening on long-axis center vs corners on a wide frame).
    let mut rect = RgbaImage::from_pixel(64, 32, Rgba([200, 200, 200, 255]));
    Vignette::new(crate::catalog::VignetteRecipe {
        amount: -80.0,
        midpoint: 50.0,
        feather: 0.0,
        roundness: -100.0,
    })
    .apply(&mut rect, &AtomicBool::new(false))
    .unwrap();
    // Center stays untouched; corners darken strongly.
    assert_eq!(rect.get_pixel(32, 16)[0], 200);
    assert!(rect.get_pixel(0, 0)[0] < 130);

    // Non-finite parameters must be safe no-ops rather than blacking out the image.
    let mut nan_img = RgbaImage::from_pixel(8, 8, Rgba([150, 150, 150, 255]));
    Vignette::new(crate::catalog::VignetteRecipe {
        amount: f32::NAN,
        midpoint: f32::NAN,
        feather: f32::NAN,
        roundness: f32::NAN,
    })
    .apply(&mut nan_img, &AtomicBool::new(false))
    .unwrap();
    assert_eq!(nan_img.get_pixel(0, 0)[0], 150);
}

#[test]
fn non_raw_detail_guided_nr_preserves_edges_and_observes_cancellation() {
    let mut source = RgbaImage::new(32, 32);
    for y in 0..32 {
        for x in 0..32 {
            let base: i16 = if x < 16 { 60 } else { 180 };
            let grain: i16 = if (x + y) % 2 == 0 { 6 } else { -6 };
            let v = (base + grain).clamp(0, 255) as u8;
            source.put_pixel(x, y, Rgba([v, v, v, 255]));
        }
    }
    let detail = Detail::new(crate::catalog::DetailRecipe {
        luminance_noise_reduction: 80.0,
        luminance_detail: 50.0,
        color_noise_reduction: 25.0,
        ..Default::default()
    });
    let mut denoised = source.clone();
    detail
        .apply(&mut denoised, &AtomicBool::new(false))
        .unwrap();
    let before_grain =
        (i16::from(source.get_pixel(4, 8)[0]) - i16::from(source.get_pixel(5, 8)[0])).abs();
    let after_grain =
        (i16::from(denoised.get_pixel(4, 8)[0]) - i16::from(denoised.get_pixel(5, 8)[0])).abs();
    assert!(
        after_grain <= before_grain / 2,
        "flat grain not smoothed: before={before_grain}, after={after_grain}"
    );
    let edge_before =
        (i16::from(source.get_pixel(16, 16)[0]) - i16::from(source.get_pixel(15, 16)[0])).abs();
    let edge_after =
        (i16::from(denoised.get_pixel(16, 16)[0]) - i16::from(denoised.get_pixel(15, 16)[0])).abs();
    assert!(
        edge_after > edge_before * 3 / 4,
        "step edge over-smoothed: before={edge_before}, after={edge_after}"
    );
    assert!(detail.apply(&mut source, &AtomicBool::new(true)).is_err());
}

#[test]
fn non_raw_clarity_delegates_to_shared_presence_core_and_handles_edge_cases() {
    let mut empty = RgbaImage::new(0, 0);
    Clarity::new(50.0)
        .apply(&mut empty, &AtomicBool::new(false))
        .unwrap();

    let mut nan_img = RgbaImage::from_pixel(4, 4, Rgba([100, 120, 140, 255]));
    Clarity::new(f32::NAN)
        .apply(&mut nan_img, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(nan_img.get_pixel(0, 0).0, [100, 120, 140, 255]);

    assert!(
        Clarity::new(50.0)
            .apply(&mut nan_img, &AtomicBool::new(true))
            .is_err()
    );
}

#[test]
fn parametric_lut_stays_monotonic_and_endpoint_pinned_under_extreme_opposing_controls() {
    let lut = ParametricLut::from_controls([100.0, -100.0, 100.0, -100.0])
        .expect("non-zero controls build a LUT");
    let entries = lut.entries();
    assert_eq!(entries[0], 0.0);
    assert_eq!(entries[255], 1.0);
    for i in 1..256 {
        assert!(entries[i] >= entries[i - 1], "non-monotonic LUT at {i}");
    }
    assert!(
        ParametricLut::from_controls([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0]).is_none()
    );
}

#[test]
fn non_raw_highlights_and_rgb_contrast_behave_physically() {
    // Clipped white sky + midtone under Highlights=-100 + Exposure=+0.5 stays bright white.
    let mut img = RgbaImage::new(4, 2);
    for x in 0..4 {
        img.put_pixel(x, 0, Rgba([255, 255, 255, 255]));
        img.put_pixel(x, 1, Rgba([180, 140, 50, 255]));
    }
    let recipe = DevelopRecipe {
        exposure_ev: Some(0.5),
        highlights: Some(-100.0),
        whites: Some(30.0),
        contrast: Some(50.0),
        ..Default::default()
    };
    let (out, _, _) = apply(
        &DynamicImage::ImageRgba8(img),
        &recipe,
        &AtomicBool::new(false),
    )
    .unwrap();
    let rgba = out.to_rgba8();
    assert!(
        rgba.get_pixel(0, 0)[0] >= 245,
        "clipped white sky darkened excessively: {:?}",
        rgba.get_pixel(0, 0)
    );
    // Warm golden midtone retains R > G > B ordering.
    let gold = rgba.get_pixel(0, 1);
    assert!(gold[0] > gold[1] && gold[1] > gold[2], "{gold:?}");
}

#[test]
fn non_raw_detail_handles_nan_sharpen_parameters_without_blackout() {
    let mut img = RgbaImage::from_pixel(8, 8, Rgba([120, 140, 160, 255]));
    Detail::new(crate::catalog::DetailRecipe {
        sharpening: 50.0,
        sharpen_radius: f32::NAN,
        sharpen_detail: f32::NAN,
        edge_masking: f32::NAN,
        luminance_noise_reduction: 15.0,
        luminance_contrast: 100.0,
        ..Default::default()
    })
    .apply(&mut img, &AtomicBool::new(false))
    .unwrap();
    let px = img.get_pixel(4, 4).0;
    assert_eq!(px, [120, 140, 160, 255]);
}

#[test]
fn non_raw_positive_exposure_rolls_off_highlights_instead_of_hard_clipping() {
    // Two distinct bright highlight tones (sRGB 210 vs 245) under +1.0 EV
    // would both hard-clip to 255 without a display shoulder; with the soft
    // shoulder they remain clearly separated and strictly ordered.
    let mut img = RgbaImage::new(8, 2);
    for x in 0..8 {
        img.put_pixel(x, 0, Rgba([210, 210, 210, 255]));
        img.put_pixel(x, 1, Rgba([245, 245, 245, 255]));
    }
    let recipe = DevelopRecipe {
        exposure_ev: Some(1.0),
        ..DevelopRecipe::default()
    };
    let (out, _, _) = apply(
        &DynamicImage::ImageRgba8(img),
        &recipe,
        &AtomicBool::new(false),
    )
    .unwrap();
    let rgba = out.to_rgba8();
    let hi_lo = rgba.get_pixel(4, 0)[0];
    let hi_hi = rgba.get_pixel(4, 1)[0];
    assert!(
        hi_lo < 252 && hi_hi > hi_lo,
        "positive Exposure hard-clipped highlights instead of rolling off: {hi_lo} vs {hi_hi}"
    );
}

#[test]
fn non_raw_negative_blacks_anchors_hazy_floor_without_crushing_mid_shadows() {
    // Hazy frame whose darkest pixels sit at sRGB 80 (~0.31 perceptual).
    let mut hazy = RgbaImage::from_pixel(16, 16, Rgba([80, 95, 115, 255]));
    for x in 8..16 {
        for y in 0..16 {
            hazy.put_pixel(x, y, Rgba([200, 205, 215, 255]));
        }
    }
    let recipe = DevelopRecipe {
        blacks: Some(-60.0),
        ..DevelopRecipe::default()
    };
    let (out, _, _) = apply(
        &DynamicImage::ImageRgba8(hazy),
        &recipe,
        &AtomicBool::new(false),
    )
    .unwrap();
    let rgba = out.to_rgba8();
    let dark = rgba.get_pixel(2, 2);
    let bright = rgba.get_pixel(12, 8);
    assert!(
        dark[0] < 52,
        "hazy black floor was not anchored strongly enough: {dark:?}"
    );
    assert!(
        bright[0] > 180,
        "hazy Blacks darkened bright highlights too much: {bright:?}"
    );
}
