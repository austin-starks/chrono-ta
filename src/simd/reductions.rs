//! SIMD reductions over a full slice: sum, sum-of-squares, mean,
//! variance, std-dev.

use wide::f64x4;

const LANES: usize = 4;

/// SIMD sum of `values`. Splits into 4-lane chunks, accumulates four
/// independent partial sums in parallel, then horizontally reduces.
///
/// Floating-point addition is not associative, so this can differ from a
/// strict left-to-right scalar sum by ~1 ULP per element. Parity tests
/// use a relative tolerance, not bit-exact equality.
pub fn sum(values: &[f64]) -> f64 {
    let (chunks, remainder) = values.as_chunks::<LANES>();

    let mut acc = f64x4::ZERO;
    for &chunk in chunks {
        let v = f64x4::new(chunk);
        acc += v;
    }

    let lanes = acc.to_array();
    let mut total = lanes[0] + lanes[1] + lanes[2] + lanes[3];
    for &x in remainder {
        total += x;
    }
    total
}

/// SIMD sum of squares.
pub fn sum_squares(values: &[f64]) -> f64 {
    let (chunks, remainder) = values.as_chunks::<LANES>();

    let mut acc = f64x4::ZERO;
    for &chunk in chunks {
        let v = f64x4::new(chunk);
        acc += v * v;
    }

    let lanes = acc.to_array();
    let mut total = lanes[0] + lanes[1] + lanes[2] + lanes[3];
    for &x in remainder {
        total += x * x;
    }
    total
}

/// Arithmetic mean. Returns `0.0` for an empty slice (matching the
/// streaming indicators' behavior on an empty window).
pub fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    sum(values) / values.len() as f64
}

/// Returns the mean relative to `values[0]` and the sum of squared deviations.
///
/// Shifting by `values[0]` gives exact `0.0` on constant series (such as
/// repeated `0.1` or `100.10`) and avoids catastrophic cancellation when
/// values share a large offset.
pub(crate) fn shifted_mean_and_m2(values: &[f64]) -> (f64, f64) {
    let n = values.len();
    if n == 0 {
        return (0.0, 0.0);
    }

    let n_f = n as f64;
    let anchor = values[0];
    if !anchor.is_finite() {
        return (f64::NAN, f64::NAN);
    }

    let anchor_vec = f64x4::splat(anchor);
    let (chunks, remainder) = values.as_chunks::<LANES>();
    let mut shifted_acc = f64x4::ZERO;
    for &chunk in chunks {
        let v = f64x4::new(chunk);
        shifted_acc += v - anchor_vec;
    }
    let s_lanes = shifted_acc.to_array();
    let mut shifted_sum = s_lanes[0] + s_lanes[1] + s_lanes[2] + s_lanes[3];
    for &x in remainder {
        shifted_sum += x - anchor;
    }

    let mean = shifted_sum / n_f;
    if !mean.is_finite() {
        return (f64::NAN, f64::NAN);
    }

    let mean_vec = f64x4::splat(mean);
    let mut sq_acc = f64x4::ZERO;
    for &chunk in chunks {
        let d = (f64x4::new(chunk) - anchor_vec) - mean_vec;
        sq_acc += d * d;
    }
    let q_lanes = sq_acc.to_array();
    let mut m2 = q_lanes[0] + q_lanes[1] + q_lanes[2] + q_lanes[3];
    for &x in remainder {
        let d = (x - anchor) - mean;
        m2 += d * d;
    }

    let clamped_m2 = if m2.is_finite() { m2.max(0.0) } else { m2 };
    (mean, clamped_m2)
}

/// Population variance using a SIMD-accelerated shifted two-pass computation
/// (`sum((x - mean)^2) / n`), clamped at `>= 0.0` for finite results while
/// preserving `NaN` and infinities.
///
/// This matches [`StandardDeviation`](crate::indicators::StandardDeviation)
/// without catastrophic cancellation on large offsets or constant series.
pub fn variance(values: &[f64]) -> f64 {
    let n = values.len();
    if n == 0 {
        return 0.0;
    }
    let (_, m2) = shifted_mean_and_m2(values);
    let var = m2 / n as f64;
    if var.is_finite() {
        var.max(0.0)
    } else {
        var
    }
}

/// Population standard deviation.
pub fn std_dev(values: &[f64]) -> f64 {
    let var = variance(values);
    let clamped = if var.is_finite() { var.max(0.0) } else { var };
    clamped.sqrt()
}

// --- Scalar reference implementations (used in parity tests) ---

#[cfg(test)]
pub(crate) fn sum_scalar(values: &[f64]) -> f64 {
    let mut s = 0.0;
    for &x in values {
        s += x;
    }
    s
}

#[cfg(test)]
pub(crate) fn sum_squares_scalar(values: &[f64]) -> f64 {
    let mut s = 0.0;
    for &x in values {
        s += x * x;
    }
    s
}

