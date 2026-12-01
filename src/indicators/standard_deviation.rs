use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::errors::Result;
use crate::indicators::{duration_nanos, timestamp_nanos, AdaptiveTimeDetector};
use crate::{Next, NextBatch, Reset};
use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[doc(alias = "SD")]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct StandardDeviation {
    duration: Duration,
    window: VecDeque<(DateTime<Utc>, f64)>,
    detector: AdaptiveTimeDetector,
    /// Cached nanosecond form of `duration` (computed once on first use)
    /// so `next()` skips repeated conversions. Not serialized; lazily
    /// recomputed after deserialization.
    #[cfg_attr(feature = "serde", serde(skip))]
    cached_window: Option<i128>,
    /// Running mean maintained with Welford updates and periodic drift-guarded
    /// two-pass recomputation from `window`. Transient; rebuilt after deserialize.
    #[cfg_attr(feature = "serde", serde(skip))]
    mean: f64,
    /// Running sum of squared deviations from `mean` (`M2 = sum((x - mean)^2)`).
    /// Transient; rebuilt after deserialize.
    #[cfg_attr(feature = "serde", serde(skip))]
    m2: f64,
    /// Number of eviction/replacement mutations since the last exact recompute.
    #[cfg_attr(feature = "serde", serde(skip))]
    ops_since_recompute: usize,
    /// False after deserialization until `mean` and `m2` have been rebuilt from `window`.
    #[cfg_attr(feature = "serde", serde(skip))]
    stats_synced: bool,
}

impl StandardDeviation {
    pub fn get_window(&self) -> VecDeque<(DateTime<Utc>, f64)> {
        self.window.clone()
    }

    pub fn new(duration: Duration) -> Result<Self> {
        // std::time::Duration can't be negative, so just check if it's zero
        if duration.as_secs() == 0 && duration.subsec_nanos() == 0 {
            return Err(crate::errors::TaError::InvalidParameter);
        }
        Ok(Self {
            duration,
            window: VecDeque::new(),
            detector: AdaptiveTimeDetector::new(duration),
            cached_window: None,
            mean: 0.0,
            m2: 0.0,
            ops_since_recompute: 0,
            stats_synced: true,
        })
    }

    /// Current arithmetic mean of the observations in the window (`0.0` if empty).
    pub(crate) fn mean(&self) -> f64 {
        if self.window.is_empty() {
            return 0.0;
        }
        if self.stats_synced {
            self.mean
        } else {
            let anchor = self.window[0].1;
            let shifted_sum: f64 = self.window.iter().map(|&(_, v)| v - anchor).sum();
            anchor + shifted_sum / self.window.len() as f64
        }
    }

    /// Recomputes `mean` and `m2` directly from `self.window` using a shifted
    /// two-pass formula. Shifting by `window[0]` gives exact `0.0` on constant
    /// series (such as repeated `0.1` or `100.10`) and avoids catastrophic
    /// cancellation when values share a large offset.
    fn recompute_stats(&mut self) {
        let n = self.window.len();
        if n == 0 {
            self.mean = 0.0;
            self.m2 = 0.0;
        } else {
            let n_f = n as f64;
            let anchor = self.window[0].1;
            let shifted_sum: f64 = self.window.iter().map(|&(_, v)| v - anchor).sum();
            let mean = anchor + shifted_sum / n_f;
            let m2: f64 = self
                .window
                .iter()
                .map(|&(_, v)| {
                    let d = v - mean;
                    d * d
                })
                .sum();
            self.mean = mean;
            self.m2 = if m2.is_finite() { m2.max(0.0) } else { m2 };
        }
        self.ops_since_recompute = 0;
        self.stats_synced = true;
    }

    fn welford_add(&mut self, value: f64) {
        let n = self.window.len();
        if n == 1 {
            self.mean = value;
            self.m2 = 0.0;
        } else {
            let delta = value - self.mean;
            self.mean += delta / n as f64;
            let delta2 = value - self.mean;
            self.m2 += delta * delta2;
        }
    }

    /// Updates `(mean, m2)` after `old_value` has been popped from `self.window`.
    /// Returns `true` if cancellation or non-finite state requires an exact recompute.
    fn welford_remove(&mut self, old_value: f64) -> bool {
        let n = self.window.len();
        if n == 0 {
            self.mean = 0.0;
            self.m2 = 0.0;
            self.ops_since_recompute = 0;
            false
        } else if n == 1 {
            self.mean = self.window[0].1;
            self.m2 = 0.0;
            self.ops_since_recompute = 0;
            false
        } else {
            let old_m2 = self.m2;
            let delta = old_value - self.mean;
            self.mean -= delta / n as f64;
            let delta2 = old_value - self.mean;
            self.m2 -= delta * delta2;
            self.ops_since_recompute += 1;
            self.m2 < 0.0 || !self.m2.is_finite() || (old_m2 > 0.0 && self.m2 < 0.25 * old_m2)
        }
    }

