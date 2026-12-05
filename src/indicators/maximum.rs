use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::errors::{Result, TaError};
use crate::indicators::{duration_nanos, timestamp_nanos, AdaptiveTimeDetector};
use crate::{Next, NextBatch, Reset};
use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Rolling maximum over a half-open elapsed-time window `(t - duration, t]`.
///
/// Observations at or older than `t - duration` expire before the maximum is
/// computed (matching [`Minimum`](crate::indicators::Minimum),
/// [`SimpleMovingAverage`](crate::indicators::SimpleMovingAverage), and
/// [`StandardDeviation`](crate::indicators::StandardDeviation)).
///
/// If any active observation in the window is `NaN`, [`Next::next`] returns
/// `NaN` until all `NaN` observations expire or are replaced in the same bucket,
/// after which exact finite maxima resume automatically.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct Maximum {
    duration: Duration,
    window: VecDeque<(DateTime<Utc>, f64)>,
    /// Nanosecond timestamps mirroring `window`. Keeping them beside the
    /// authoritative serialized `DateTime`s avoids converting the oldest
    /// point on every observation merely to discover that nothing expired.
    /// Transient so the serialized indicator contract remains unchanged.
    #[cfg_attr(feature = "serde", serde(skip))]
    window_nanos: VecDeque<i128>,
    detector: AdaptiveTimeDetector,
    /// Cached nanosecond form of `duration` (computed once on first use)
    /// so `next()` skips repeated conversions. Not serialized; lazily
    /// recomputed after deserialization.
    #[cfg_attr(feature = "serde", serde(skip))]
    cached_window: Option<i128>,
    /// Monotonic-decreasing candidate deque mirroring non-`NaN` sealed points
    /// in `window`: entries run in increasing time (front oldest) and strictly
    /// decreasing value, so `front()` is always the max over sealed points.
    /// Lets `next()` read the max in O(1) amortized instead of an O(window)
    /// scan. Transient — rebuilt defensively after a deserialize.
    #[cfg_attr(feature = "serde", serde(skip))]
    mono: VecDeque<(i128, f64)>,
    /// Number of `NaN` entries currently in `window`. Transient; rebuilt after
    /// deserialization alongside `mono`.
    #[cfg_attr(feature = "serde", serde(skip))]
    nan_count: usize,
    /// False after deserialization until `window_nanos`, `mono`, and
    /// `nan_count` have been rebuilt from `window`.
    #[cfg_attr(feature = "serde", serde(skip))]
    transients_synced: bool,
}

impl Maximum {
    pub fn get_window(&self) -> VecDeque<(DateTime<Utc>, f64)> {
        self.window.clone()
    }

    pub fn new(duration: Duration) -> Result<Self> {
        // Change: Check for zero duration (std::time::Duration can't be negative)
        if duration.as_secs() == 0 && duration.subsec_nanos() == 0 {
            Err(TaError::InvalidParameter)
        } else {
            Ok(Self {
                duration,
                window: VecDeque::new(),
                window_nanos: VecDeque::new(),
                detector: AdaptiveTimeDetector::new(duration),
                cached_window: None,
                mono: VecDeque::new(),
                nan_count: 0,
                transients_synced: true,
            })
        }
    }

    /// Authoritative O(window) scan. Kept as the correctness oracle for the
    /// `debug_assert` in `next()`; compiled out of release builds.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    fn find_max_value(&self) -> f64 {
        let mut max = f64::NEG_INFINITY;
        for &(_, val) in &self.window {
            if val.is_nan() {
                return f64::NAN;
            }
            max = max.max(val);
        }
        max
    }

    /// Rebuild `window_nanos`, `mono`, and `nan_count` from `window` in O(n).
    /// Called defensively after a deserialize, where transient fields default
    /// to empty/false while `window` is populated.
    fn rebuild_transients(&mut self) {
        self.window_nanos.clear();
        self.mono.clear();
        self.nan_count = 0;
        let sealed_len = self.window.len().saturating_sub(1);
        let mut max_ts = i128::MIN;
        for (index, &(timestamp, value)) in self.window.iter().enumerate() {
            // Effective expiry timestamp (prefix max) stays monotonically
            // non-decreasing even if `window` contains out-of-order stamps,
            // matching `window`'s front-pop expiry predicate exactly.
            let eff_nanos = max_ts.max(timestamp_nanos(timestamp));
            max_ts = eff_nanos;
            self.window_nanos.push_back(eff_nanos);
            if value.is_nan() {
                self.nan_count += 1;
                continue;
            }
            if index >= sealed_len {
                continue;
            }
            while self.mono.back().is_some_and(|&(_, bv)| bv <= value) {
                self.mono.pop_back();
            }
            self.mono.push_back((eff_nanos, value));
        }
        self.transients_synced = true;
    }

    fn remove_old_data(&mut self, current_nanos: i128) {
        let dur_nanos = *self
            .cached_window
            .get_or_insert_with(|| duration_nanos(self.duration));
        let cutoff_nanos = current_nanos.saturating_sub(dur_nanos);
        while self
            .window_nanos
            .front()
            .is_some_and(|&timestamp_nanos| timestamp_nanos <= cutoff_nanos)
        {
            if let Some((_, evicted)) = self.window.pop_front() {
                if evicted.is_nan() {
                    self.nan_count = self.nan_count.saturating_sub(1);
                }
            }
            self.window_nanos.pop_front();
        }
        // Evict the same expired points from the candidate deque (identical
        // predicate); `mono` is time-ordered front-oldest so this is O(evicted).
        while self
            .mono
            .front()
            .is_some_and(|&(timestamp_nanos, _)| timestamp_nanos <= cutoff_nanos)
        {
            self.mono.pop_front();
        }
    }
}