#[cfg(test)]
pub(crate) fn variance_scalar(values: &[f64]) -> f64 {
    let n = values.len();
    if n == 0 {
        return 0.0;
    }
    let anchor = values[0];
    if !anchor.is_finite() {
        return f64::NAN;
    }
    let n_f = n as f64;
    let shifted: f64 = values.iter().map(|&x| x - anchor).sum();
    let mean = anchor + shifted / n_f;
    if !mean.is_finite() {
        return f64::NAN;
    }
    let m2: f64 = values
        .iter()
        .map(|&x| {
            let d = x - mean;
            d * d
        })
        .sum();
    let var = m2 / n_f;
    if var.is_finite() {
        var.max(0.0)
    } else {
        var
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f64, b: f64, rel: f64, abs: f64) -> bool {
        let diff = (a - b).abs();
        diff <= abs || diff <= rel * a.abs().max(b.abs())
    }

    #[test]
    fn empty_slice() {
        assert_eq!(sum(&[]), 0.0);
        assert_eq!(sum_squares(&[]), 0.0);
        assert_eq!(mean(&[]), 0.0);
        assert_eq!(variance(&[]), 0.0);
        assert_eq!(std_dev(&[]), 0.0);
    }

    #[test]
    fn known_values() {
        let v = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(sum(&v), 10.0);
        assert_eq!(sum_squares(&v), 30.0);
        assert_eq!(mean(&v), 2.5);
        // population variance of [1,2,3,4] = 1.25
        assert!(approx_eq(variance(&v), 1.25, 1e-12, 1e-12));
    }

    #[test]
    fn parity_sum_random() {
        // pseudo-random deterministic input across non-multiple-of-4 sizes
        for n in [0, 1, 2, 3, 4, 5, 7, 8, 16, 17, 31, 64, 100, 1000, 10_000] {
            let values: Vec<f64> = (0..n).map(|i| ((i as f64) * 0.37182).sin() * 1e3).collect();
            let s = sum(&values);
            let r = sum_scalar(&values);
            assert!(
                approx_eq(s, r, 1e-12, 1e-9),
                "sum mismatch at n={}: simd={} scalar={}",
                n,
                s,
                r
            );

            let sq = sum_squares(&values);
            let rq = sum_squares_scalar(&values);
            assert!(
                approx_eq(sq, rq, 1e-12, 1e-9),
                "sum_squares mismatch at n={}: simd={} scalar={}",
                n,
                sq,
                rq
            );

            let v = variance(&values);
            let rv = variance_scalar(&values);
            assert!(
                approx_eq(v, rv, 1e-10, 1e-9),
                "variance mismatch at n={}: simd={} scalar={}",
                n,
                v,
                rv
            );
        }
    }

    #[test]
    fn std_dev_flat_is_zero_and_preserves_nan() {
        assert_eq!(variance(&[100.10; 5]), 0.0);
        assert_eq!(std_dev(&[100.10; 5]), 0.0);
        assert_eq!(variance(&[0.1; 3]), 0.0);
        assert_eq!(std_dev(&[0.1; 3]), 0.0);
        assert!(variance(&[10.0, f64::NAN]).is_nan());
        assert!(std_dev(&[10.0, f64::NAN]).is_nan());
        assert!(variance(&[f64::NAN, 10.0]).is_nan());
        assert!(variance(&[10.0, f64::INFINITY]).is_nan());
    }

    #[test]
    fn variance_is_invariant_to_a_large_common_offset() {
        assert_eq!(variance(&[1e16, 1e16 + 2.0]), 1.0);
        let offsets = [0.0, 2.0, 4.0, 6.0, 0.0, 2.0, 4.0, 6.0];
        let translated = offsets.map(|x| 1e16 + x);
        assert_eq!(variance(&translated), variance(&offsets));
        for width in 2..=4 {
            assert_eq!(
                crate::simd::rolling::rolling_std(&translated, width),
                crate::simd::rolling::rolling_std(&offsets, width)
            );
        }
    }

    #[test]
    fn variance_avoids_catastrophic_cancellation_on_large_offsets() {
        let base = 1e9;
        let values = [base + 1.0, base + 2.0, base + 3.0, base + 4.0];
        let v = variance(&values);
        assert!((v - 1.25).abs() < 1e-12, "expected 1.25, got {v}");
        let sd = std_dev(&values);
        assert!(
            (sd - 1.25_f64.sqrt()).abs() < 1e-12,
            "expected {}, got {sd}",
            1.25_f64.sqrt()
        );
    }

    #[test]
    fn matches_standard_deviation_indicator() {
        // Sanity check: stddev over a fixed slice should match what the
        // streaming StandardDeviation indicator produces after consuming
        // the same values within a single window.
        use crate::indicators::StandardDeviation;
        use crate::Next;
        use chrono::{TimeZone, Utc};
        use std::time::Duration;

        let values = [10.0, 20.0, 30.0, 20.0, 10.0];
        let mut sd = StandardDeviation::new(Duration::from_secs(60 * 60 * 24 * 365)).unwrap();
        let start = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        let mut last = 0.0;
        for (i, &v) in values.iter().enumerate() {
            last = sd.next((start + chrono::Duration::days(i as i64), v));
        }
        let batch = std_dev(&values);
        assert!(
            approx_eq(last, batch, 1e-10, 1e-9),
            "streaming={} batch={}",
            last,
            batch
        );
    }
}
