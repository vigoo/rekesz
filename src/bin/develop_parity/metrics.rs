use image::{Rgb, RgbImage};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ZoneMetrics {
    pub pixel_fraction: f64,
    pub delta_e_mean: f64,
    pub delta_l_mean: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageMetrics {
    pub lrc_dimensions: [u32; 2],
    pub rekesz_full_dimensions: [u32; 2],
    pub aspect_ratio_error_pct: f64,
    pub delta_e_mean: f64,
    pub delta_e_median: f64,
    pub delta_e_p95: f64,
    pub delta_l_mean: f64,
    pub delta_l_abs_mean: f64,
    pub delta_a_mean: f64,
    pub delta_b_mean: f64,
    pub delta_chroma_mean: f64,
    pub shadows: ZoneMetrics,
    pub midtones: ZoneMetrics,
    pub highlights: ZoneMetrics,
    pub edge_correlation: f64,
    pub ssim: f64,
    pub fine_detail_ratio: f64,
    pub mid_contrast_ratio: f64,
    pub coarse_contrast_ratio: f64,
}

/// Computes perceptual color/tone, geometric alignment, and multi-scale local
/// contrast metrics comparing `rekesz` (already resized to match `lrc` size)
/// against `lrc`, and generates an amplified CIEDE2000 heatmap image.
pub fn evaluate_pair(
    lrc: &RgbImage,
    rekesz: &RgbImage,
    rekesz_full_dimensions: [u32; 2],
) -> (ImageMetrics, RgbImage) {
    assert_eq!(lrc.dimensions(), rekesz.dimensions());
    let (w, h) = lrc.dimensions();
    let n = (w as usize) * (h as usize);

    let lrc_ar = f64::from(w) / f64::from(h.max(1));
    let rek_ar = f64::from(rekesz_full_dimensions[0]) / f64::from(rekesz_full_dimensions[1].max(1));
    let aspect_ratio_error_pct = ((rek_ar / lrc_ar) - 1.0).abs() * 100.0;

    let mut lrc_l = Vec::with_capacity(n);
    let mut rek_l = Vec::with_capacity(n);
    let mut delta_es = Vec::with_capacity(n);
    let mut heatmap = RgbImage::new(w, h);

    let mut sum_de = 0.0_f64;
    let mut sum_dl = 0.0_f64;
    let mut sum_dl_abs = 0.0_f64;
    let mut sum_da = 0.0_f64;
    let mut sum_db = 0.0_f64;
    let mut sum_dc = 0.0_f64;

    let mut sh_n = 0_u64;
    let mut sh_de = 0.0_f64;
    let mut sh_dl = 0.0_f64;
    let mut mid_n = 0_u64;
    let mut mid_de = 0.0_f64;
    let mut mid_dl = 0.0_f64;
    let mut hi_n = 0_u64;
    let mut hi_de = 0.0_f64;
    let mut hi_dl = 0.0_f64;

    let lrc_raw = lrc.as_raw();
    let rek_raw = rekesz.as_raw();
    let heat_raw = heatmap.as_mut();

    for idx in 0..n {
        let base = idx * 3;
        let lab1 = srgb_u8_to_lab(lrc_raw[base], lrc_raw[base + 1], lrc_raw[base + 2]);
        let lab2 = srgb_u8_to_lab(rek_raw[base], rek_raw[base + 1], rek_raw[base + 2]);

        lrc_l.push(lab1[0] as f32);
        rek_l.push(lab2[0] as f32);

        let de = ciede2000(lab1, lab2);
        delta_es.push(de as f32);

        let dl = lab2[0] - lab1[0];
        let da = lab2[1] - lab1[1];
        let db = lab2[2] - lab1[2];
        let c1 = (lab1[1] * lab1[1] + lab1[2] * lab1[2]).sqrt();
        let c2 = (lab2[1] * lab2[1] + lab2[2] * lab2[2]).sqrt();

        sum_de += de;
        sum_dl += dl;
        sum_dl_abs += dl.abs();
        sum_da += da;
        sum_db += db;
        sum_dc += c2 - c1;

        if lab1[0] < 25.0 {
            sh_n += 1;
            sh_de += de;
            sh_dl += dl;
        } else if lab1[0] <= 75.0 {
            mid_n += 1;
            mid_de += de;
            mid_dl += dl;
        } else {
            hi_n += 1;
            hi_de += de;
            hi_dl += dl;
        }

        let color = heat_color(de);
        heat_raw[base] = color[0];
        heat_raw[base + 1] = color[1];
        heat_raw[base + 2] = color[2];
    }

    delta_es.sort_unstable_by(|a, b| a.total_cmp(b));
    let delta_e_median = if n == 0 {
        0.0
    } else {
        f64::from(delta_es[n / 2])
    };
    let delta_e_p95 = if n == 0 {
        0.0
    } else {
        f64::from(delta_es[(n * 95 / 100).min(n - 1)])
    };

    let inv_n = 1.0 / (n.max(1) as f64);
    let zone = |count: u64, de: f64, dl: f64| ZoneMetrics {
        pixel_fraction: count as f64 * inv_n,
        delta_e_mean: if count > 0 { de / count as f64 } else { 0.0 },
        delta_l_mean: if count > 0 { dl / count as f64 } else { 0.0 },
    };

    let edge_correlation = sobel_edge_correlation(&lrc_l, &rek_l, w as usize, h as usize);
    let ssim = block_ssim(&lrc_l, &rek_l, w as usize, h as usize);
    let (fine_detail_ratio, mid_contrast_ratio, coarse_contrast_ratio) =
        multiscale_contrast_ratios(&lrc_l, &rek_l, w as usize, h as usize);

    let metrics = ImageMetrics {
        lrc_dimensions: [w, h],
        rekesz_full_dimensions,
        aspect_ratio_error_pct,
        delta_e_mean: sum_de * inv_n,
        delta_e_median,
        delta_e_p95,
        delta_l_mean: sum_dl * inv_n,
        delta_l_abs_mean: sum_dl_abs * inv_n,
        delta_a_mean: sum_da * inv_n,
        delta_b_mean: sum_db * inv_n,
        delta_chroma_mean: sum_dc * inv_n,
        shadows: zone(sh_n, sh_de, sh_dl),
        midtones: zone(mid_n, mid_de, mid_dl),
        highlights: zone(hi_n, hi_de, hi_dl),
        edge_correlation,
        ssim,
        fine_detail_ratio,
        mid_contrast_ratio,
        coarse_contrast_ratio,
    };

    (metrics, heatmap)
}

#[inline]
fn srgb_to_linear(v: u8) -> f64 {
    let x = f64::from(v) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn lab_f(t: f64) -> f64 {
    const EPSILON: f64 = 216.0 / 24389.0;
    const KAPPA: f64 = 24389.0 / 27.0;
    if t > EPSILON {
        t.cbrt()
    } else {
        (KAPPA * t + 16.0) / 116.0
    }
}

#[inline]
fn srgb_u8_to_lab(r: u8, g: u8, b: u8) -> [f64; 3] {
    let rl = srgb_to_linear(r);
    let gl = srgb_to_linear(g);
    let bl = srgb_to_linear(b);

    // sRGB -> CIE XYZ (D65)
    let x = 0.4124564 * rl + 0.3575761 * gl + 0.1804375 * bl;
    let y = 0.2126729 * rl + 0.7151522 * gl + 0.0721750 * bl;
    let z = 0.0193339 * rl + 0.1191920 * gl + 0.9503041 * bl;

    let fx = lab_f(x / 0.95047);
    let fy = lab_f(y / 1.00000);
    let fz = lab_f(z / 1.08883);

    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// Exact CIEDE2000 perceptual color difference (Sharma, Wu, Dalal 2005).
#[inline]
fn ciede2000(lab1: [f64; 3], lab2: [f64; 3]) -> f64 {
    let (l1, a1, b1) = (lab1[0], lab1[1], lab1[2]);
    let (l2, a2, b2) = (lab2[0], lab2[1], lab2[2]);

    let c1 = (a1 * a1 + b1 * b1).sqrt();
    let c2 = (a2 * a2 + b2 * b2).sqrt();
    let c_bar = 0.5 * (c1 + c2);
    let c_bar7 = c_bar.powi(7);
    let g = 0.5 * (1.0 - (c_bar7 / (c_bar7 + 25.0_f64.powi(7))).sqrt());

    let a1p = (1.0 + g) * a1;
    let a2p = (1.0 + g) * a2;
    let c1p = (a1p * a1p + b1 * b1).sqrt();
    let c2p = (a2p * a2p + b2 * b2).sqrt();

    let h1p = hue_deg(b1, a1p);
    let h2p = hue_deg(b2, a2p);

    let dlp = l2 - l1;
    let dcp = c2p - c1p;

    let dhp = if c1p * c2p == 0.0 {
        0.0
    } else {
        let diff = h2p - h1p;
        if diff.abs() <= 180.0 {
            diff
        } else if diff > 180.0 {
            diff - 360.0
        } else {
            diff + 360.0
        }
    };
    let d_big_hp = 2.0 * (c1p * c2p).sqrt() * (dhp * 0.5).to_radians().sin();

    let l_bar_p = 0.5 * (l1 + l2);
    let c_bar_p = 0.5 * (c1p + c2p);
    let h_bar_p = if c1p * c2p == 0.0 {
        h1p + h2p
    } else if (h1p - h2p).abs() <= 180.0 {
        0.5 * (h1p + h2p)
    } else if h1p + h2p < 360.0 {
        0.5 * (h1p + h2p + 360.0)
    } else {
        0.5 * (h1p + h2p - 360.0)
    };

    let t = 1.0 - 0.17 * (h_bar_p - 30.0).to_radians().cos()
        + 0.24 * (2.0 * h_bar_p).to_radians().cos()
        + 0.32 * (3.0 * h_bar_p + 6.0).to_radians().cos()
        - 0.20 * (4.0 * h_bar_p - 63.0).to_radians().cos();

    let d_theta = 30.0 * (-((h_bar_p - 275.0) / 25.0).powi(2)).exp();
    let c_bar_p7 = c_bar_p.powi(7);
    let r_c = 2.0 * (c_bar_p7 / (c_bar_p7 + 25.0_f64.powi(7))).sqrt();

    let l_minus_50_sq = (l_bar_p - 50.0).powi(2);
    let s_l = 1.0 + (0.015 * l_minus_50_sq) / (20.0 + l_minus_50_sq).sqrt();
    let s_c = 1.0 + 0.045 * c_bar_p;
    let s_h = 1.0 + 0.015 * c_bar_p * t;
    let r_t = -(2.0 * d_theta).to_radians().sin() * r_c;

    let dl_term = dlp / s_l;
    let dc_term = dcp / s_c;
    let dh_term = d_big_hp / s_h;

    (dl_term * dl_term + dc_term * dc_term + dh_term * dh_term + r_t * dc_term * dh_term)
        .max(0.0)
        .sqrt()
}

#[inline]
fn hue_deg(b: f64, ap: f64) -> f64 {
    if b == 0.0 && ap == 0.0 {
        return 0.0;
    }
    let deg = b.atan2(ap).to_degrees();
    if deg >= 0.0 { deg } else { deg + 360.0 }
}

/// Maps CIEDE2000 in [0..20] to an amplified dark-blue -> cyan -> yellow -> red -> white heatmap.
fn heat_color(de: f64) -> [u8; 3] {
    let t = (de / 20.0).clamp(0.0, 1.0);
    let stops: [(f64, [f64; 3]); 5] = [
        (0.00, [10.0, 14.0, 28.0]),
        (0.20, [24.0, 110.0, 210.0]),
        (0.45, [40.0, 210.0, 175.0]),
        (0.75, [250.0, 200.0, 35.0]),
        (1.00, [255.0, 50.0, 45.0]),
    ];
    for window in stops.windows(2) {
        let (t0, c0) = window[0];
        let (t1, c1) = window[1];
        if t <= t1 {
            let f = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
            return [
                (c0[0] + (c1[0] - c0[0]) * f).round() as u8,
                (c0[1] + (c1[1] - c0[1]) * f).round() as u8,
                (c0[2] + (c1[2] - c0[2]) * f).round() as u8,
            ];
        }
    }
    Rgb([255, 50, 45]).0
}

fn sobel_edge_correlation(a: &[f32], b: &[f32], w: usize, h: usize) -> f64 {
    if w < 3 || h < 3 {
        return 1.0;
    }
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut sum_xx = 0.0_f64;
    let mut sum_yy = 0.0_f64;
    let mut sum_xy = 0.0_f64;
    let mut count = 0_u64;

    for y in 1..(h - 1) {
        let r0 = (y - 1) * w;
        let r1 = y * w;
        let r2 = (y + 1) * w;
        for x in 1..(w - 1) {
            let ga = sobel_mag(a, r0, r1, r2, x);
            let gb = sobel_mag(b, r0, r1, r2, x);
            sum_x += ga;
            sum_y += gb;
            sum_xx += ga * ga;
            sum_yy += gb * gb;
            sum_xy += ga * gb;
            count += 1;
        }
    }
    if count == 0 {
        return 1.0;
    }
    let n = count as f64;
    let num = n * sum_xy - sum_x * sum_y;
    let den_x = (n * sum_xx - sum_x * sum_x).max(0.0);
    let den_y = (n * sum_yy - sum_y * sum_y).max(0.0);
    let den = (den_x * den_y).sqrt();
    if den < 1e-9 {
        1.0
    } else {
        (num / den).clamp(-1.0, 1.0)
    }
}

#[inline]
fn sobel_mag(buf: &[f32], r0: usize, r1: usize, r2: usize, x: usize) -> f64 {
    let gx = -f64::from(buf[r0 + x - 1]) + f64::from(buf[r0 + x + 1])
        - 2.0 * f64::from(buf[r1 + x - 1])
        + 2.0 * f64::from(buf[r1 + x + 1])
        - f64::from(buf[r2 + x - 1])
        + f64::from(buf[r2 + x + 1]);
    let gy =
        -f64::from(buf[r0 + x - 1]) - 2.0 * f64::from(buf[r0 + x]) - f64::from(buf[r0 + x + 1])
            + f64::from(buf[r2 + x - 1])
            + 2.0 * f64::from(buf[r2 + x])
            + f64::from(buf[r2 + x + 1]);
    (gx * gx + gy * gy).sqrt()
}

fn block_ssim(a: &[f32], b: &[f32], w: usize, h: usize) -> f64 {
    const BLOCK: usize = 8;
    const C1: f64 = 0.01 * 0.01;
    const C2: f64 = 0.03 * 0.03;

    if w < BLOCK || h < BLOCK {
        return 1.0;
    }
    let mut ssim_sum = 0.0_f64;
    let mut blocks = 0_u64;

    let mut y = 0;
    while y + BLOCK <= h {
        let mut x = 0;
        while x + BLOCK <= w {
            let mut sx = 0.0_f64;
            let mut sy = 0.0_f64;
            let mut sxx = 0.0_f64;
            let mut syy = 0.0_f64;
            let mut sxy = 0.0_f64;
            for by in 0..BLOCK {
                let row = (y + by) * w + x;
                for bx in 0..BLOCK {
                    let vx = f64::from(a[row + bx]) / 100.0;
                    let vy = f64::from(b[row + bx]) / 100.0;
                    sx += vx;
                    sy += vy;
                    sxx += vx * vx;
                    syy += vy * vy;
                    sxy += vx * vy;
                }
            }
            let n = (BLOCK * BLOCK) as f64;
            let mx = sx / n;
            let my = sy / n;
            let vx = (sxx / n - mx * mx).max(0.0);
            let vy = (syy / n - my * my).max(0.0);
            let cov = sxy / n - mx * my;
            let num = (2.0 * mx * my + C1) * (2.0 * cov + C2);
            let den = (mx * mx + my * my + C1) * (vx + vy + C2);
            ssim_sum += num / den;
            blocks += 1;
            x += BLOCK;
        }
        y += BLOCK;
    }
    if blocks == 0 {
        1.0
    } else {
        ssim_sum / blocks as f64
    }
}

fn multiscale_contrast_ratios(lrc_l: &[f32], rek_l: &[f32], w: usize, h: usize) -> (f64, f64, f64) {
    let long_edge = w.max(h) as f64;
    let scale = (long_edge / 1600.0).max(0.25);
    let r1 = (2.0 * scale).round().max(1.0) as usize;
    let r2 = (12.0 * scale).round().max(r1 as f64 + 1.0) as usize;
    let r3 = (48.0 * scale).round().max(r2 as f64 + 2.0) as usize;

    let lrc_b1 = box_blur_2pass(lrc_l, w, h, r1);
    let lrc_b2 = box_blur_2pass(lrc_l, w, h, r2);
    let lrc_b3 = box_blur_2pass(lrc_l, w, h, r3);

    let rek_b1 = box_blur_2pass(rek_l, w, h, r1);
    let rek_b2 = box_blur_2pass(rek_l, w, h, r2);
    let rek_b3 = box_blur_2pass(rek_l, w, h, r3);

    let fine = rms_diff_ratio(rek_l, &rek_b1, lrc_l, &lrc_b1);
    let mid = rms_diff_ratio(&rek_b1, &rek_b2, &lrc_b1, &lrc_b2);
    let coarse = rms_diff_ratio(&rek_b2, &rek_b3, &lrc_b2, &lrc_b3);
    (fine, mid, coarse)
}

fn rms_diff_ratio(r_hi: &[f32], r_lo: &[f32], l_hi: &[f32], l_lo: &[f32]) -> f64 {
    let mut rek_sq = 0.0_f64;
    let mut lrc_sq = 0.0_f64;
    for i in 0..r_hi.len() {
        let dr = f64::from(r_hi[i] - r_lo[i]);
        let dl = f64::from(l_hi[i] - l_lo[i]);
        rek_sq += dr * dr;
        lrc_sq += dl * dl;
    }
    if lrc_sq < 1e-6 {
        1.0
    } else {
        (rek_sq / lrc_sq).sqrt()
    }
}

fn box_blur_2pass(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let first = box_blur_separable(src, w, h, radius);
    box_blur_separable(&first, w, h, radius)
}

fn box_blur_separable(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    if w == 0 || h == 0 || radius == 0 {
        return src.to_vec();
    }
    let mut horiz = vec![0.0_f32; w * h];
    let mut prefix = vec![0.0_f64; w + 1];
    for y in 0..h {
        let row = y * w;
        prefix[0] = 0.0;
        for x in 0..w {
            prefix[x + 1] = prefix[x] + f64::from(src[row + x]);
        }
        for x in 0..w {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius + 1).min(w);
            horiz[row + x] = ((prefix[x1] - prefix[x0]) / (x1 - x0) as f64) as f32;
        }
    }

    let mut out = vec![0.0_f32; w * h];
    let mut col_prefix = vec![0.0_f64; h + 1];
    for x in 0..w {
        col_prefix[0] = 0.0;
        for y in 0..h {
            col_prefix[y + 1] = col_prefix[y] + f64::from(horiz[y * w + x]);
        }
        for y in 0..h {
            let y0 = y.saturating_sub(radius);
            let y1 = (y + radius + 1).min(h);
            out[y * w + x] = ((col_prefix[y1] - col_prefix[y0]) / (y1 - y0) as f64) as f32;
        }
    }
    out
}
