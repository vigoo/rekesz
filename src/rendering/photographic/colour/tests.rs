use std::sync::atomic::AtomicBool;

use super::{ColourToneOptions, render_linear_rgb, render_linear_rgb_with_exposure};
use crate::rendering::photographic::PhotographicSettings;
use test_r::test;

#[test]
fn photographic_transform_observes_cancellation() {
    let pixels = vec![[0.18; 3]; 10_000];
    assert!(
        render_linear_rgb(
            100,
            100,
            pixels,
            &PhotographicSettings::default(),
            &AtomicBool::new(true),
        )
        .is_err()
    );
}

#[test]
fn developed_recipe_uses_identity_exposure_instead_of_rendering_black() {
    use crate::rendering::photographic::scene_linear::apply_recipe_scene_linear;

    let settings = PhotographicSettings::default();
    let recipe = crate::catalog::DevelopRecipe {
        exposure_ev: Some(0.5),
        ..crate::catalog::DevelopRecipe::default()
    };
    let mut pixels = vec![[0.18; 3]; 4];
    let automatic = apply_recipe_scene_linear(
        &mut pixels,
        2,
        2,
        &settings,
        Some(&recipe),
        1.25,
        &AtomicBool::new(false),
    )
    .unwrap();
    let (rendered, automatic_stops) = render_linear_rgb_with_exposure(
        2,
        2,
        pixels,
        &settings,
        automatic,
        ColourToneOptions::default(),
        &AtomicBool::new(false),
    )
    .unwrap();

    assert_eq!(automatic_stops, 0.0);
    assert!(
        rendered
            .pixels()
            .all(|pixel| pixel.0[..3].iter().all(|value| *value > 0))
    );
}

#[test]
fn parallel_render_linear_rgb_matches_exact_srgb_and_observes_cancellation() {
    use crate::rendering::photographic::tone_mapping;

    let width = 200_u32;
    let height = 100_u32; // 20_000 pixels >= PARALLEL_PIXEL_THRESHOLD (16_384)
    let pixels: Vec<[f32; 3]> = (0..(width * height) as usize)
        .map(|i| {
            let t = i as f32 / (width * height) as f32;
            [t * 1.5, (1.0 - t) * 0.8, (t * 3.0).fract()]
        })
        .collect();
    let settings = PhotographicSettings::default();
    let cancelled = AtomicBool::new(false);
    let (rendered, _) = render_linear_rgb_with_exposure(
        width,
        height,
        pixels.clone(),
        &settings,
        1.0,
        ColourToneOptions::default(),
        &cancelled,
    )
    .unwrap();

    let exposure = 2.0_f32.powf(settings.exposure_compensation_stops);
    let raw = rendered.as_raw();
    for (idx, px) in pixels.iter().enumerate() {
        let exposed = [
            (px[0].max(0.0) * exposure).max(0.0),
            (px[1].max(0.0) * exposure).max(0.0),
            (px[2].max(0.0) * exposure).max(0.0),
        ];
        let mapped_rgb = tone_mapping::map_rgb(settings.tone_mapper, exposed);
        for c in 0..3 {
            let mapped = mapped_rgb[c].clamp(0.0, 1.0);
            let srgb = if mapped <= 0.003_130_8 {
                mapped * 12.92
            } else {
                1.055 * mapped.powf(1.0 / 2.4) - 0.055
            };
            let expected = (srgb * 255.0).round() as u8;
            assert_eq!(
                raw[idx * 3 + c],
                expected,
                "pixel {idx} channel {c} mismatch"
            );
        }
    }

    assert!(
        render_linear_rgb_with_exposure(
            width,
            height,
            pixels,
            &settings,
            1.0,
            ColourToneOptions::default(),
            &AtomicBool::new(true),
        )
        .is_err()
    );
}

#[test]
fn dng_profile_tone_curve_replaces_aces_and_preserves_hue() {
    use crate::rendering::decoded::DngToneCurve;

    // Curve that maps linear 0.25 -> 0.15 (darker than aces_fitted(0.25) ~= 0.376).
    let curve = DngToneCurve::from_flat_pairs(&[0.0, 0.0, 0.25, 0.15, 1.0, 1.0]).unwrap();
    let pixels = vec![[0.25, 0.25, 0.25], [0.5, 0.25, 0.1]];
    let settings = PhotographicSettings::default();
    let cancelled = AtomicBool::new(false);
    let (with_curve, _) = render_linear_rgb_with_exposure(
        2,
        1,
        pixels.clone(),
        &settings,
        1.0,
        ColourToneOptions {
            dng_profile_tone_curve: Some(&curve),
            parametric_curve: None,
        },
        &cancelled,
    )
    .unwrap();
    let (with_aces, _) = render_linear_rgb_with_exposure(
        2,
        1,
        pixels,
        &settings,
        1.0,
        ColourToneOptions::default(),
        &cancelled,
    )
    .unwrap();

    // Neutral gray is noticeably darker under the DNG profile curve than ACES.
    assert!(with_curve.get_pixel(0, 0)[0] < with_aces.get_pixel(0, 0)[0]);
    // Warm pixel preserves channel ordering R > G > B.
    let warm = with_curve.get_pixel(1, 0);
    assert!(warm[0] > warm[1] && warm[1] > warm[2], "{warm:?}");
}

#[test]
fn display_linear_parametric_curve_adjusts_highlights_and_shadows_monotonically() {
    let settings = PhotographicSettings::default();
    let cancelled = AtomicBool::new(false);
    // Ascending scene-linear ramp spanning deep shadows through HDR highlights (> 1.0).
    let ramp: Vec<[f32; 3]> = (0..64)
        .map(|i| {
            let v = (i as f32 / 63.0).powi(2) * 3.0;
            [v, v, v]
        })
        .collect();
    let (base, _) = render_linear_rgb_with_exposure(
        64,
        1,
        ramp.clone(),
        &settings,
        1.0,
        ColourToneOptions::default(),
        &cancelled,
    )
    .unwrap();
    let (lifted_hi, _) = render_linear_rgb_with_exposure(
        64,
        1,
        ramp.clone(),
        &settings,
        1.0,
        ColourToneOptions {
            dng_profile_tone_curve: None,
            parametric_curve: Some([80.0, 0.0, 0.0, -60.0]),
        },
        &cancelled,
    )
    .unwrap();

    // Output must remain non-decreasing across the entire ramp even under
    // opposing highlight/shadow controls.
    for x in 1..64 {
        assert!(
            lifted_hi.get_pixel(x, 0)[0] >= lifted_hi.get_pixel(x - 1, 0)[0],
            "non-monotonic at x={x}: {} < {}",
            lifted_hi.get_pixel(x, 0)[0],
            lifted_hi.get_pixel(x - 1, 0)[0]
        );
    }
    // Positive ParametricHighlights must lift bright pixels (even scene-linear > 1.0).
    assert!(lifted_hi.get_pixel(50, 0)[0] > base.get_pixel(50, 0)[0]);
    // Negative ParametricShadows must darken shadow pixels.
    assert!(lifted_hi.get_pixel(10, 0)[0] < base.get_pixel(10, 0)[0]);

    // Non-finite controls fall back safely without NaN corruption.
    let (nan_safe, _) = render_linear_rgb_with_exposure(
        64,
        1,
        ramp,
        &settings,
        1.0,
        ColourToneOptions {
            dng_profile_tone_curve: None,
            parametric_curve: Some([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0]),
        },
        &cancelled,
    )
    .unwrap();
    assert_eq!(nan_safe, base);
}
