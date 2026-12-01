//! Rolling (windowed) mean and standard deviation over a slice.
//!
//! For each output index `i`, the statistic is computed over the
//! trailing window `values[i + 1 - w ..= i]`. Indices `i < w - 1`
//! produce a partial-window result over `values[..= i]`, which mirrors
//! how the streaming `SimpleMovingAverage` and `StandardDeviation`
//! indicators behave before their windows fill.
//!
//! The hot path is a running-sum subtract-add (O(n) total work
//! regardless of window size). SIMD is applied to the warm-up sum and
//! to the initial sum-of-squares, where vectorization gives a real
//! speedup. The subtract-add steady state is a serial recurrence —
//! there's nothing to vectorize there.

use super::reductions::{shifted_mean_and_m2, sum};

/// Clamp only finite negative roundoff to `0.0`, preserving `NaN` and infinities.
#[inline]
fn clamp_variance(var: f64) -> f64 {
    if var.is_finite() {
        var.max(0.0)
    } else {
        var
    }
}

/// Allocates and returns the rolling mean.
pub fn rolling_mean(values: &[f64], window: usize) -> Vec<f64> {
    let mut out = vec![0.0; values.len()];
    rolling_mean_into(values, window, &mut out);
    out
}

/// Writes the rolling mean into `out`. Panics if lengths disagree or
/// `window == 0`.
///
/// Uses an O(n) sliding running sum with drift-guarded SIMD recomputation on
/// cancellation, periodic intervals, and recovery once non-finite values
/// (`NaN` / `±Inf`) leave the window.
pub fn rolling_mean_into(values: &[f64], window: usize, out: &mut [f64]) {
    assert_eq!(
        values.len(),
        out.len(),
        "rolling_mean_into: out.len() must equal values.len()"
    );
    assert!(window >= 1, "rolling_mean_into: window must be >= 1");

    let n = values.len();
    if n == 0 {
        return;
    }
    if window == 1 {
        out.copy_from_slice(values);
        return;
    }

    // Partial-window prefix: values[0..=i] for i < window - 1.
    let mut running = 0.0_f64;
    let mut nan_count = 0usize;
    let mut inf_count = 0usize;
    let prefix_end = (window - 1).min(n);
    for i in 0..prefix_end {
        let v = values[i];
        if v.is_nan() {
            nan_count += 1;
        } else if !v.is_finite() {
            inf_count += 1;
        }
        running += v;
        out[i] = running / (i as f64 + 1.0);
    }

    if n < window {
        return;
    }

    // First full window: values[0..window]. Use SIMD reduction.
    let last_init = values[window - 1];
    if last_init.is_nan() {
        nan_count += 1;
    } else if !last_init.is_finite() {
        inf_count += 1;
    }

    let inv_w = 1.0 / window as f64;
    let mut s = if nan_count > 0 {
        f64::NAN
    } else {
        sum(&values[..window])
    };
    out[window - 1] = s * inv_w;

    // Steady state: subtract-add running sum with cancellation, periodic,
    // and non-finite exit resync.
    let resync_interval = window.max(64);
    let mut ops_since_recompute = 0usize;
    for i in window..n {
        let inc = values[i];
        let dec = values[i - window];

        if dec.is_nan() {
            nan_count -= 1;
        } else if !dec.is_finite() {
            inf_count -= 1;
        }
        if inc.is_nan() {
            nan_count += 1;
        } else if !inc.is_finite() {
            inf_count += 1;
        }

        if nan_count > 0 {
            s = f64::NAN;
            out[i] = f64::NAN;
            continue;
        }
        if inf_count > 0 {
            s = sum(&values[i + 1 - window..=i]);
            ops_since_recompute = 0;
            out[i] = s * inv_w;
            continue;
        }

        if !s.is_finite() {
            s = sum(&values[i + 1 - window..=i]);
            ops_since_recompute = 0;
        } else {
            let old_s = s;
            s += inc - dec;
            ops_since_recompute += 1;
            if !s.is_finite()
                || (old_s.abs() > 0.0 && s.abs() < 0.25 * old_s.abs())
                || ops_since_recompute >= resync_interval
            {
                s = sum(&values[i + 1 - window..=i]);
                ops_since_recompute = 0;
            }
        }
        out[i] = s * inv_w;
    }
}

/// Allocates and returns the rolling population standard deviation.
pub fn rolling_std(values: &[f64], window: usize) -> Vec<f64> {
    let mut out = vec![0.0; values.len()];
    rolling_std_into(values, window, &mut out);
    out
}

