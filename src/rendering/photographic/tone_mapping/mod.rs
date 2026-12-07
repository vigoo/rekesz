use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum ToneMapper {
    #[default]
    AcesFitted,
}

fn map(tone_mapper: ToneMapper, value: f32) -> f32 {
    match tone_mapper {
        ToneMapper::AcesFitted => aces_fitted(value),
    }
}

/// Linear sRGB (Rec.709) to D65-adapted ProPhoto RGB (ROMM primaries).
/// Every entry is strictly non-negative and every row sums to 1.0, so
/// non-negative linear sRGB stays non-negative and neutral grays map identically.
const SRGB_TO_PROPHOTO_D65: [[f32; 3]; 3] = [
    [0.516_305_8, 0.302_046_5, 0.181_647_7],
    [0.095_290_6, 0.874_992_4, 0.029_717_1],
    [0.017_756_6, 0.109_468, 0.872_775_5],
];

/// Exact inverse of `SRGB_TO_PROPHOTO_D65`.
const PROPHOTO_D65_TO_SRGB: [[f32; 3]; 3] = [
    [2.073_566_6, -0.664_632_4, -0.408_934_1],
    [-0.225_348, 1.219_986_2, 0.005_361_6],
    [-0.013_922_3, -0.139_495, 1.153_417_3],
];

#[inline]
fn mul_mat3(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Hue-preserving RGB filmic tone mapping evaluated in wide-gamut ProPhoto RGB
/// (Lightroom Classic / Adobe DNG SDK `ProfileToneCurve` working space).
///
/// Evaluating DNG `min/mid/max` hue-preserving tone mapping in wide-gamut
/// ProPhoto RGB avoids both narrow-gamut sRGB per-channel skew (which shifts
/// warm yellows/golds toward pale greenish-lemon and blue skies toward cyan)
/// and narrow-gamut sRGB `min/mid/max` over-darkening, while staying
/// bit-identical to `map(tone_mapper, x)` on neutral grays.
pub(super) fn map_rgb(tone_mapper: ToneMapper, rgb: [f32; 3]) -> [f32; 3] {
    let clean = rgb.map(|c| {
        if c.is_nan() || c <= 0.0 {
            0.0
        } else if !c.is_finite() || c > 1e6 {
            1e6
        } else {
            c
        }
    });
    if (clean[0] - clean[1]).abs() <= 1e-7 && (clean[1] - clean[2]).abs() <= 1e-7 {
        let mapped = map(tone_mapper, clean[0]);
        return [mapped, mapped, mapped];
    }

    let pro = mul_mat3(&SRGB_TO_PROPHOTO_D65, clean);
    let mut order = [0_usize, 1, 2];
    if pro[order[0]] > pro[order[1]] {
        order.swap(0, 1);
    }
    if pro[order[1]] > pro[order[2]] {
        order.swap(1, 2);
    }
    if pro[order[0]] > pro[order[1]] {
        order.swap(0, 1);
    }
    let min_v = pro[order[0]];
    let mid_v = pro[order[1]];
    let max_v = pro[order[2]];
    let min_out = map(tone_mapper, min_v);
    let max_out = map(tone_mapper, max_v);
    let mid_out = if max_v - min_v > 1e-7 {
        min_out + (max_out - min_out) * ((mid_v - min_v) / (max_v - min_v))
    } else {
        min_out
    };
    let mut pro_out = [0.0_f32; 3];
    pro_out[order[0]] = min_out;
    pro_out[order[1]] = mid_out.clamp(0.0, 1.0);
    pro_out[order[2]] = max_out;

    let srgb = mul_mat3(&PROPHOTO_D65_TO_SRGB, pro_out);
    [
        srgb[0].clamp(0.0, 1.0),
        srgb[1].clamp(0.0, 1.0),
        srgb[2].clamp(0.0, 1.0),
    ]
}

fn aces_fitted(value: f32) -> f32 {
    if value.is_nan() || value <= 0.0 {
        return 0.0;
    }
    if !value.is_finite() || value >= 1e6 {
        return 1.0;
    }
    ((value * (2.51 * value + 0.03)) / (value * (2.43 * value + 0.59) + 0.14)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests;