    // Helper method to remove old data points
    fn remove_old_data(&mut self, current_time: DateTime<Utc>) -> bool {
        let dur_nanos = *self
            .cached_window
            .get_or_insert_with(|| duration_nanos(self.duration));
        let cutoff_nanos = timestamp_nanos(current_time).saturating_sub(dur_nanos);
        let mut need_recompute = false;
        while self
            .window
            .front()
            .is_some_and(|&(time, _)| timestamp_nanos(time) <= cutoff_nanos)
        {
            if let Some((_, old_value)) = self.window.pop_front() {
                need_recompute |= self.welford_remove(old_value);
            }
        }
        need_recompute
    }
}

impl Next<f64> for StandardDeviation {
    type Output = f64;
    fn next(&mut self, input: (DateTime<Utc>, f64)) -> Self::Output {
        let (timestamp, value) = input;

        if !self.stats_synced {
            self.recompute_stats();
        }

        // Check if we should replace the last value (same time bucket)
        let should_replace = self.detector.should_replace(timestamp);

        // ALWAYS remove old data first, regardless of replace/add
        let mut need_recompute = self.remove_old_data(timestamp);

        if should_replace && !self.window.is_empty() {
            // Replace the last value in the same time bucket
            if let Some((_, old_value)) = self.window.pop_back() {
                need_recompute |= self.welford_remove(old_value);
            }
        }

        // Add new value to the window
        self.window.push_back((timestamp, value));
        self.welford_add(value);

        // Recompute from the exact window on cancellation/drift or every
        // `max(window.len(), 64)` removal/replacement ops (amortized O(1)).
        if need_recompute
            || self.m2 < 0.0
            || !self.m2.is_finite()
            || self.ops_since_recompute >= self.window.len().max(64)
        {
            self.recompute_stats();
        }

        // Calculate the population standard deviation
        let n = self.window.len();
        if n == 0 {
            0.0
        } else if n == 1 {
            if self.mean.is_finite() {
                0.0
            } else {
                f64::NAN
            }
        } else {
            let variance = self.m2 / n as f64;
            let clamped = if variance.is_finite() {
                variance.max(0.0)
            } else {
                variance
            };
            clamped.sqrt()
        }
    }
}

impl NextBatch<f64> for StandardDeviation {}

impl Reset for StandardDeviation {
    fn reset(&mut self) {
        self.window.clear();
        self.mean = 0.0;
        self.m2 = 0.0;
        self.ops_since_recompute = 0;
        self.stats_synced = true;
        self.detector.reset();
    }
}

impl Default for StandardDeviation {
    fn default() -> Self {
        // Use std::time::Duration constructor
        Self::new(Duration::from_secs(14 * 24 * 60 * 60)).unwrap() // 14 days in seconds
    }
}