/// Writes the rolling population standard deviation into `out`.
///
/// Uses sliding Welford updates with drift-guarded SIMD shifted two-pass
/// recomputation on cancellation, periodic intervals, and recovery once
/// non-finite values (`NaN` / `±Inf`) leave the window.
pub fn rolling_std_into(values: &[f64], window: usize, out: &mut [f64]) {
    assert_eq!(
        values.len(),
        out.len(),
        "rolling_std_into: out.len() must equal values.len()"
    );
    assert!(window >= 1, "rolling_std_into: window must be >= 1");

    let n = values.len();
    if n == 0 {
        return;
    }
    if window == 1 {
        for (slot, &v) in out.iter_mut().zip(values.iter()) {
            *slot = if v.is_finite() { 0.0 } else { f64::NAN };
        }
        return;
    }

    // Keep every Welford update in the same coordinates as the two-pass reduction.
    let mut anchor = values[0];
    let mut mean = 0.0_f64;
    let mut m2 = 0.0_f64;
    let mut nonfinite_count = 0usize;
    let prefix_end = (window - 1).min(n);
    for i in 0..prefix_end {
        let v = values[i];
        if !v.is_finite() {
            nonfinite_count += 1;
            mean = f64::NAN;
            m2 = f64::NAN;
            out[i] = f64::NAN;
        } else if nonfinite_count > 0 {
            out[i] = f64::NAN;
        } else if i == 0 {
            mean = 0.0;
            m2 = 0.0;
            out[0] = 0.0;
        } else {
            let len = (i + 1) as f64;
            let shifted = v - anchor;
            let delta = shifted - mean;
            mean += delta / len;
            let delta2 = shifted - mean;
            m2 += delta * delta2;
            out[i] = clamp_variance(m2 / len).sqrt();
        }
    }

    if n < window {
        return;
    }

    // First full window: SIMD shifted two-pass `(mean, m2)`.
    if !values[window - 1].is_finite() {
        nonfinite_count += 1;
    }
    let w_f = window as f64;
    if nonfinite_count > 0 {
        mean = f64::NAN;
        m2 = f64::NAN;
        out[window - 1] = f64::NAN;
    } else {
        (mean, m2) = shifted_mean_and_m2(&values[..window]);
        out[window - 1] = clamp_variance(m2 / w_f).sqrt();
    }

    // Steady state: sliding Welford swap with drift/cancellation/non-finite resync.
    let resync_interval = window.max(64);
    let mut ops_since_recompute = 0usize;
    for i in window..n {
        let inc = values[i];
        let dec = values[i - window];

        if !dec.is_finite() {
            nonfinite_count -= 1;
        }
        if !inc.is_finite() {
            nonfinite_count += 1;
        }

        if nonfinite_count > 0 {
            mean = f64::NAN;
            m2 = f64::NAN;
            out[i] = f64::NAN;
            continue;
        }

        if !mean.is_finite() || !m2.is_finite() {
            anchor = values[i + 1 - window];
            (mean, m2) = shifted_mean_and_m2(&values[i + 1 - window..=i]);
            ops_since_recompute = 0;
        } else {
            let old_mean = mean;
            let old_m2 = m2;
            mean = old_mean + (inc - dec) / w_f;
            m2 = old_m2 + (inc - dec) * (((inc - anchor) - mean) + ((dec - anchor) - old_mean));
            ops_since_recompute += 1;
            if m2 < 0.0
                || !m2.is_finite()
                || (old_m2 > 0.0 && m2 < 0.25 * old_m2)
                || ops_since_recompute >= resync_interval
            {
                anchor = values[i + 1 - window];
                (mean, m2) = shifted_mean_and_m2(&values[i + 1 - window..=i]);
                ops_since_recompute = 0;
            }
        }
        out[i] = clamp_variance(m2 / w_f).sqrt();
    }
}

#[cfg(test)]
pub(crate) fn rolling_mean_scalar(values: &[f64], window: usize) -> Vec<f64> {
    let n = values.len();
    let mut out = vec![0.0; n];
    for i in 0..n {
        let start = (i + 1).saturating_sub(window);
        let slice = &values[start..=i];
        let s: f64 = slice.iter().sum();
        out[i] = s / slice.len() as f64;
    }
    out
}

