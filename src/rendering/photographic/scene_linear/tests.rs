use std::sync::atomic::AtomicBool;

use super::{apply_detail_controls, apply_recipe_scene_linear};
use crate::rendering::photographic::PhotographicSettings;
use test_r::test;

#[test]
fn catalog_recipe_uses_fixed_baseline_and_applies_authored_exposure_before_curves() {
    let mut baseline = vec![[0.25; 3]];
    let mut developed = baseline.clone();
    let recipe = crate::catalog::DevelopRecipe {
        exposure_ev: Some(1.0),
        tone_curve: Some(vec![[0.0, 0.0], [0.5, 0.25], [1.0, 1.0]]),
        ..crate::catalog::DevelopRecipe::default()
    };
    let settings = PhotographicSettings::default();
    let baseline_anchor = apply_recipe_scene_linear(
        &mut baseline,
        1,
        1,
        &settings,
        None,
        0.0,
        &AtomicBool::new(false),
    )
    .unwrap();
    let developed_anchor = apply_recipe_scene_linear(
        &mut developed,
        1,
        1,
        &settings,
        Some(&recipe),
        1.25,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_ne!(baseline_anchor, 1.0);
    assert_eq!(developed_anchor, 1.0);
    // Exposure (+1.0 EV + 1.25 baseline stops) lifts 0.25 to ~1.1892 before
    // the curve; the curve preserves scene-linear highlight headroom above 1.0.
    let expected = 0.25 * 2.0_f32.powf(2.25);
    assert!(
        (developed[0][0] - expected).abs() < 0.001,
        "expected {expected}, got {}",
        developed[0][0]
    );
}

#[test]
fn even_a_recipe_without_exposure_disables_aesthetic_auto_exposure() {
    let settings = PhotographicSettings::default();
    let mut baseline = vec![[0.05; 3]];
    let mut developed = baseline.clone();
    let recipe = crate::catalog::DevelopRecipe {
        saturation: Some(10.0),
        ..crate::catalog::DevelopRecipe::default()
    };
    let baseline_automatic = apply_recipe_scene_linear(
        &mut baseline,
        1,
        1,
        &settings,
        None,
        0.0,
        &AtomicBool::new(false),
    )
    .unwrap();
    let developed_automatic = apply_recipe_scene_linear(
        &mut developed,
        1,
        1,
        &settings,
        Some(&recipe),
        1.25,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(baseline_automatic > 1.0);
    assert_eq!(developed_automatic, 1.0);
}

#[test]
fn sharpen_radius_changes_the_scene_linear_result() {
    let mut small_radius = vec![[0.1; 3]; 49];
    small_radius[24] = [1.0; 3];
    let mut large_radius = small_radius.clone();
    let recipe = |radius| crate::catalog::DevelopRecipe {
        detail: Some(crate::catalog::DetailRecipe {
            sharpening: 100.0,
            sharpen_radius: radius,
            sharpen_detail: 50.0,
            ..crate::catalog::DetailRecipe::default()
        }),
        ..crate::catalog::DevelopRecipe::default()
    };
    apply_detail_controls(
        &mut small_radius,
        7,
        7,
        &recipe(1.0),
        &AtomicBool::new(false),
    )
    .unwrap();
    apply_detail_controls(
        &mut large_radius,
        7,
        7,
        &recipe(3.0),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_ne!(small_radius, large_radius);
}

#[test]
fn pixel_passes_observe_cancellation() {
    let mut pixels = vec![[0.2, 0.3, 0.4]; 16];
    let recipe = crate::catalog::DevelopRecipe {
        texture: Some(10.0),
        monochrome: Some(crate::catalog::MonochromeRecipe { mixer: [0.0; 8] }),
        parametric_curve: Some([1.0; 4]),
        ..crate::catalog::DevelopRecipe::default()
    };
    assert!(apply_detail_controls(&mut pixels, 4, 4, &recipe, &AtomicBool::new(true)).is_err());
}

#[test]
fn every_scene_linear_recipe_group_changes_pixels() {
    let curve = Some(vec![[0.0, 0.15], [1.0, 0.85]]);
    let cases = [
        crate::catalog::DevelopRecipe {
            tone_curve: curve.clone(),
            ..Default::default()
        },
        crate::catalog::DevelopRecipe {
            tone_curve_red: curve.clone(),
            tone_curve_green: curve.clone(),
            tone_curve_blue: curve,
            ..Default::default()
        },
        crate::catalog::DevelopRecipe {
            detail: Some(crate::catalog::DetailRecipe {
                sharpening: 100.0,
                sharpen_radius: 1.0,
                sharpen_detail: 50.0,
                ..Default::default()
            }),
            ..Default::default()
        },
        crate::catalog::DevelopRecipe {
            texture: Some(50.0),
            dehaze: Some(25.0),
            ..Default::default()
        },
        crate::catalog::DevelopRecipe {
            monochrome: Some(crate::catalog::MonochromeRecipe { mixer: [20.0; 8] }),
            ..Default::default()
        },
        crate::catalog::DevelopRecipe {
            clarity: Some(60.0),
            ..Default::default()
        },
    ];
    let source = (0..49)
        .map(|index| {
            let value = index as f32 / 50.0 + 0.01;
            [value, value * 0.7, value * 0.4]
        })
        .collect::<Vec<_>>();
    for recipe in cases {
        let mut pixels = source.clone();
        apply_recipe_scene_linear(
            &mut pixels,
            7,
            7,
            &PhotographicSettings::default(),
            Some(&recipe),
            0.0,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_ne!(
            pixels, source,
            "recipe group did not affect scene-linear pixels"
        );
    }
}

#[test]
fn perceptual_srgb_tone_curve_preserves_midgray_headroom_and_lifted_blacks() {
    // S-curve pinned at perceptual mid-gray (0.5, 0.5) must not darken linear
    // mid-gray (0.5^2.2 ~= 0.2176) and must preserve linear headroom > 1.0.
    let s_curve = vec![
        [0.0, 0.0],
        [0.25, 0.20],
        [0.5, 0.5],
        [0.75, 0.80],
        [1.0, 1.0],
    ];
    let mid_linear = 0.5_f32.powf(2.2);
    let recipe = crate::catalog::DevelopRecipe {
        tone_curve: Some(s_curve),
        ..Default::default()
    };
    let mut pixels = vec![[mid_linear; 3], [2.25; 3]];
    apply_recipe_scene_linear(
        &mut pixels,
        2,
        1,
        &PhotographicSettings::default(),
        Some(&recipe),
        0.0,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(
        (pixels[0][0] - mid_linear).abs() < 1e-4,
        "mid-gray shifted: {} vs {mid_linear}",
        pixels[0][0]
    );
    assert!(
        (pixels[1][0] - 2.25).abs() < 1e-4,
        "highlight headroom lost: {}",
        pixels[1][0]
    );

    // Lifted-black curve lifts pure black [0, 0, 0] smoothly instead of
    // leaving zero-valued black speckles.
    let faded = crate::catalog::DevelopRecipe {
        tone_curve: Some(vec![[0.0, 0.1], [1.0, 1.0]]),
        ..Default::default()
    };
    let mut black = vec![[0.0; 3]];
    apply_recipe_scene_linear(
        &mut black,
        1,
        1,
        &PhotographicSettings::default(),
        Some(&faded),
        0.0,
        &AtomicBool::new(false),
    )
    .unwrap();
    let expected_lift = 0.1_f32.powf(2.2);
    assert!(
        (black[0][0] - expected_lift).abs() < 1e-5,
        "black lift failed: {:?}",
        black[0]
    );
}

#[test]
fn luminance_invariant_rgb_contrast_deepens_chroma_without_luma_drift() {
    let settings = PhotographicSettings::default();
    let cancelled = AtomicBool::new(false);
    // Warm yellow/gold sample near the contrast pivot (luma ~= 0.135).
    let gold = [0.22_f32, 0.13, 0.02];
    let luma_before = 0.2126 * gold[0] + 0.7152 * gold[1] + 0.0722 * gold[2];
    let sat_before = (gold[0] - gold[2]) / gold[0];
    let mut pixels = vec![gold; 16];
    let recipe = crate::catalog::DevelopRecipe {
        contrast: Some(60.0),
        ..Default::default()
    };
    apply_recipe_scene_linear(&mut pixels, 4, 4, &settings, Some(&recipe), 0.0, &cancelled)
        .unwrap();
    let out = pixels[0];
    let luma_after = 0.2126 * out[0] + 0.7152 * out[1] + 0.0722 * out[2];
    let sat_after = (out[0] - out[2]) / out[0].max(1e-6);
    let contrast_gamma = 2.0_f32.powf(0.60 * 0.50);
    let expected_luma = 0.135 * (luma_before / 0.135).powf(contrast_gamma);
    assert!(
        (luma_after - expected_luma).abs() < 1e-4,
        "contrast drifted luma: {luma_after} vs {expected_luma}"
    );
    assert!(
        sat_after > sat_before,
        "positive contrast should deepen yellow chroma: {sat_after} <= {sat_before}"
    );
}

#[test]
fn negative_blacks_deepens_hazy_floor_and_preserves_highlights() {
    let settings = PhotographicSettings::default();
    let cancelled = AtomicBool::new(false);
    // Hazy frame whose darkest pixels sit at an elevated floor (~0.08 linear).
    let mut hazy = vec![[0.08, 0.08, 0.08]; 100];
    hazy[99] = [10.0, 10.0, 10.0];
    let recipe = crate::catalog::DevelopRecipe {
        blacks: Some(-60.0),
        ..Default::default()
    };
    apply_recipe_scene_linear(&mut hazy, 10, 10, &settings, Some(&recipe), 0.0, &cancelled)
        .unwrap();
    assert!(
        hazy[0][0] < 0.05,
        "hazy floor was not anchored: {:?}",
        hazy[0]
    );
    assert!(
        (hazy[99][0] - 10.0).abs() < 1e-4,
        "highlight headroom shifted under negative Blacks: {:?}",
        hazy[99]
    );
}

#[test]
fn guided_filter_nr_smooths_flat_grain_while_preserving_step_edge() {
    let w = 32_usize;
    let h = 32_usize;
    let mut pixels = vec![[0.0_f32; 3]; w * h];
    for y in 0..h {
        for x in 0..w {
            let base: f32 = if x < w / 2 { 0.04 } else { 0.30 };
            let grain: f32 = if (x + y) % 2 == 0 { 0.005 } else { -0.005 };
            let v = (base + grain).max(0.001);
            pixels[y * w + x] = [v, v, v];
        }
    }
    let recipe = crate::catalog::DevelopRecipe {
        detail: Some(crate::catalog::DetailRecipe {
            luminance_noise_reduction: 80.0,
            luminance_detail: 50.0,
            color_noise_reduction: 25.0,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut denoised = pixels.clone();
    apply_detail_controls(
        &mut denoised,
        w as u32,
        h as u32,
        &recipe,
        &AtomicBool::new(false),
    )
    .unwrap();
    // Flat-region grain amplitude drops substantially.
    let before_diff = (pixels[8 * w + 4][0] - pixels[8 * w + 5][0]).abs();
    let after_diff = (denoised[8 * w + 4][0] - denoised[8 * w + 5][0]).abs();
    assert!(
        after_diff < before_diff * 0.5,
        "flat noise not reduced: before={before_diff}, after={after_diff}"
    );
    // Sharp vertical step edge at x=15 -> x=16 stays crisp.
    let edge_before = (pixels[16 * w + 16][0] - pixels[16 * w + 15][0]).abs();
    let edge_after = (denoised[16 * w + 16][0] - denoised[16 * w + 15][0]).abs();
    assert!(
        edge_after > edge_before * 0.75,
        "step edge blurred too heavily: before={edge_before}, after={edge_after}"
    );
    // Cancellation is honored.
    assert!(
        apply_detail_controls(
            &mut pixels,
            w as u32,
            h as u32,
            &recipe,
            &AtomicBool::new(true)
        )
        .is_err()
    );
}

#[test]
fn scene_linear_nr_and_sharpen_handle_hdr_highlights_and_nan_sliders_safely() {
    let w = 16_usize;
    let h = 16_usize;
    // Adjacent saturated HDR red and neutral HDR highlight — tests that chroma
    // NR + luma_contrast cannot explode via `n / (1 - n)` near 1.0.
    let mut pixels = vec![[3.9_f32, 3.9, 3.9]; w * h];
    for y in 0..h {
        for x in 0..(w / 2) {
            pixels[y * w + x] = [3.9, 0.2, 0.2];
        }
    }
    let recipe = crate::catalog::DevelopRecipe {
        detail: Some(crate::catalog::DetailRecipe {
            luminance_noise_reduction: 10.0,
            luminance_contrast: 100.0,
            color_noise_reduction: 100.0,
            sharpening: 50.0,
            sharpen_radius: f32::NAN,
            sharpen_detail: f32::NAN,
            edge_masking: f32::NAN,
            ..Default::default()
        }),
        ..Default::default()
    };
    apply_detail_controls(
        &mut pixels,
        w as u32,
        h as u32,
        &recipe,
        &AtomicBool::new(false),
    )
    .unwrap();
    for px in &pixels {
        for &c in px {
            assert!(
                c.is_finite() && (0.0..=12.0).contains(&c),
                "HDR pixel blew up or corrupted: {px:?}"
            );
        }
    }
    // Neutral HDR side must stay near 3.9 (not darkened 2 stops by NaN sharpening
    // or blown up to 900+ by color NR).
    let neutral = pixels[8 * w + 12];
    assert!(
        neutral[0] > 2.5 && neutral[0] < 6.0,
        "neutral HDR corrupted: {neutral:?}"
    );
}

#[test]
fn negative_contrast_is_strictly_monotonic_and_tapers_near_endpoints() {
    let settings = PhotographicSettings::default();
    let cancelled = AtomicBool::new(false);
    // Log-spaced ramp from deep shadow (0.002) through bright sky (4.0).
    let ramp: Vec<f32> = (0..64)
        .map(|i| 0.002 * 2.0_f32.powf(i as f32 * 11.0 / 63.0))
        .collect();
    let mut pixels: Vec<[f32; 3]> = ramp.iter().map(|&v| [v, v, v]).collect();
    let recipe = crate::catalog::DevelopRecipe {
        contrast: Some(-50.0),
        ..Default::default()
    };
    apply_recipe_scene_linear(&mut pixels, 8, 8, &settings, Some(&recipe), 0.0, &cancelled)
        .unwrap();
    for pair in pixels.windows(2) {
        assert!(
            pair[1][0] > pair[0][0],
            "negative contrast broke monotonicity: {} -> {}",
            pair[0][0],
            pair[1][0]
        );
    }
    // Near the bright highlight end, endpoint tapering keeps bright whites
    // significantly brighter than an untapered power curve around 0.135.
    let top_in = *ramp.last().unwrap();
    let top_out = pixels.last().unwrap()[0];
    let untapered = 0.135 * (top_in / 0.135).powf(2.0_f32.powf(-0.50 * 0.50));
    assert!(
        top_out > untapered * 1.15,
        "negative contrast did not taper highlight pull: out={top_out}, untapered={untapered}"
    );
}

#[test]
fn positive_whites_recovers_headroom_after_negative_highlights_and_contrast() {
    let settings = PhotographicSettings::default();
    let cancelled = AtomicBool::new(false);
    // High-key frame with overcast sky (~1.0 linear) and darker foreground (~0.10).
    let mut base = vec![[0.10, 0.10, 0.10]; 100];
    for px in base.iter_mut().skip(40) {
        *px = [1.0, 1.0, 1.0];
    }
    let mut hi_only = base.clone();
    let mut hi_and_whites = base.clone();
    let recipe_hi = crate::catalog::DevelopRecipe {
        contrast: Some(-20.0),
        highlights: Some(-60.0),
        ..Default::default()
    };
    let recipe_both = crate::catalog::DevelopRecipe {
        whites: Some(45.0),
        ..recipe_hi.clone()
    };
    apply_recipe_scene_linear(
        &mut hi_only,
        10,
        10,
        &settings,
        Some(&recipe_hi),
        0.0,
        &cancelled,
    )
    .unwrap();
    apply_recipe_scene_linear(
        &mut hi_and_whites,
        10,
        10,
        &settings,
        Some(&recipe_both),
        0.0,
        &cancelled,
    )
    .unwrap();
    // Positive Whites after negative Highlights + negative Contrast must lift
    // the sky substantially (~+0.7+ EV) while leaving foreground shadows near-unchanged.
    let sky_ratio = hi_and_whites[80][0] / hi_only[80][0];
    let fg_ratio = hi_and_whites[0][0] / hi_only[0][0];
    assert!(
        sky_ratio > 1.7,
        "Whites +45 failed to recover post-Highlights/Contrast sky headroom: ratio={sky_ratio}"
    );
    assert!(
        fg_ratio < 1.15,
        "Whites +45 lifted dark shadows too much: ratio={fg_ratio}"
    );
}

#[test]
fn omitted_raw_detail_applies_default_capture_sharpening_while_explicit_zero_disables_it() {
    let w = 16_usize;
    let h = 16_usize;
    let mut base = vec![[0.10_f32; 3]; w * h];
    for y in 0..h {
        for x in (w / 2)..w {
            base[y * w + x] = [0.25, 0.25, 0.25];
        }
    }
    let mut default_sharp = base.clone();
    let mut zero_sharp = base.clone();
    let default_recipe = crate::catalog::DevelopRecipe::default();
    let explicit_zero = crate::catalog::DevelopRecipe {
        detail: Some(crate::catalog::DetailRecipe {
            sharpening: 0.0,
            ..Default::default()
        }),
        ..Default::default()
    };
    apply_detail_controls(
        &mut default_sharp,
        w as u32,
        h as u32,
        &default_recipe,
        &AtomicBool::new(false),
    )
    .unwrap();
    apply_detail_controls(
        &mut zero_sharp,
        w as u32,
        h as u32,
        &explicit_zero,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        zero_sharp, base,
        "explicit Sharpness=0 must leave pixels untouched"
    );
    // Across the vertical step edge at x=7 -> x=8, default capture sharpening
    // increases local edge contrast slightly without distorting flat regions.
    let edge_before = base[8 * w + 8][0] - base[8 * w + 7][0];
    let edge_after = default_sharp[8 * w + 8][0] - default_sharp[8 * w + 7][0];
    assert!(
        edge_after > edge_before * 1.02,
        "default RAW capture sharpening did not crisp edge: before={edge_before}, after={edge_after}"
    );
    assert!(
        (default_sharp[8 * w + 1][0] - base[8 * w + 1][0]).abs() < 1e-5,
        "flat region away from edge shifted under default sharpening"
    );
}