impl Default for Maximum {
    fn default() -> Self {
        // Change: Use Duration::from_secs for 14 days
        Self::new(Duration::from_secs(14 * 24 * 60 * 60)).unwrap()
    }
}

impl Next<f64> for Maximum {
    type Output = f64;

    fn next(&mut self, (timestamp, value): (DateTime<Utc>, f64)) -> Self::Output {
        // Resync transient state after deserialization (where `transients_synced`
        // defaults to false while `window` is populated).
        if !self.transients_synced || self.window_nanos.len() != self.window.len() {
            self.rebuild_transients();
        }

        // Check if we should replace the last value (same time bucket)
        let should_replace = self.detector.should_replace(timestamp);

        // ALWAYS remove old data first, regardless of replace/add (evicts
        // expired points from both the window and the sealed-candidate deque).
        let ts_nanos = timestamp_nanos(timestamp);
        self.remove_old_data(ts_nanos);

        if should_replace {
            // Same bucket: drop the current (newest) point. It is `window.back()`
            // and is deliberately NOT in `mono` (which holds only the *sealed*
            // points — everything except the current one), so there is no
            // candidate-deque surgery to do. This is the O(1) intraday hot path.
            if let Some((_, replaced)) = self.window.pop_back() {
                if replaced.is_nan() {
                    self.nan_count = self.nan_count.saturating_sub(1);
                }
                self.window_nanos.pop_back();
            }
        } else if let (Some(&(_, sealed_value)), Some(&sealed_nanos)) =
            (self.window.back(), self.window_nanos.back())
        {
            // New bucket: the point that was current becomes permanent. Seal it
            // into the monotonic deque now (skipping `NaN`, which is tracked via
            // `nan_count`), dropping dominated tail candidates.
            if !sealed_value.is_nan() {
                while self.mono.back().is_some_and(|&(_, bv)| bv <= sealed_value) {
                    self.mono.pop_back();
                }
                self.mono.push_back((sealed_nanos, sealed_value));
            }
        }

        // The new point becomes the current (newest) point. It stays OUT of
        // `mono` until a later new-bucket tick seals it. Maintain a monotonic
        // prefix-max expiry stamp so out-of-order timestamps never break
        // `mono` dominance or diverge from `window`'s front-pop expiry.
        let eff_nanos = self
            .window_nanos
            .back()
            .map_or(ts_nanos, |&prev| prev.max(ts_nanos));
        self.window.push_back((timestamp, value));
        self.window_nanos.push_back(eff_nanos);
        if value.is_nan() {
            self.nan_count += 1;
        }

        // O(1) max = max(best sealed candidate, current point), preserving `NaN`
        // while any `NaN` remains inside the active window.
        let max = if self.nan_count > 0 {
            f64::NAN
        } else {
            match (self.mono.front(), self.window.back()) {
                (Some(&(_, s)), Some(&(_, c))) => s.max(c),
                (None, Some(&(_, c))) => c,
                (Some(&(_, s)), None) => s,
                (None, None) => f64::NEG_INFINITY,
            }
        };
        debug_assert!(
            {
                let expected = self.find_max_value();
                (max.is_nan() && expected.is_nan()) || max == expected
            },
            "monotonic max desynced from window scan: got {}, expected {}",
            max,
            self.find_max_value()
        );
        max
    }
}

impl NextBatch<f64> for Maximum {}

