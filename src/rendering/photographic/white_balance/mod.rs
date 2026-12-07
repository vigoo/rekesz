use crate::catalog::{DevelopRecipe, WhiteBalance};

pub(super) fn normalized_coefficients(raw: &rawler::RawImage, recipe: &DevelopRecipe) -> [f32; 4] {
    if let Some(white_balance) = recipe.white_balance {
        absolute_coefficients(raw, white_balance)
    } else {
        coefficients(raw.wb_coeffs, raw.neutralwb(), recipe)
    }
}

fn coefficients(as_shot: [f32; 4], neutral: [f32; 4], recipe: &DevelopRecipe) -> [f32; 4] {
    let mut coefficients = if recipe.white_balance.is_some() {
        // Absolute Lightroom WB values describe a chromaticity, not generic
        // output-RGB gains. The caller replaces this result on the RawImage,
        // so the camera matrix is required to translate that chromaticity into
        // sensor-space multipliers. `neutral` is retained as a safe fallback
        // for invalid or unavailable camera calibration data.
        neutral
    } else {
        as_shot
    };
    if let Some(increment) = recipe.white_balance_increment {
        let temperature = (increment.temperature / 100.0).clamp(-1.0, 1.0);
        let tint = (increment.tint / 100.0).clamp(-1.0, 1.0);
        coefficients[0] *= 1.0 + temperature * 0.15 + tint * 0.05;
        coefficients[1] *= 1.0 - tint * 0.08;
        coefficients[2] *= 1.0 - temperature * 0.15 + tint * 0.05;
        if coefficients[3].is_finite() {
            coefficients[3] *= 1.0 - tint * 0.08;
        }
    }
    coefficients
}

pub(super) fn absolute_coefficients(
    raw: &rawler::RawImage,
    white_balance: WhiteBalance,
) -> [f32; 4] {
    let (x, y) = tinted_white_point(white_balance.temperature, white_balance.tint);
    if !x.is_finite() || !y.is_finite() || y <= 1e-4 {
        return raw.wb_coeffs;
    }
    let xyz = [x / y, 1.0, (1.0 - x - y) / y];
    let matrix = interpolated_color_matrix(raw, white_balance.temperature);
    let mut coefficients = [f32::NAN; 4];
    let components = matrix.as_ref().map_or(0, |matrix| matrix.len() / 3);
    let mut any_positive = false;
    for channel in 0..components.min(4) {
        let row = matrix
            .as_ref()
            .map(|matrix| &matrix[channel * 3..channel * 3 + 3])
            .expect("a selected matrix has this row");
        let response = row[0] * xyz[0] + row[1] * xyz[1] + row[2] * xyz[2];
        if !response.is_finite() {
            return raw.wb_coeffs;
        }
        if response > 0.0 {
            any_positive = true;
        }
        // Per Adobe DNG SDK `XYtoCameraNeutral`, clamp extreme out-of-cone
        // illuminant responses (e.g. 46,000 K + Tint -120) to a positive floor
        // rather than discarding the custom WB and reverting to As Shot.
        coefficients[channel] = response.max(0.05).recip();
    }
    if !any_positive {
        return raw.wb_coeffs;
    }
    let count = components.min(4);
    let min_coeff = coefficients[..count]
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    if !min_coeff.is_finite() || min_coeff <= 0.0 {
        return raw.wb_coeffs;
    }
    // Normalize so the smallest channel gain is 1.0 (DNG Spec §6
    // `max(CameraNeutral) = 1.0`). For daylight WB this matches green = 1.0,
    // while at extreme temperatures/tints it prevents shrinking channels below
    // 1.0 and dropping overall exposure.
    for coefficient in &mut coefficients[..count] {
        *coefficient /= min_coeff;
    }
    coefficients
}

/// Interpolates camera `ColorMatrix` entries in inverse temperature (`1 / T`)
/// per DNG Specification §6 ("Mapping Camera Color Space to CIE XYZ Space").
pub(super) fn interpolated_color_matrix(
    raw: &rawler::RawImage,
    temperature: f32,
) -> Option<Vec<f32>> {
    use rawler::imgop::xyz::Illuminant;
    let temperature_for = |illuminant| match illuminant {
        Illuminant::A | Illuminant::Tungsten | Illuminant::IsoStudioTungsten => 2_856.0_f32,
        Illuminant::D50 => 5_003.0,
        Illuminant::D55 => 5_503.0,
        Illuminant::D65 | Illuminant::Daylight | Illuminant::Flash => 6_504.0,
        Illuminant::D75 => 7_504.0,
        _ => 6_000.0,
    };
    let mut entries: Vec<(f32, &[f32])> = raw
        .color_matrix
        .iter()
        .filter(|(_, matrix)| matches!(matrix.len(), 9 | 12))
        .map(|(illuminant, matrix)| (temperature_for(*illuminant), matrix.as_slice()))
        .collect();
    if entries.is_empty() {
        return None;
    }
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    interpolate_matrices_by_inv_temp(&entries, temperature)
}

