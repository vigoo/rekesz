use std::{
    fs::File,
    io::BufWriter,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use super::{
    combine_dng_baseline_exposure, decode_raw, raw_allocation_within_budget, raw_decode_admitted,
    read_raw_source,
};
use crate::rendering::photographic::{PhotographicSettings, render_raw};
use test_r::test;

#[test]
fn synthetic_oriented_dng_decodes_through_the_real_raw_path() {
    use image::GenericImageView as _;
    use rawler::{
        dng::{DNG_VERSION_V1_4, DngCompression, writer::DngWriter},
        tags::TiffCommonTag,
    };

    let source = image::load_from_memory(include_bytes!(
        "../../../../assets/face/fixtures/synthetic-person-a-frontal.png"
    ))
    .unwrap()
    .resize_exact(256, 192, image::imageops::FilterType::Triangle)
    .to_rgb8();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic-face.dng");
    let mut dng = DngWriter::new(
        BufWriter::new(File::create(&path).unwrap()),
        DNG_VERSION_V1_4,
    )
    .unwrap();
    dng.root_ifd_mut()
        .add_tag(TiffCommonTag::Orientation, 6_u16);
    let mut raw = dng.subframe(0);
    raw.rgb_image_u8(
        source.as_raw(),
        source.width() as usize,
        source.height() as usize,
        DngCompression::Uncompressed,
        1,
    )
    .unwrap();
    raw.finalize().unwrap();
    dng.close().unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let preloaded = read_raw_source(&path, 16 * 1024 * 1024, &cancel).unwrap();
    let decoded = decode_raw(&path, Some(preloaded), &cancel, None).unwrap();
    let cancelled = AtomicBool::new(true);
    assert!(read_raw_source(&path, 16 * 1024 * 1024, &cancelled).is_err());
    assert_eq!((decoded.raw().width, decoded.raw().height), (256, 192));
    assert_eq!(decoded.orientation().map(|value| value.to_exif()), Some(6));
    let (rendered, _) = render_raw(
        &decoded,
        &PhotographicSettings::default(),
        None,
        false,
        &Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(rendered.dimensions(), (192, 256));
}

#[test]
fn synthetic_dng_parses_baseline_exposure_gain_table_and_profile_tone_curve() {
    use rawler::{
        dng::{DNG_VERSION_V1_4, DngCompression, writer::DngWriter},
        formats::tiff::{SRational, Value},
        tags::DngTag,
    };

    assert_eq!(combine_dng_baseline_exposure(2.5, -0.5), Some(2.0));
    assert_eq!(combine_dng_baseline_exposure(10.0, 0.0), Some(6.0));
    assert_eq!(combine_dng_baseline_exposure(-9.0, 0.0), Some(-6.0));
    assert_eq!(combine_dng_baseline_exposure(f32::NAN, 0.0), None);

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic-dng16.dng");
    let mut dng = DngWriter::new(
        BufWriter::new(File::create(&path).unwrap()),
        DNG_VERSION_V1_4,
    )
    .unwrap();
    dng.root_ifd_mut()
        .add_tag(DngTag::BaselineExposure, SRational::new(200, 100));
    dng.root_ifd_mut()
        .add_tag(DngTag::BaselineExposureOffset, SRational::new(-50, 100));
    dng.root_ifd_mut().add_tag(
        DngTag::ProfileToneCurve,
        Value::Float(vec![0.0, 0.0, 0.5, 0.4, 1.0, 1.0]),
    );
    let mut gain_bytes = Vec::with_capacity(64 + 8);
    gain_bytes.extend_from_slice(&1_u32.to_be_bytes());
    gain_bytes.extend_from_slice(&1_u32.to_be_bytes());
    gain_bytes.extend_from_slice(&0.0_f64.to_be_bytes());
    gain_bytes.extend_from_slice(&0.0_f64.to_be_bytes());
    gain_bytes.extend_from_slice(&0.0_f64.to_be_bytes());
    gain_bytes.extend_from_slice(&0.0_f64.to_be_bytes());
    gain_bytes.extend_from_slice(&2_u32.to_be_bytes());
    for w in [0.2126_f32, 0.7152, 0.0722, 0.0, 0.0] {
        gain_bytes.extend_from_slice(&w.to_be_bytes());
    }
    for g in [1.0_f32, 0.5] {
        gain_bytes.extend_from_slice(&g.to_be_bytes());
    }
    dng.root_ifd_mut()
        .add_tag(DngTag::ProfileGainTableMap, Value::Undefined(gain_bytes));
    dng.root_ifd_mut()
        .add_tag(DngTag::CalibrationIlluminant1, 21_u16);
    dng.root_ifd_mut().add_tag(
        DngTag::ColorMatrix1,
        Value::SRational(vec![
            SRational::new(900, 1000),
            SRational::new(-300, 1000),
            SRational::new(-100, 1000),
            SRational::new(-400, 1000),
            SRational::new(1300, 1000),
            SRational::new(100, 1000),
            SRational::new(-100, 1000),
            SRational::new(200, 1000),
            SRational::new(500, 1000),
        ]),
    );
    dng.root_ifd_mut().add_tag(
        DngTag::AnalogBalance,
        Value::Rational(vec![
            rawler::formats::tiff::Rational::new(220, 100),
            rawler::formats::tiff::Rational::new(100, 100),
            rawler::formats::tiff::Rational::new(180, 100),
        ]),
    );
    dng.root_ifd_mut().add_tag(
        DngTag::AsShotNeutral,
        Value::Rational(vec![
            rawler::formats::tiff::Rational::new(1, 1),
            rawler::formats::tiff::Rational::new(1, 1),
            rawler::formats::tiff::Rational::new(1, 1),
        ]),
    );

    let pixels = vec![64_u8; 32 * 32 * 3];
    let mut raw = dng.subframe(0);
    raw.rgb_image_u8(&pixels, 32, 32, DngCompression::Uncompressed, 1)
        .unwrap();
    raw.finalize().unwrap();
    dng.close().unwrap();

    let decoded = decode_raw(&path, None, &Arc::new(AtomicBool::new(false)), None).unwrap();
    assert!((decoded.dng().baseline_exposure().unwrap() - 1.5).abs() < 1e-5);
    assert!(decoded.dng().gain_table_map().is_some());
    assert!(decoded.dng().profile_tone_curve().is_some());
    let cm = decoded
        .raw()
        .color_matrix
        .get(&rawler::imgop::xyz::Illuminant::D65)
        .expect("D65 ColorMatrix1 should be present");
    assert!(
        (cm[0] - 0.9 * 2.2).abs() < 1e-4,
        "row 0 not AB-scaled: {cm:?}"
    );
    assert!(
        (cm[4] - 1.3 * 1.0).abs() < 1e-4,
        "row 1 not AB-scaled: {cm:?}"
    );
    assert!(
        (cm[8] - 0.5 * 1.8).abs() < 1e-4,
        "row 2 not AB-scaled: {cm:?}"
    );
    assert!((decoded.raw().wb_coeffs[0] - 1.0).abs() < 1e-4);
    assert!((decoded.raw().wb_coeffs[1] - 1.0).abs() < 1e-4);
    assert!((decoded.raw().wb_coeffs[2] - 1.0).abs() < 1e-4);

    let (_, meta) = render_raw(
        &decoded,
        &PhotographicSettings::default(),
        None,
        false,
        &Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    // Unedited DNG with ProfileGainTableMap reports the applied 1.5 EV baseline
    // without stacking aesthetic auto-exposure on top.
    assert_eq!(meta.automatic_exposure_stops, 0.0);
    assert!((meta.total_exposure_stops - 1.5).abs() < 1e-5, "{meta:?}");
}

#[test]
fn raw_probe_rejects_oversized_and_overflowing_allocations() {
    assert!(raw_allocation_within_budget(
        3_000,
        2_000,
        1,
        768 * 1024 * 1024
    ));
    // Modern 24 MP and 36 MP Bayer RAWs fit inside the default 768 MiB analysis budget.
    assert!(raw_allocation_within_budget(
        6_000,
        4_000,
        1,
        768 * 1024 * 1024
    ));
    assert!(raw_allocation_within_budget(
        7_360,
        4_912,
        1,
        768 * 1024 * 1024
    ));
    assert!(!raw_allocation_within_budget(
        50_000,
        50_000,
        1,
        768 * 1024 * 1024
    ));
    assert!(!raw_allocation_within_budget(usize::MAX, 2, 4, usize::MAX));
    assert!(!raw_decode_admitted(
        8_000,
        6_000,
        1,
        Some(64 * 1024 * 1024)
    ));
    assert!(raw_decode_admitted(8_000, 6_000, 1, None));
}

#[test]
#[ignore = "manual investigation using external RAW samples"]
fn report_reference_raw_exposure_and_white_balance() {
    // Manual investigation: point these at local RAW samples when running.
    let samples = [
        "/mnt/reference-pictures/manual/2020/DSC_0546.NEF",
        "/mnt/reference-pictures/manual/2026/IMG_0997.CR3",
        "/mnt/reference-pictures/manual/2026/IMG_1056.CR3",
    ];
    let cancelled = Arc::new(AtomicBool::new(false));
    for path in samples {
        let decoded = decode_raw(Path::new(path), None, &cancelled, None).unwrap();
        let (_, metadata) = render_raw(
            &decoded,
            &PhotographicSettings::default(),
            None,
            false,
            &cancelled,
        )
        .unwrap();
        eprintln!(
            "{path}: as_shot={:?} neutral={:?} auto_stops={}",
            decoded.raw().wb_coeffs,
            decoded.raw().neutralwb(),
            metadata.automatic_exposure_stops
        );
    }
}