impl Reset for Maximum {
    fn reset(&mut self) {
        self.window.clear();
        self.window_nanos.clear();
        self.mono.clear();
        self.nan_count = 0;
        self.transients_synced = true;
        self.detector.reset();
    }
}

impl fmt::Display for Maximum {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Change: Use as_secs() instead of num_seconds()
        write!(f, "MAX({}s)", self.duration.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_new() {
        // Change: Use std::time::Duration constructors
        assert!(Maximum::new(Duration::from_secs(0)).is_err());
        assert!(Maximum::new(Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn test_next() {
        let duration = Duration::from_secs(2);
        let mut max = Maximum::new(duration).unwrap();
        let start_time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();

        // Use chrono::Duration for date arithmetic
        assert_eq!(max.next((start_time, 4.0)), 4.0);
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(1), 1.2)),
            4.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(2), 5.0)),
            5.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(3), 3.0)),
            5.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(4), 4.0)),
            4.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(5), 0.0)),
            4.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(6), -1.0)),
            0.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(7), -2.0)),
            -1.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(8), -1.5)),
            -1.5
        );
    }

    #[test]
    fn test_reset() {
        let duration = Duration::from_secs(100);
        let mut max = Maximum::new(duration).unwrap();
        let start_time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();

        assert_eq!(max.next((start_time, 4.0)), 4.0);
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(50), 10.0)),
            10.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(100), 4.0)),
            10.0
        );

        max.reset();
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(150), 4.0)),
            4.0
        );
    }

    #[test]
    fn test_default() {
        let _ = Maximum::default();
    }

    #[test]
    fn test_display() {
        let indicator = Maximum::new(Duration::from_secs(7)).unwrap();
        assert_eq!(format!("{}", indicator), "MAX(7s)");
    }

    // Deterministic LCG so the property tests are reproducible without a dev-dep.
    fn lcg(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state >> 33
    }

    /// The O(1) monotonic path must equal the O(window) scan for every call.
    /// `next()` already `debug_assert`s `mono.front() == find_max_value()` on
    /// each step, so feeding varied/adversarial sequences here makes that scan
    /// oracle validate the fast path across eviction, same-bucket replacement,
    /// large windows (>500 points), equal values, and monotonic up/down runs.
    #[test]
    fn monotonic_matches_scan_over_random_sequences() {
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        // Mix sub-daily and multi-day windows; the detector's bucket mode and
        // thus same-bucket replacement differ across these durations.
        for &secs in &[2u64, 3600, 86_400, 7 * 86_400] {
            let mut max = Maximum::new(Duration::from_secs(secs)).unwrap();
            let mut t = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();
            for _ in 0..1500 {
                // Step 0..=2*window: 0 forces same-timestamp replaces, large
                // steps force eviction; everything between exercises the mix.
                let step = (lcg(&mut state) % (secs * 2 + 1)) as i64;
                t += chrono::Duration::seconds(step);
                let v = (lcg(&mut state) % 20_000) as f64 / 100.0 - 100.0; // [-100,100)
                let _ = max.next((t, v)); // internal debug_assert is the oracle
            }
        }
    }

    /// Windows with >500 observations must retain every in-window point without
    /// silently subsampling or dropping interior peaks.
    #[test]
    fn large_window_preserves_exact_maximum_without_subsampling() {
        // 3-year daily window (~1095 calendar days) with 756 daily bars and a
        // single peak at bar 200 (previously in the thinned middle region).
        let mut daily_max = Maximum::new(Duration::from_secs(3 * 365 * 86_400)).unwrap();
        let start = Utc.with_ymd_and_hms(2022, 1, 1, 21, 0, 0).unwrap();
        let mut got = 0.0;
        for i in 0..756i64 {
            let v = if i == 200 {
                999.0
            } else {
                100.0 + (i % 10) as f64
            };
            got = daily_max.next((start + chrono::Duration::days(i), v));
        }
        assert_eq!(daily_max.get_window().len(), 756);
        assert_eq!(got, 999.0);

        // Exact tracking over 900 scattered in-window points (also verifies
        // the O(1) monotonic deque against the debug_assert scan oracle).
        let mut max = Maximum::new(Duration::from_secs(1_000_000 * 86_400)).unwrap();
        let mut true_running_max = f64::NEG_INFINITY;
        for i in 0..900i64 {
            let v = ((i.wrapping_mul(2_654_435_761)) % 1000) as f64;
            true_running_max = true_running_max.max(v);
            let got = max.next((start + chrono::Duration::days(i), v));
            assert_eq!(got, true_running_max);
        }
        assert_eq!(max.get_window().len(), 900);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn transient_timestamp_cache_preserves_serialized_contract_and_resume() {
        #[derive(serde::Serialize)]
        struct LegacyMaximum<'a> {
            duration: &'a Duration,
            window: &'a VecDeque<(DateTime<Utc>, f64)>,
            detector: &'a AdaptiveTimeDetector,
        }

        let duration = Duration::from_secs(7 * 86_400);
        let start = Utc.with_ymd_and_hms(2024, 1, 2, 9, 30, 0).unwrap();
        let mut uninterrupted = Maximum::new(duration).unwrap();
        for (offset, value) in [(0, 100.0), (30, 105.0), (390, 101.0), (1_440, 99.0)] {
            uninterrupted.next((start + chrono::Duration::minutes(offset), value));
        }

        let legacy_bytes = bincode::serialize(&LegacyMaximum {
            duration: &uninterrupted.duration,
            window: &uninterrupted.window,
            detector: &uninterrupted.detector,
        })
        .unwrap();
        assert_eq!(
            bincode::serialize(&uninterrupted).unwrap(),
            legacy_bytes,
            "transient caches must not change persisted bytes"
        );

        let mut resumed: Maximum = bincode::deserialize(&legacy_bytes).unwrap();
        assert!(resumed.window_nanos.is_empty());
        assert!(resumed.mono.is_empty());
        let next = (start + chrono::Duration::minutes(1_500), 110.0);
        assert_eq!(resumed.next(next), uninterrupted.next(next));
        assert_eq!(resumed.get_window(), uninterrupted.get_window());
        assert_eq!(
            bincode::serialize(&resumed).unwrap(),
            bincode::serialize(&uninterrupted).unwrap()
        );
    }

    #[test]
    fn nan_is_preserved_and_recovers_after_expiry_or_replacement() {
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 21, 0, 0).unwrap();
        let mut max = Maximum::new(Duration::from_secs(2 * 86_400)).unwrap();

        assert_eq!(max.next((start, 10.0)), 10.0);
        assert!(max
            .next((start + chrono::Duration::days(1), f64::NAN))
            .is_nan());
        // Day 2 still has day 1's NaN inside the 2-day window.
        assert!(max.next((start + chrono::Duration::days(2), 20.0)).is_nan());
        // Day 3 expires day 1's NaN (<= cutoff), leaving [20.0, 15.0] -> 20.0.
        assert_eq!(max.next((start + chrono::Duration::days(3), 15.0)), 20.0);

        // Same-bucket replacement of NaN recovers immediately.
        assert!(max
            .next((start + chrono::Duration::days(4), f64::NAN))
            .is_nan());
        assert_eq!(
            max.next((
                start + chrono::Duration::days(4) + chrono::Duration::hours(1),
                12.0
            )),
            15.0
        );

        // Infinities work monotonically and recover when expired.
        assert_eq!(
            max.next((start + chrono::Duration::days(5), f64::INFINITY)),
            f64::INFINITY
        );
        assert_eq!(
            max.next((start + chrono::Duration::days(6), 7.0)),
            f64::INFINITY
        );
        assert_eq!(max.next((start + chrono::Duration::days(7), 3.0)), 7.0);
    }

    #[test]
    fn monotonic_matches_scan_with_nan_and_inf_injections() {
        let mut state: u64 = 0xD1B5_4A32_D192_ED03;
        let mut max = Maximum::new(Duration::from_secs(5)).unwrap();
        let mut t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        for _ in 0..800 {
            let step = (lcg(&mut state) % 4) as i64;
            t += chrono::Duration::seconds(step);
            let roll = lcg(&mut state) % 20;
            let v = match roll {
                0 => f64::NAN,
                1 => f64::INFINITY,
                2 => f64::NEG_INFINITY,
                _ => (lcg(&mut state) % 200) as f64 - 100.0,
            };
            let _ = max.next((t, v)); // internal debug_assert verifies against find_max_value()
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_round_trip_with_active_nan_recovers_cleanly() {
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 21, 0, 0).unwrap();
        let mut max = Maximum::new(Duration::from_secs(2 * 86_400)).unwrap();
        max.next((start, 10.0));
        assert!(max
            .next((start + chrono::Duration::days(1), f64::NAN))
            .is_nan());

        let bytes = bincode::serialize(&max).unwrap();
        let mut restored: Maximum = bincode::deserialize(&bytes).unwrap();
        assert!(restored
            .next((start + chrono::Duration::days(2), 25.0))
            .is_nan());
        assert_eq!(
            restored.next((start + chrono::Duration::days(3), 12.0)),
            25.0
        );
    }
}