fn interpolate_matrices_by_inv_temp(
    entries: &[(f32, &[f32])],
    temperature: f32,
) -> Option<Vec<f32>> {
    if !temperature.is_finite() {
        return None;
    }
    let first = entries.first()?;
    let last = entries.last()?;
    let clamped = temperature.clamp(1_667.0, 50_000.0);
    if entries.len() == 1 || clamped <= first.0 {
        return Some(first.1.to_vec());
    }
    if clamped >= last.0 {
        return Some(last.1.to_vec());
    }
    for window in entries.windows(2) {
        let (t_low, m_low) = window[0];
        let (t_high, m_high) = window[1];
        if clamped >= t_low && clamped <= t_high {
            if m_low.len() != m_high.len() || (t_high - t_low).abs() < 1e-3 {
                return if (clamped - t_low).abs() <= (t_high - clamped).abs() {
                    Some(m_low.to_vec())
                } else {
                    Some(m_high.to_vec())
                };
            }
            let inv_t = clamped.recip();
            let inv_low = t_low.recip();
            let inv_high = t_high.recip();
            let weight_low = ((inv_t - inv_high) / (inv_low - inv_high)).clamp(0.0, 1.0);
            let weight_high = 1.0 - weight_low;
            return Some(
                m_low
                    .iter()
                    .zip(m_high.iter())
                    .map(|(a, b)| a * weight_low + b * weight_high)
                    .collect(),
            );
        }
    }
    Some(last.1.to_vec())
}

/// Computes the CIE 1931 `(x, y)` illuminant chromaticity for an Adobe
/// Temperature/Tint pair, following Adobe DNG SDK `dng_temperature`:
/// `Tint = 0` lies on the Planckian locus and `Δuv = Tint / 3000` perpendicular
/// to the locus in CIE 1960 UCS `(u, v)`.
///
/// Positive `Tint` moves the illuminant toward `+v` (greener), so dividing
/// sensor RGB by the illuminant response lowers green gain and shifts the
/// rendered image toward magenta — matching Lightroom Classic.
fn tinted_white_point(temperature: f32, tint: f32) -> (f32, f32) {
    let temperature = temperature.clamp(1_667.0, 50_000.0);
    let (x, y) = planckian_locus_xy_kang2002(temperature);
    let to_uv = |x: f32, y: f32| {
        let denominator = -2.0 * x + 12.0 * y + 3.0;
        (4.0 * x / denominator, 6.0 * y / denominator)
    };
    let (u, v) = to_uv(x, y);
    let delta = (temperature * 0.01).max(1.0);
    let (x0, y0) = planckian_locus_xy_kang2002((temperature - delta).max(1_667.0));
    let (x1, y1) = planckian_locus_xy_kang2002((temperature + delta).min(50_000.0));
    let (u0, v0) = to_uv(x0, y0);
    let (u1, v1) = to_uv(x1, y1);
    let du = u1 - u0;
    let dv = v1 - v0;
    let length = (du * du + dv * dv).sqrt().max(1e-6);
    // As T increases, du < 0 and dv < 0, so (+dv/len, -du/len) is the unit
    // normal pointing toward +v (green illuminant => magenta WB compensation).
    let amount = tint.clamp(-150.0, 150.0) / 3_000.0;
    let u = u + dv / length * amount;
    let v = v - du / length * amount;
    let denominator = (2.0 * u - 8.0 * v + 4.0).max(1e-6);
    (3.0 * u / denominator, 2.0 * v / denominator)
}

/// Evaluates the piecewise polynomial approximation of the CIE 1931 xy
/// Planckian locus from:
///
/// B. Kang, O. Moon, C. Hong, H. Lee, B. Cho, and Y. Kim, "Design of
/// Advanced Color-Temperature Control System for HDTV Applications",
/// Journal of the Korean Physical Society 41(6), pp. 865-871, 2002.
/// https://www.kci.go.kr/kciportal/ci/sereArticleSearch/ciSereArtiView.kci?sereArticleSearchBean.artiId=ART000987865
///
/// Independent reference implementation:
/// https://colour.readthedocs.io/en/master/_modules/colour/temperature/kang2002.html
///
/// The published fit is valid from 1667 K through 25000 K; above 25000 K (up
/// to Lightroom's 50000 K slider ceiling) this function smoothly interpolates
/// in inverse temperature (`1/T`) toward the CIE 1931 infinite-temperature
/// Planckian limit. It does not estimate CCT from arbitrary xy.
fn planckian_locus_xy_kang2002(temperature: f32) -> (f32, f32) {
    let clamped = temperature.clamp(1_667.0, 50_000.0);
    if clamped > 25_000.0 {
        // Above 25,000 K (the upper bound of Kang's polynomial fit), smoothly
        // interpolate in inverse temperature (1/T) from the 25,000 K point
        // toward the physical CIE 1931 infinite-temperature Planckian limit.
        let (x25, y25) = planckian_locus_xy_kang2002(25_000.0);
        let alpha = (25_000.0 / clamped).clamp(0.0, 1.0);
        const X_INF: f32 = 0.2399;
        const Y_INF: f32 = 0.2342;
        return (X_INF + (x25 - X_INF) * alpha, Y_INF + (y25 - Y_INF) * alpha);
    }
    let temperature = clamped;
    let t2 = temperature * temperature;
    let t3 = t2 * temperature;
    let x = if temperature <= 4_000.0 {
        -0.266_123_9e9 / t3 - 2.343_58e5 / t2 + 0.877_695_6e3 / temperature + 0.179_910
    } else {
        -3.025_846_9e9 / t3 + 2.107_038e6 / t2 + 0.222_634_7e3 / temperature + 0.240_390
    };
    let y = if temperature <= 2_222.0 {
        -1.106_381_4 * x.powi(3) - 1.348_110_2 * x.powi(2) + 2.185_558_3 * x - 0.202_196_83
    } else if temperature <= 4_000.0 {
        -0.954_947_6 * x.powi(3) - 1.374_185_9 * x.powi(2) + 2.091_37 * x - 0.167_488_67
    } else {
        3.081_758 * x.powi(3) - 5.873_387 * x.powi(2) + 3.751_129_9 * x - 0.370_014_83
    };
    (x, y)
}

#[cfg(test)]
mod tests;
