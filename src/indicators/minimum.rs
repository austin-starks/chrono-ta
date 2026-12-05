use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::errors::Result;
use crate::indicators::{duration_nanos, timestamp_nanos, AdaptiveTimeDetector};
use crate::{Next, NextBatch, Reset};
use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Rolling minimum over a half-open elapsed-time window `(t - duration, t]`.
///
/// Observations at or older than `t - duration` expire before the minimum is
/// computed (matching [`Maximum`](crate::indicators::Maximum),
/// [`SimpleMovingAverage`](crate::indicators::SimpleMovingAverage), and
/// [`StandardDeviation`](crate::indicators::StandardDeviation)).
///
/// If any active observation in the window is `NaN`, [`Next::next`] returns
/// `NaN` until all `NaN` observations expire or are replaced in the same bucket,
/// after which exact finite minima resume automatically.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct Minimum {
    duration: Duration,
    window: VecDeque<(DateTime<Utc>, f64)>,
    /// Nanosecond timestamps mirroring `window`. This transient cache removes
    /// repeated `DateTime` conversion from the no-expiry hot path without
    /// changing the serialized indicator state.
    #[cfg_attr(feature = "serde", serde(skip))]
    window_nanos: VecDeque<i128>,
    detector: AdaptiveTimeDetector,
    /// Cached nanosecond form of `duration` (computed once on first use)
    /// so `next()` skips repeated conversions. Not serialized; lazily
    /// recomputed after deserialization.
    #[cfg_attr(feature = "serde", serde(skip))]
    cached_window: Option<i128>,
    /// Monotonic-increasing candidate deque over the non-`NaN` *sealed* points
    /// (every point except the current/newest): entries run in increasing time
    /// (front oldest) and strictly increasing value, so `front()` is the min
    /// over the sealed points. Combined with the current point it gives the
    /// window min in O(1) amortized instead of an O(window) scan. Transient —
    /// rebuilt defensively after a deserialize. Never a persisted contract.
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

impl Minimum {
    pub fn get_window(&self) -> VecDeque<(DateTime<Utc>, f64)> {
        self.window.clone()
    }

    pub fn new(duration: Duration) -> Result<Self> {
        // Change: Check for zero duration (std::time::Duration can't be negative)
        if duration.as_secs() == 0 && duration.subsec_nanos() == 0 {
            return Err(crate::errors::TaError::InvalidParameter);
        }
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

    /// Authoritative O(window) scan. Kept as the correctness oracle for the
    /// `debug_assert` in `next()`; compiled out of release builds.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    fn find_min_value(&self) -> f64 {
        let mut min = f64::INFINITY;
        for &(_, val) in &self.window {
            if val.is_nan() {
                return f64::NAN;
            }
            min = min.min(val);
        }
        min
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
            while self.mono.back().is_some_and(|&(_, bv)| bv >= value) {
                self.mono.pop_back();
            }
            self.mono.push_back((eff_nanos, value));
        }
        self.transients_synced = true;
    }

    fn remove_old(&mut self, current_nanos: i128) {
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
        // `<=` predicate matching `Maximum`); `mono` is time-ordered front-oldest.
        while self
            .mono
            .front()
            .is_some_and(|&(timestamp_nanos, _)| timestamp_nanos <= cutoff_nanos)
        {
            self.mono.pop_front();
        }
    }
}

impl Next<f64> for Minimum {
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
        self.remove_old(ts_nanos);

