use std::sync::atomic::AtomicBool;

use rawler::{
    RawImage, imgop::xyz::Illuminant, pixarray::PixU16, rawimage::RawPhotometricInterpretation,
};
use test_r::test;

use super::{
    IDENTITY_CAM2RGB, build_cam2rgb, calibrate_3ch, calibrate_4ch, effective_wb, map_unclamped_3ch,
};

#[test]
fn effective_wb_rejects_invalid_channels_and_fills_4ch_nan_slot() {
    assert_eq!(effective_wb([f32::NAN, 1.0, 1.5, 1.0], 3), [1.0; 4]);
    assert_eq!(effective_wb([2.0, f32::INFINITY, 1.5, 1.0], 3), [1.0; 4]);
    assert_eq!(effective_wb([2.0, 0.0, 1.5, 1.0], 3), [1.0; 4]);
    assert_eq!(effective_wb([2.0, -1.0, 1.5, 1.0], 3), [1.0; 4]);
    assert_eq!(
        effective_wb([2.2, 1.0, 1.6, f32::NAN], 3),
        [2.2, 1.0, 1.6, 1.0]
    );
    assert_eq!(
        effective_wb([2.2, 1.1, 1.6, f32::NAN], 4),
        [2.2, 1.1, 1.6, 1.1]
    );
    assert_eq!(effective_wb([2.2, 1.1, 1.6, 1.2], 4), [2.2, 1.1, 1.6, 1.2]);
}

#[test]
fn build_cam2rgb_handles_tungsten_and_malformed_matrices_without_panic() {
    let mut raw = RawImage::new(
        rawler::decoders::Camera::new(),
        PixU16::new(2, 2),
        1,
        [1.0; 4],
        RawPhotometricInterpretation::BlackIsZero,
        Some(rawler::rawimage::BlackLevel::new(&[0_u16], 1, 1, 1)),
        Some(rawler::rawimage::WhiteLevel::new(vec![16_383])),
        false,
    );
    raw.color_matrix.clear();
    raw.color_matrix.insert(
        Illuminant::Tungsten,
        vec![
            0.8693, -0.3745, -0.0467, -0.5349, 1.2601, 0.3098, -0.0367, 0.0752, 0.7041,
        ],
    );
    let mat = build_cam2rgb(&raw);
    assert!(mat.iter().flatten().all(|v| v.is_finite()));

    // Truncated or singular matrices must fall back to identity instead of NaN.
    raw.color_matrix.clear();
    raw.color_matrix
        .insert(Illuminant::D65, vec![1.0, 0.0, 0.0]);
    assert_eq!(build_cam2rgb(&raw), IDENTITY_CAM2RGB);

    raw.color_matrix.clear();
    raw.color_matrix.insert(Illuminant::D65, vec![0.0; 9]);
    assert_eq!(build_cam2rgb(&raw), IDENTITY_CAM2RGB);
}

#[test]
fn map_unclamped_3ch_preserves_unclipped_sunset_halo_and_reconstructs_clipped_sun_core() {
    let wb = [2.5, 1.0, 1.5, 1.0];
    // Unclipped orange sunset halo: red channel after WB > 1.0 (0.85 * 2.5 = 2.125),
    // but raw sensor red is 0.85 < 0.92 and blue is tiny. Must stay orange, not white!
    let halo = map_unclamped_3ch([0.85, 0.40, 0.05], wb, IDENTITY_CAM2RGB, true);
    assert!(
        halo[0] > 2.0,
        "HDR red headroom must remain unclamped: {halo:?}"
    );
    assert!(halo[2] < 0.15, "blue must not jump toward white: {halo:?}");

    // Clipped sun core: all 3 raw channels saturated at 1.0 -> reconstructed neutral white.
    let core = map_unclamped_3ch([1.0, 1.0, 1.0], wb, IDENTITY_CAM2RGB, true);
    assert!(
        (core[0] - core[1]).abs() < 1e-4 && (core[1] - core[2]).abs() < 1e-4,
        "{core:?}"
    );

    // Float/HDR RAW with reconstruct_highlights=false must preserve chromaticity above 1.0.
    let hdr = map_unclamped_3ch([2.0, 1.2, 1.1], [1.0; 4], IDENTITY_CAM2RGB, false);
    assert!(
        (hdr[0] - 2.0).abs() < 1e-5 && (hdr[1] - 1.2).abs() < 1e-5 && (hdr[2] - 1.1).abs() < 1e-5
    );
}

#[test]
fn calibrate_3ch_and_4ch_sanitize_non_finite_samples_and_4ch_wb() {
    let cancelled = AtomicBool::new(false);
    let out3 = calibrate_3ch(
        &[[f32::NAN, f32::INFINITY, -0.5]],
        [1.0; 4],
        IDENTITY_CAM2RGB,
        true,
        &cancelled,
    )
    .unwrap();
    assert_eq!(out3, vec![[0.0, 0.0, 0.0]]);

    let wb4 = effective_wb([2.0, 1.0, 1.5, f32::NAN], 4);
    let out4 = calibrate_4ch(
        &[[0.25, 0.5, 0.2, 0.5]],
        wb4,
        IDENTITY_CAM2RGB,
        true,
        &cancelled,
    )
    .unwrap();
    assert!((out4[0][0] - 0.5).abs() < 1e-5);
    assert!((out4[0][1] - 0.5).abs() < 1e-5);
    assert!((out4[0][2] - 0.3).abs() < 1e-5);
}
