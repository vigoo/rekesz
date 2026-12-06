use super::{
    coefficients, interpolate_matrices_by_inv_temp, planckian_locus_xy_kang2002, tinted_white_point,
};
use test_r::test;

#[test]
fn coefficients_use_neutral_for_absolute_and_as_shot_for_incremental() {
    let as_shot = [2.0, 1.0, 1.5, 1.0];
    let neutral = [1.2, 1.0, 0.8, 1.0];
    let absolute = crate::catalog::DevelopRecipe {
        white_balance: Some(crate::catalog::WhiteBalance {
            temperature: 6_500.0,
            tint: 0.0,
        }),
        ..crate::catalog::DevelopRecipe::default()
    };
    assert_eq!(coefficients(as_shot, neutral, &absolute), neutral);
    let incremental = crate::catalog::DevelopRecipe {
        white_balance_increment: Some(crate::catalog::WhiteBalanceIncrement {
            temperature: 0.0,
            tint: 0.0,
        }),
        ..crate::catalog::DevelopRecipe::default()
    };
    assert_eq!(coefficients(as_shot, neutral, &incremental), as_shot);
}

#[test]
fn kang2002_planckian_locus_approximates_d65() {
    let (x, y) = planckian_locus_xy_kang2002(6_500.0);
    assert!((x - 0.3135).abs() < 0.002);
    assert!((y - 0.3237).abs() < 0.002);
}

#[test]
fn positive_tint_moves_illuminant_toward_green_and_matches_d65_at_plus_ten() {
    let neutral = tinted_white_point(6_504.0, 0.0);
    let plus_ten = tinted_white_point(6_504.0, 10.0);
    let minus_ten = tinted_white_point(6_504.0, -10.0);
    // Positive Lightroom Tint shifts the illuminant greener (+y), so white
    // balancing removes green and shifts the rendered output toward magenta.
    assert!(plus_ten.1 > neutral.1, "{plus_ten:?} vs {neutral:?}");
    assert!(minus_ten.1 < neutral.1, "{minus_ten:?} vs {neutral:?}");
    // In Adobe DNG / Lightroom, CIE D65 (0.3127, 0.3290) sits near 6504K, Tint +10.
    assert!((plus_ten.0 - 0.3127).abs() < 0.003, "{plus_ten:?}");
    assert!((plus_ten.1 - 0.3290).abs() < 0.003, "{plus_ten:?}");
}

#[test]
fn color_matrix_interpolates_smoothly_in_inverse_temperature() {
    let m_a = [1.0_f32; 9];
    let m_d65 = [0.0_f32; 9];
    let entries = [
        (2_856.0_f32, m_a.as_slice()),
        (6_504.0_f32, m_d65.as_slice()),
    ];

    assert_eq!(
        interpolate_matrices_by_inv_temp(&entries, 2_000.0).unwrap(),
        m_a
    );
    assert_eq!(
        interpolate_matrices_by_inv_temp(&entries, 8_000.0).unwrap(),
        m_d65
    );

    // Harmonic mean of 2856 and 6504 gives exact 0.5 weight in 1/T space.
    let t_mid = 2.0 / (1.0 / 2_856.0 + 1.0 / 6_504.0);
    let mid = interpolate_matrices_by_inv_temp(&entries, t_mid).unwrap();
    assert!((mid[0] - 0.5).abs() < 1e-4, "expected 0.5, got {}", mid[0]);
}

#[test]
fn incremental_wb_keeps_four_channel_green_planes_matched() {
    let as_shot = [2.0, 1.0, 1.5, 1.0];
    let neutral = [1.0, 1.0, 1.0, 1.0];
    let recipe = crate::catalog::DevelopRecipe {
        white_balance_increment: Some(crate::catalog::WhiteBalanceIncrement {
            temperature: 25.0,
            tint: -40.0,
        }),
        ..crate::catalog::DevelopRecipe::default()
    };
    let result = coefficients(as_shot, neutral, &recipe);
    assert!((result[1] - result[3]).abs() < 1e-6, "{result:?}");
}