        if should_replace {
            // Same bucket: drop the current (newest) point. It is `window.back()`
            // and is deliberately NOT in `mono` (which holds only sealed points),
            // so there is no candidate-deque surgery to do — the O(1) hot path.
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
                while self.mono.back().is_some_and(|&(_, bv)| bv >= sealed_value) {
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

        // O(1) min = min(best sealed candidate, current point), preserving `NaN`
        // while any `NaN` remains inside the active window.
        let min = if self.nan_count > 0 {
            f64::NAN
        } else {
            match (self.mono.front(), self.window.back()) {
                (Some(&(_, s)), Some(&(_, c))) => s.min(c),
                (None, Some(&(_, c))) => c,
                (Some(&(_, s)), None) => s,
                (None, None) => f64::INFINITY,
            }
        };
        debug_assert!(
            {
                let expected = self.find_min_value();
                (min.is_nan() && expected.is_nan()) || min == expected
            },
            "monotonic min desynced from window scan: got {}, expected {}",
            min,
            self.find_min_value()
        );
        min
    }
}

impl NextBatch<f64> for Minimum {}

impl Reset for Minimum {
    fn reset(&mut self) {
        self.window.clear();
        self.window_nanos.clear();
        self.mono.clear();
        self.nan_count = 0;
        self.transients_synced = true;
        self.detector.reset();
    }
}

impl Default for Minimum {
    fn default() -> Self {
        // Change: Use Duration::from_secs for 14 days
        Self::new(Duration::from_secs(14 * 24 * 60 * 60)).unwrap()
    }
}

impl fmt::Display for Minimum {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let secs = self.duration.as_secs();
        let days = secs / 86400;
        if days > 0 && secs.is_multiple_of(86400) {
            write!(f, "MIN({} days)", days)
        } else {
            write!(f, "MIN({}s)", secs)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    // Helper function to create a DateTime<Utc> from a date string for testing
    fn datetime(s: &str) -> DateTime<Utc> {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
            .unwrap()
            .and_utc()
    }

    #[test]
    fn test_new() {
        // Change: Use std::time::Duration constructors
        assert!(Minimum::new(Duration::from_secs(0)).is_err());
        assert!(Minimum::new(Duration::from_secs(86400)).is_ok()); // 1 day
    }

    #[test]
    fn test_next() {
        let duration = Duration::from_secs(2 * 86400); // 2 days
        let mut min = Minimum::new(duration).unwrap();

        assert_eq!(min.next((datetime("2023-01-01 00:00:00"), 4.0)), 4.0);
        assert_eq!(min.next((datetime("2023-01-02 00:00:00"), 1.2)), 1.2);
        assert_eq!(min.next((datetime("2023-01-03 00:00:00"), 5.0)), 1.2);
        // Half-open (t - 2d, t]: on Jan 4, Jan 2 (<= Jan 2) has expired, leaving [5.0, 3.0].
        assert_eq!(min.next((datetime("2023-01-04 00:00:00"), 3.0)), 3.0);
        assert_eq!(min.next((datetime("2023-01-05 00:00:00"), 4.0)), 3.0);
        assert_eq!(min.next((datetime("2023-01-06 00:00:00"), 6.0)), 4.0);
        assert_eq!(min.next((datetime("2023-01-07 00:00:00"), 7.0)), 6.0);
        assert_eq!(min.next((datetime("2023-01-08 00:00:00"), 8.0)), 7.0);
        assert_eq!(min.next((datetime("2023-01-09 00:00:00"), -9.0)), -9.0);
        assert_eq!(min.next((datetime("2023-01-10 00:00:00"), 0.0)), -9.0);
    }

    #[test]
    fn test_reset() {
        let duration = Duration::from_secs(10 * 86400); // 10 days
        let mut min = Minimum::new(duration).unwrap();

        assert_eq!(min.next((datetime("2023-01-01 00:00:00"), 5.0)), 5.0);
        assert_eq!(min.next((datetime("2023-01-02 00:00:00"), 7.0)), 5.0);

        min.reset();
        assert_eq!(min.next((datetime("2023-01-03 00:00:00"), 8.0)), 8.0);
    }

    #[test]
    fn test_default() {
        let _ = Minimum::default();
    }

    #[test]
    fn test_display() {
        let indicator = Minimum::new(Duration::from_secs(10 * 86400)).unwrap(); // 10 days
        assert_eq!(format!("{}", indicator), "MIN(10 days)");
        let intraday = Minimum::new(Duration::from_secs(3600)).unwrap();
        assert_eq!(format!("{}", intraday), "MIN(3600s)");
        let mixed = Minimum::new(Duration::from_secs(90_000)).unwrap();
        assert_eq!(format!("{}", mixed), "MIN(90000s)");
    }

    // Deterministic LCG so the property tests are reproducible without a dev-dep.
    fn lcg(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state >> 33
    }

    /// The O(1) monotonic path must equal the O(window) scan for every call.
    /// `next()` already `debug_assert`s `min == find_min_value()` each step, so
    /// varied/adversarial sequences make that scan oracle validate the fast path
    /// across eviction, same-bucket replacement, large windows, equal values, runs.
    #[test]
    fn monotonic_matches_scan_over_random_sequences() {
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        for &secs in &[2u64, 3600, 86_400, 7 * 86_400] {
            let mut min = Minimum::new(Duration::from_secs(secs)).unwrap();
            let mut t = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();
            for _ in 0..1500 {
                let step = (lcg(&mut state) % (secs * 2 + 1)) as i64;
                t += chrono::Duration::seconds(step);
                let v = (lcg(&mut state) % 20_000) as f64 / 100.0 - 100.0; // [-100,100)
                let _ = min.next((t, v)); // internal debug_assert is the oracle
            }
        }
    }

    /// Windows with >500 observations must retain every in-window point without
    /// silently subsampling or dropping interior troughs.
    #[test]
    fn large_window_preserves_exact_minimum_without_subsampling() {
        // 3-year daily window with 756 daily bars and a single trough at bar 200.
        let mut daily_min = Minimum::new(Duration::from_secs(3 * 365 * 86_400)).unwrap();
        let start = Utc.with_ymd_and_hms(2022, 1, 1, 21, 0, 0).unwrap();
        let mut got = 0.0;
        for i in 0..756i64 {
            let v = if i == 200 {
                1.0
            } else {
                100.0 + (i % 10) as f64
            };
            got = daily_min.next((start + chrono::Duration::days(i), v));
        }
        assert_eq!(daily_min.get_window().len(), 756);
        assert_eq!(got, 1.0);

        // Exact tracking over 900 scattered in-window points (also verifies
        // the O(1) monotonic deque against the debug_assert scan oracle).
        let mut min = Minimum::new(Duration::from_secs(1_000_000 * 86_400)).unwrap();
        let mut true_running_min = f64::INFINITY;
        for i in 0..900i64 {
            let v = ((i.wrapping_mul(2_654_435_761)) % 1000) as f64;
            true_running_min = true_running_min.min(v);
            let got = min.next((start + chrono::Duration::days(i), v));
            assert_eq!(got, true_running_min);
        }
        assert_eq!(min.get_window().len(), 900);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn transient_timestamp_cache_preserves_serialized_contract_and_resume() {
        #[derive(serde::Serialize)]
        struct LegacyMinimum<'a> {
            duration: &'a Duration,
            window: &'a VecDeque<(DateTime<Utc>, f64)>,
            detector: &'a AdaptiveTimeDetector,
        }

        let duration = Duration::from_secs(7 * 86_400);
        let start = Utc.with_ymd_and_hms(2024, 1, 2, 9, 30, 0).unwrap();
        let mut uninterrupted = Minimum::new(duration).unwrap();
        for (offset, value) in [(0, 100.0), (30, 95.0), (390, 101.0), (1_440, 102.0)] {
            uninterrupted.next((start + chrono::Duration::minutes(offset), value));
        }

        let legacy_bytes = bincode::serialize(&LegacyMinimum {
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

        let mut resumed: Minimum = bincode::deserialize(&legacy_bytes).unwrap();
        assert!(resumed.window_nanos.is_empty());
        assert!(resumed.mono.is_empty());
        let next = (start + chrono::Duration::minutes(1_500), 90.0);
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
        let mut min = Minimum::new(Duration::from_secs(2 * 86_400)).unwrap();

        assert_eq!(min.next((start, 10.0)), 10.0);
        assert!(min
            .next((start + chrono::Duration::days(1), f64::NAN))
            .is_nan());
        assert!(min.next((start + chrono::Duration::days(2), 20.0)).is_nan());
        // Day 3 expires day 1's NaN (<= cutoff), leaving [20.0, 25.0] -> 20.0.
        assert_eq!(min.next((start + chrono::Duration::days(3), 25.0)), 20.0);

        // Same-bucket replacement of NaN recovers immediately.
        assert!(min
            .next((start + chrono::Duration::days(4), f64::NAN))
            .is_nan());
        assert_eq!(
            min.next((
                start + chrono::Duration::days(4) + chrono::Duration::hours(1),
                30.0
            )),
            25.0
        );

        // Infinities work monotonically and recover when expired.
        assert_eq!(
            min.next((start + chrono::Duration::days(5), f64::NEG_INFINITY)),
            f64::NEG_INFINITY
        );
        assert_eq!(
            min.next((start + chrono::Duration::days(6), 7.0)),
            f64::NEG_INFINITY
        );
        assert_eq!(min.next((start + chrono::Duration::days(7), 12.0)), 7.0);
    }

    #[test]
    fn monotonic_matches_scan_with_nan_and_inf_injections() {
        let mut state: u64 = 0x517C_C1B7_2722_0A95;
        let mut min = Minimum::new(Duration::from_secs(5)).unwrap();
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
            let _ = min.next((t, v)); // internal debug_assert verifies against find_min_value()
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_round_trip_with_active_nan_recovers_cleanly() {
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 21, 0, 0).unwrap();
        let mut min = Minimum::new(Duration::from_secs(2 * 86_400)).unwrap();
        min.next((start, 10.0));
        assert!(min
            .next((start + chrono::Duration::days(1), f64::NAN))
            .is_nan());

        let bytes = bincode::serialize(&min).unwrap();
        let mut restored: Minimum = bincode::deserialize(&bytes).unwrap();
        assert!(restored
            .next((start + chrono::Duration::days(2), 5.0))
            .is_nan());
        assert_eq!(
            restored.next((start + chrono::Duration::days(3), 12.0)),
            5.0
        );
    }
}