#[cfg(test)]
pub(crate) fn rolling_std_scalar(values: &[f64], window: usize) -> Vec<f64> {
    use super::reductions::variance_scalar;
    let n = values.len();
    let mut out = vec![0.0; n];
    for i in 0..n {
        let start = (i + 1).saturating_sub(window);
        let slice = &values[start..=i];
        out[i] = clamp_variance(variance_scalar(slice)).sqrt();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_slice_eq(a: &[f64], b: &[f64], rel: f64, abs: f64) {
        assert_eq!(a.len(), b.len());
        for (i, (&x, &y)) in a.iter().zip(b.iter()).enumerate() {
            let diff = (x - y).abs();
            let tol = abs.max(rel * x.abs().max(y.abs()));
            assert!(
                diff <= tol,
                "mismatch at index {}: simd={} scalar={} diff={}",
                i,
                x,
                y,
                diff
            );
        }
    }

    #[test]
    fn rolling_mean_known() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0];
        // window=3:
        // i=0: mean(1) = 1
        // i=1: mean(1,2) = 1.5
        // i=2: mean(1,2,3) = 2
        // i=3: mean(2,3,4) = 3
        // i=4: mean(3,4,5) = 4
        let out = rolling_mean(&v, 3);
        let expected = [1.0, 1.5, 2.0, 3.0, 4.0];
        for (a, b) in out.iter().zip(expected.iter()) {
            assert!((a - b).abs() < 1e-12);
        }
    }

    #[test]
    fn rolling_mean_parity() {
        for n in [0, 1, 3, 4, 5, 8, 16, 100, 1000, 5000] {
            let values: Vec<f64> = (0..n)
                .map(|i| ((i as f64) * 0.7).sin() * 100.0 + 50.0)
                .collect();
            for w in [1, 2, 3, 4, 5, 8, 32] {
                let s = rolling_mean_scalar(&values, w);
                let v = rolling_mean(&values, w);
                approx_slice_eq(&v, &s, 1e-10, 1e-9);
            }
        }
    }

    #[test]
    fn rolling_std_parity() {
        for n in [0, 1, 3, 4, 5, 8, 16, 100, 1000, 5000] {
            let values: Vec<f64> = (0..n)
                .map(|i| ((i as f64) * 0.31).cos() * 20.0 + 100.0)
                .collect();
            for w in [1, 2, 3, 4, 5, 8, 32] {
                let s = rolling_std_scalar(&values, w);
                let v = rolling_std(&values, w);
                approx_slice_eq(&v, &s, 1e-8, 1e-8);
            }
        }
    }

    #[test]
    fn rolling_std_window_one_is_zero() {
        let v = [5.0, 9.0, 1.0, 100.0];
        let out = rolling_std(&v, 1);
        for x in out {
            assert!(x.abs() < 1e-12);
        }
    }

    #[test]
    fn rolling_std_preserves_nan() {
        let out = rolling_std(&[10.0, f64::NAN], 2);
        assert_eq!(out[0], 0.0);
        assert!(out[1].is_nan(), "expected NaN, got {}", out[1]);
    }

    #[test]
    fn rolling_mean_and_std_recover_after_nan_and_inf_exit_window() {
        for special in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let values = [10.0, special, 20.0, 30.0, 40.0, 50.0];
            for w in [1, 2, 3] {
                let means = rolling_mean(&values, w);
                let stds = rolling_std(&values, w);
                // Once index >= 1 + w, `special` at index 1 has left the window.
                for i in (1 + w)..values.len() {
                    let slice = &values[i + 1 - w..=i];
                    let expected_mean = slice.iter().sum::<f64>() / w as f64;
                    let expected_std = super::super::reductions::std_dev(slice);
                    assert!(
                        (means[i] - expected_mean).abs() < 1e-12,
                        "mean recovery failed (special={special}, w={w}, i={i}): got {} expected {}",
                        means[i],
                        expected_mean
                    );
                    assert!(
                        (stds[i] - expected_std).abs() < 1e-12,
                        "std recovery failed (special={special}, w={w}, i={i}): got {} expected {}",
                        stds[i],
                        expected_std
                    );
                }
            }
        }
    }

    #[test]
    fn rolling_mean_and_std_handle_large_offsets_and_outlier_eviction() {
        let base = 1e9;
        let offset_vals = [
            base + 1.0,
            base + 2.0,
            base + 3.0,
            base + 4.0,
            base + 5.0,
            base + 6.0,
        ];
        let stds = rolling_std(&offset_vals, 4);
        for &sd in &stds[3..] {
            assert!(
                (sd - 1.25_f64.sqrt()).abs() < 1e-10,
                "expected {}, got {sd}",
                1.25_f64.sqrt()
            );
        }

        // Outlier 1e16 enters and leaves a 3-element window; trailing flat 1.0s recover exactly.
        let outlier = [1e16, 1.0, 1.0, 1.0, 1.0];
        let m = rolling_mean(&outlier, 3);
        let s = rolling_std(&outlier, 3);
        assert_eq!(m[3], 1.0);
        assert_eq!(m[4], 1.0);
        assert_eq!(s[3], 0.0);
        assert_eq!(s[4], 0.0);
    }

    #[test]
    #[should_panic(expected = "window must be >= 1")]
    fn rolling_mean_window_zero_panics() {
        let v = [1.0, 2.0];
        let mut out = [0.0; 2];
        rolling_mean_into(&v, 0, &mut out);
    }
}