impl fmt::Display for StandardDeviation {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Use as_secs() instead of Debug format
        write!(f, "SD({}s)", self.duration.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use crate::test_helper::round;

    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn test_new() {
        assert!(StandardDeviation::new(Duration::from_secs(0)).is_err());
        assert!(StandardDeviation::new(Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn test_next() {
        let duration = Duration::from_secs(4);
        let mut sd = StandardDeviation::new(duration).unwrap();
        let now = Utc::now();
        // Use chrono::Duration for adding to DateTime
        assert_eq!(sd.next((now + chrono::Duration::seconds(1), 10.0)), 0.0);
        assert_eq!(sd.next((now + chrono::Duration::seconds(2), 20.0)), 5.0);
        assert_eq!(
            round(sd.next((now + chrono::Duration::seconds(3), 30.0))),
            8.165
        );
        assert_eq!(
            round(sd.next((now + chrono::Duration::seconds(4), 20.0))),
            7.071
        );
        assert_eq!(
            round(sd.next((now + chrono::Duration::seconds(5), 10.0))),
            7.071
        );
        assert_eq!(
            round(sd.next((now + chrono::Duration::seconds(6), 100.0))),
            35.355
        );
    }

    #[test]
    fn test_reset() {
        let duration = Duration::from_secs(4);
        let mut sd = StandardDeviation::new(duration).unwrap();
        let now = Utc::now();
        assert_eq!(sd.next((now, 10.0)), 0.0);
        assert_eq!(sd.next((now + chrono::Duration::seconds(1), 20.0)), 5.0);
        assert_eq!(
            round(sd.next((now + chrono::Duration::seconds(2), 30.0))),
            8.165
        );

        sd.reset();
        assert_eq!(sd.next((now + chrono::Duration::seconds(3), 20.0)), 0.0);
    }

    #[test]
    fn test_default() {
        let _sd = StandardDeviation::default();
    }

    #[test]
    fn test_display() {
        let indicator = StandardDeviation::new(Duration::from_secs(7)).unwrap();
        assert_eq!(format!("{}", indicator), "SD(7s)");
    }

    #[test]
    fn test_flat_series_never_nan() {
        // 5 consecutive 1-minute observations of 100.10 previously produced NaN
        // on the 5th observation due to floating-point cancellation in sum_sq - sum*mean.
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let mut sd_hour = StandardDeviation::new(Duration::from_secs(3600)).unwrap();
        for i in 0..5 {
            let v = sd_hour.next((base + chrono::Duration::minutes(i), 100.10));
            assert_eq!(v, 0.0, "step {i}: expected 0.0, got {v}");
        }

        // 3 consecutive observations of 0.1 previously produced negative variance (-1.16e-18) -> NaN.
        let mut sd_short = StandardDeviation::new(Duration::from_secs(3600)).unwrap();
        for i in 0..3 {
            let v = sd_short.next((base + chrono::Duration::minutes(i), 0.1));
            assert_eq!(v, 0.0, "step {i}: expected 0.0, got {v}");
        }
    }

    #[test]
    fn test_outlier_eviction_recovers_exact_zero_on_flat_tail() {
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let mut sd = StandardDeviation::new(Duration::from_secs(5 * 60)).unwrap();
        // Huge outlier enters, then 5 flat observations of 100.10 evict it.
        sd.next((base, 1e8));
        for i in 1..=6 {
            let v = sd.next((base + chrono::Duration::minutes(i), 100.10));
            assert!(v.is_finite(), "step {i}: got non-finite {v}");
        }
        // At minute 6, minute 0 (1e8) has expired; window contains only 100.10.
        let v = sd.next((base + chrono::Duration::minutes(7), 100.10));
        assert_eq!(v, 0.0);
    }

    #[test]
    fn test_large_window_does_not_subsample() {
        // 600 one-minute bars inside a 10-hour window must all be retained.
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 10, 0, 0).unwrap();
        let mut sd = StandardDeviation::new(Duration::from_secs(10 * 3600)).unwrap();
        let mut values = Vec::with_capacity(600);
        let mut got = 0.0;
        for i in 0..600i64 {
            let v = if i == 200 { 1000.0 } else { 100.0 };
            values.push(v);
            got = sd.next((base + chrono::Duration::minutes(i), v));
        }
        assert_eq!(sd.get_window().len(), 600);
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let expected =
            (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64).sqrt();
        assert!(
            (got - expected).abs() < 1e-10,
            "got {got}, expected {expected}"
        );
    }

    #[test]
    fn test_nan_is_preserved_and_recovers_after_expiry() {
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 21, 0, 0).unwrap();
        // 2-day window: observations at day 0 and day 1 coexist; day 3 expires day 1.
        let mut sd = StandardDeviation::new(Duration::from_secs(2 * 86_400)).unwrap();

        assert_eq!(sd.next((base, 10.0)), 0.0);
        // NaN in the window must produce NaN, not be clamped to 0.0.
        let with_nan = sd.next((base + chrono::Duration::days(1), f64::NAN));
        assert!(with_nan.is_nan(), "expected NaN, got {with_nan}");

        // While NaN is still inside the 2-day window, output stays NaN.
        let still_nan = sd.next((base + chrono::Duration::days(2), 20.0));
        assert!(still_nan.is_nan(), "expected NaN, got {still_nan}");

        // On day 3, day 1 (NaN) expires (<= cutoff), leaving [20.0, 30.0] -> sd = 5.0.
        let recovered = sd.next((base + chrono::Duration::days(3), 30.0));
        assert_eq!(recovered, 5.0);

        // Single-element NaN window also returns NaN, and same-bucket replacement recovers.
        let mut single = StandardDeviation::new(Duration::from_secs(2 * 86_400)).unwrap();
        assert!(single.next((base, f64::NAN)).is_nan());
        assert_eq!(single.next((base + chrono::Duration::hours(1), 42.0)), 0.0);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn test_serde_round_trip_continues_accurately() {
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let mut sd = StandardDeviation::new(Duration::from_secs(3600)).unwrap();
        for (i, v) in [(0, 10.0), (1, 20.0), (2, 30.0)] {
            sd.next((base + chrono::Duration::minutes(i), v));
        }
        let bytes = bincode::serialize(&sd).unwrap();
        let mut restored: StandardDeviation = bincode::deserialize(&bytes).unwrap();
        let expected = sd.next((base + chrono::Duration::minutes(3), 25.0));
        let actual = restored.next((base + chrono::Duration::minutes(3), 25.0));
        assert!((actual - expected).abs() < 1e-12);
    }
}
