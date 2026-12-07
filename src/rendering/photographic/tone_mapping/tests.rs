use super::{ToneMapper, aces_fitted, map_rgb};
use test_r::test;

#[test]
fn tone_mapping_is_finite_and_bounded() {
    for value in [0.0, 0.18, 1.0, 10.0, f32::INFINITY] {
        let mapped = aces_fitted(value);
        assert!(mapped.is_finite() && (0.0..=1.0).contains(&mapped));
    }
}

#[test]
fn prophoto_map_rgb_preserves_neutral_grays_and_warm_yellow_hue() {
    // Neutral grays must match scalar `aces_fitted` bit-for-bit.
    for v in [0.0_f32, 0.05, 0.18, 0.5, 1.0, 3.0] {
        let scalar = aces_fitted(v);
        let mapped = map_rgb(ToneMapper::AcesFitted, [v, v, v]);
        assert_eq!(mapped, [scalar, scalar, scalar]);
    }

    // Bright warm gold [1.2, 0.85, 0.05]: per-channel ACES skews R/G toward 1.0
    // (greenish-lemon), whereas ProPhoto DNG hue-preserving keeps R/G warmer.
    let gold = [1.2_f32, 0.85, 0.05];
    let per_ch = [
        aces_fitted(gold[0]),
        aces_fitted(gold[1]),
        aces_fitted(gold[2]),
    ];
    let pro = map_rgb(ToneMapper::AcesFitted, gold);
    assert!(
        pro[0] / pro[1] > per_ch[0] / per_ch[1],
        "ProPhoto map_rgb should preserve warmer gold hue than per-channel ACES: pro={pro:?}, per_ch={per_ch:?}"
    );

    // Non-finite, negative, and huge finite inputs stay finite in [0, 1] without
    // turning NaN into white or overflowing large finite values into NaN/black.
    assert_eq!(
        map_rgb(ToneMapper::AcesFitted, [f32::NAN, 0.0, 0.0]),
        [0.0, 0.0, 0.0]
    );
    assert_eq!(
        map_rgb(ToneMapper::AcesFitted, [f32::MAX, f32::MAX, f32::MAX]),
        [1.0, 1.0, 1.0]
    );
    let huge = map_rgb(ToneMapper::AcesFitted, [1e20, 0.0, 0.0]);
    assert!(
        huge[0] > 0.99
            && huge
                .iter()
                .all(|c| c.is_finite() && (0.0..=1.0).contains(c)),
        "huge finite input overflowed: {huge:?}"
    );
    for rgb in [
        [-1.0, -0.5, 0.0],
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
        [100.0, 0.0, 0.0],
    ] {
        let out = map_rgb(ToneMapper::AcesFitted, rgb);
        assert!(out.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)));
    }
}
