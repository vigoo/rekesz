//! Exact, cross-platform sRGB <-> linear transfer LUTs.
//!
//! Avoids calling platform `libm` `powf` per channel (which is ~6x slower on
//! Windows UCRT than on Linux glibc) while remaining bit-for-bit identical to
//! the IEC 61966-2-1 transfer function across all 256 `u8` output levels.

use std::sync::OnceLock;

const LINEAR_LUT_BUCKETS: usize = 4096;

struct LinearToSrgbTables {
    /// Exact lower-bound `u8` code for `i / 4096.0` (`0..=4096`).
    ///
    /// Because the minimum spacing between consecutive sRGB rounding thresholds
    /// `t_{k+1} - t_k` across `[0.0, 1.0]` is `1 / (255 * 12.92) ≈ 0.0003035`,
    /// which strictly exceeds the bucket width `1 / 4096 ≈ 0.0002441`, every
    /// bucket contains at most one threshold. Therefore the exact rounded code
    /// for any `v` in bucket `i` is guaranteed to be either `lo[i]` or
    /// `lo[i] + 1`, resolved by a single comparison against `thresholds[lo[i]]`.
    lo: [u8; LINEAR_LUT_BUCKETS + 1],
    /// Exact linear threshold where `(linear_to_srgb_exact(v) * 255.0).round()`
    /// transitions from `k` to `k + 1`. `thresholds[255] = f32::INFINITY`.
    thresholds: [f32; 256],
}

fn srgb_to_linear_exact(value: f64) -> f64 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_exact(value: f64) -> f64 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

pub(super) fn srgb_to_linear_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0.0_f32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let v = f64::from(i as u8) / 255.0;
            *slot = srgb_to_linear_exact(v) as f32;
        }
        table
    })
}

fn linear_to_srgb_tables() -> &'static LinearToSrgbTables {
    static TABLES: OnceLock<LinearToSrgbTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut thresholds = [f32::INFINITY; 256];
        for (k, slot) in thresholds.iter_mut().enumerate().take(255) {
            let boundary_srgb = (k as f64 + 0.5) / 255.0;
            let mut t = srgb_to_linear_exact(boundary_srgb) as f32;
            // Refine `t` to the exact smallest `f32` whose IEC 61966-2-1
            // encoding rounds to at least `k + 1`, eliminating 1-LSB midpoint
            // disagreements when `as f32` rounds down.
            let target = (k + 1) as u8;
            let encode_exact = |x: f32| (linear_to_srgb_exact(f64::from(x)) * 255.0).round() as u8;
            while encode_exact(t) >= target && t > 0.0 && encode_exact(t.next_down()) >= target {
                t = t.next_down();
            }
            while encode_exact(t) < target {
                t = t.next_up();
            }
            *slot = t;
        }
        let mut lo = [0_u8; LINEAR_LUT_BUCKETS + 1];
        for (i, slot) in lo.iter_mut().enumerate() {
            let v = i as f64 / LINEAR_LUT_BUCKETS as f64;
            let code = (linear_to_srgb_exact(v) * 255.0).round().clamp(0.0, 255.0) as u8;
            *slot = code;
        }
        LinearToSrgbTables { lo, thresholds }
    })
}

/// Converts an 8-bit sRGB channel `[0, 255]` to scene/display linear `[0.0, 1.0]`.
#[inline]
pub(super) fn srgb_to_linear_u8(value: u8) -> f32 {
    srgb_to_linear_table()[usize::from(value)]
}

/// Converts a linear channel in `[0.0, 1.0]` to an 8-bit sRGB value `[0, 255]`,
/// clamping out-of-range and NaN inputs to `[0, 255]`.
#[inline]
pub(super) fn linear_to_srgb_u8(value: f32) -> u8 {
    let tables = linear_to_srgb_tables();
    linear_to_srgb_u8_with(tables, value)
}

/// Pre-fetched handle to the linear->sRGB tables for tight pixel loops so the
/// `OnceLock` load is hoisted outside the loop.
#[derive(Clone, Copy)]
pub(super) struct LinearToSrgbLut(&'static LinearToSrgbTables);

impl LinearToSrgbLut {
    #[inline]
    pub(super) fn get() -> Self {
        Self(linear_to_srgb_tables())
    }

    #[inline]
    pub(super) fn encode(self, value: f32) -> u8 {
        linear_to_srgb_u8_with(self.0, value)
    }
}

#[inline]
fn linear_to_srgb_u8_with(tables: &LinearToSrgbTables, value: f32) -> u8 {
    if value <= 0.0 || value.is_nan() {
        return 0;
    }
    if value >= 1.0 {
        return 255;
    }
    let idx = (value * LINEAR_LUT_BUCKETS as f32) as usize;
    // SAFETY: `0.0 < value < 1.0`, so `idx <= LINEAR_LUT_BUCKETS`.
    let k = tables.lo[idx];
    k + u8::from(value >= tables.thresholds[usize::from(k)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn srgb_to_linear_lut_matches_exact_formula_for_all_bytes() {
        for b in 0..=255_u8 {
            let v = f32::from(b) / 255.0;
            let expected = if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            };
            assert!(
                (srgb_to_linear_u8(b) - expected).abs() <= 1e-6,
                "mismatch at {b}: got {}, expected {expected}",
                srgb_to_linear_u8(b)
            );
        }
    }

    #[test]
    fn linear_to_srgb_lut_matches_exact_formula_across_range_and_boundaries() {
        let lut = LinearToSrgbLut::get();
        assert_eq!(lut.encode(f32::NAN), 0);
        assert_eq!(lut.encode(f32::NEG_INFINITY), 0);
        assert_eq!(lut.encode(-0.5), 0);
        assert_eq!(lut.encode(0.0), 0);
        assert_eq!(lut.encode(1.0), 255);
        assert_eq!(lut.encode(2.5), 255);
        assert_eq!(lut.encode(f32::INFINITY), 255);

        // Dense uniform sweep (100,000 samples across [0, 1]).
        for i in 0..=100_000_u32 {
            let v = i as f32 / 100_000.0;
            let exact = (linear_to_srgb_exact(f64::from(v)) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            assert_eq!(
                lut.encode(v),
                exact,
                "mismatch at sample {i} (v={v}): got {}, expected {exact}",
                lut.encode(v)
            );
        }

        // Verify strict monotonicity and exact behavior right at and around every
        // transition threshold (k + 0.5) / 255.
        let tables = linear_to_srgb_tables();
        for k in 0..255_u8 {
            let t = tables.thresholds[usize::from(k)];
            let expected_at_t = (linear_to_srgb_exact(f64::from(t)) * 255.0).round() as u8;
            assert_eq!(expected_at_t, k + 1, "threshold[{k}] exactness");
            assert_eq!(lut.encode(t), k + 1, "at exact threshold {k}");
            let below = t.next_down();
            let expected_below = (linear_to_srgb_exact(f64::from(below)) * 255.0).round() as u8;
            assert_eq!(expected_below, k, "below threshold[{k}] exactness");
            assert_eq!(lut.encode(below), k, "just below threshold {k}");
            let above = t.next_up();
            assert_eq!(lut.encode(above), k + 1, "just above threshold {k}");
        }
    }
}
