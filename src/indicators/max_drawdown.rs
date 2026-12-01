use crate::errors::{Result, TaError};
use crate::indicators::window_aggregate::{DrawdownAgg, MonoidWindow, WindowAggregate};
use crate::indicators::{duration_nanos, timestamp_nanos, AdaptiveTimeDetector};
use crate::{Next, NextBatch, Reset};
use chrono::{DateTime, Utc}; // Remove Duration from here
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fmt;
use std::time::Duration; // Change: use std::time::Duration

/// Maximum peak-to-trough percentage decline over a closed elapsed-time window
/// `[t - duration, t]`.
///
/// Defined for strictly positive price or equity series: non-positive peaks
/// (`<= 0.0`) are guarded so they do not divide by zero or invert signs into
/// bogus drawdowns. Unlike half-open `(t - duration, t]` rolling averages,
/// `MaxDrawdown` retains the boundary observation at `t - duration` (expiring
/// timestamps strictly `< t - duration`) so a decline spanning the full
/// `duration` is captured.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct MaxDrawdown {
    duration: Duration, // Now std::time::Duration
    window: VecDeque<(DateTime<Utc>, f64)>,
    detector: AdaptiveTimeDetector,
    /// Cached nanosecond form of `duration` (computed once on first use)
    /// so `next()` skips repeated conversions. Not serialized; lazily
    /// recomputed after deserialization.
    #[cfg_attr(feature = "serde", serde(skip))]
    cached_window: Option<i128>,
    // Incremental aggregate over all-but-last window element. Derived state,
    // rebuilt lazily from `window` (e.g. after deserialize) via `ensure_built`.
    #[cfg_attr(feature = "serde", serde(skip))]
    swag: MonoidWindow<DrawdownAgg>,
    #[cfg_attr(feature = "serde", serde(skip))]
    swag_built: bool,
}

impl MaxDrawdown {
    pub fn get_window(&self) -> VecDeque<(DateTime<Utc>, f64)> {
        self.window.clone()
    }

    pub fn new(duration: Duration) -> Result<Self> {
        // Change: std::time::Duration can't be negative, so just check if it's zero
        if duration.as_secs() == 0 && duration.subsec_nanos() == 0 {
            Err(TaError::InvalidParameter)
        } else {
            Ok(Self {
                duration,
                window: VecDeque::new(),
                detector: AdaptiveTimeDetector::new(duration),
                cached_window: None,
                swag: MonoidWindow::default(),
                swag_built: false,
            })
        }
    }

    /// Rebuild `swag` (the aggregate over all-but-last window elements) from
    /// `window`. Needed after deserialize, where `swag` defaults to empty.
    fn ensure_built(&mut self) {
        if self.swag_built {
            return;
        }
        self.swag.clear();
        let committed = self.window.len().saturating_sub(1);
        for &(_, value) in self.window.iter().take(committed) {
            self.swag.push_back(value);
        }
        self.swag_built = true;
    }

    /// Evict expired front elements from both `window` and `swag`. The last
    /// window element is the uncommitted tail (not in `swag`), so only mirror
    /// the pop into `swag` while more than one element remains.
    fn remove_old_data(&mut self, current_time: DateTime<Utc>) {
        let dur_nanos = *self
            .cached_window
            .get_or_insert_with(|| duration_nanos(self.duration));
        let cutoff_nanos = timestamp_nanos(current_time).saturating_sub(dur_nanos);
        while self
            .window
            .front()
            .is_some_and(|&(time, _)| timestamp_nanos(time) < cutoff_nanos)
        {
            if self.window.len() > 1 {
                self.swag.pop_front();
            }
            self.window.pop_front();
        }
    }

    fn current_max_drawdown(&self, tail: f64) -> f64 {
        let agg = match self.swag.aggregate() {
            Some(prefix) => prefix.combine(&DrawdownAgg::leaf(tail)),
            None => DrawdownAgg::leaf(tail),
        };
        100.0 * agg.ratio()
    }
}

impl Next<f64> for MaxDrawdown {
    type Output = f64;

    fn next(&mut self, (timestamp, value): (DateTime<Utc>, f64)) -> Self::Output {
        self.ensure_built();

        // Check if we should replace the last value (same time bucket)
        let should_replace = self.detector.should_replace(timestamp);

        // ALWAYS remove old data first, regardless of replace/add
        self.remove_old_data(timestamp);

        if should_replace && !self.window.is_empty() {
            // Replace the tail: window[..len-1] (and thus `swag`) is untouched.
            self.window.pop_back();
        } else if let Some(&(_, prev_tail)) = self.window.back() {
            // Genuine append: the previous tail becomes a committed element.
            self.swag.push_back(prev_tail);
        }
        self.window.push_back((timestamp, value));
        self.current_max_drawdown(value)
    }
}

impl NextBatch<f64> for MaxDrawdown {}

impl Reset for MaxDrawdown {
    fn reset(&mut self) {
        self.window.clear();
        self.detector.reset();
        self.swag.clear();
        self.swag_built = true;
    }
}

impl fmt::Display for MaxDrawdown {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Change: Use as_secs() instead of num_seconds()
        write!(f, "MaxDrawdown({}s)", self.duration.as_secs())
    }
}

impl Default for MaxDrawdown {
    fn default() -> Self {
        // Change: Use std::time::Duration constructor
        Self::new(Duration::from_secs(14 * 24 * 60 * 60)).unwrap() // 14 days in seconds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_new() {
        assert!(MaxDrawdown::new(Duration::from_secs(0)).is_err());
        assert!(MaxDrawdown::new(Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn test_next() {
        let duration = Duration::from_secs(2);
        let mut max = MaxDrawdown::new(duration).unwrap();
        let start_time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();

        // Change: Use chrono::Duration for adding to DateTime
        assert_eq!(max.next((start_time, 4.0)), 0.0);
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(1), 2.0)),
            50.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(2), 1.0)),
            75.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(3), 3.0)),
            50.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(4), 4.0)),
            0.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(5), 0.0)),
            100.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(6), 2.0)),
            100.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(7), 3.0)),
            0.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(8), 1.5)),
            50.0
        );
    }

    #[test]
    fn test_reset() {
        let duration = Duration::from_secs(100);
        let mut max = MaxDrawdown::new(duration).unwrap();
        let start_time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();

        // Change: Use chrono::Duration for adding to DateTime
        assert_eq!(max.next((start_time, 4.0)), 0.0);
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(50), 10.0)),
            0.0
        );
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(100), 2.0)),
            80.0
        );
        max.reset();
        assert_eq!(
            max.next((start_time + chrono::Duration::seconds(150), 4.0)),
            0.0
        );
    }

    #[test]
    fn test_display() {
        let indicator = MaxDrawdown::new(Duration::from_secs(7)).unwrap();
        assert_eq!(format!("{}", indicator), "MaxDrawdown(7s)");
    }

    // Naive O(W) reference: the original full-window rescan.
    fn naive(window: &VecDeque<(DateTime<Utc>, f64)>) -> f64 {
        let mut peak = f64::MIN;
        let mut max_drawdown = 0.0;
        for &(_, value) in window {
            if value > peak {
                peak = value;
            }
            let drawdown = (peak - value) / peak;
            if drawdown > max_drawdown {
                max_drawdown = drawdown;
            }
        }
        100.0 * max_drawdown
    }

    #[test]
    fn equivalence_with_naive_under_appends_replaces_and_evictions() {
        let mut state: u64 = 0x9e3779b97f4a7c15;
        let mut rng = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let start_time = Utc.with_ymd_and_hms(2021, 6, 1, 0, 0, 0).unwrap();

        for _ in 0..300 {
            let duration = Duration::from_secs(1 + rng() % 30);
            let mut indicator = MaxDrawdown::new(duration).unwrap();
            let mut offset_ms: i64 = 0;
            for _ in 0..400 {
                // Mix sub-second steps (same bucket -> replace) with larger jumps (eviction).
                offset_ms += (rng() % 1500) as i64;
                let ts = start_time + chrono::Duration::milliseconds(offset_ms);
                // Strictly positive values across a wide range.
                let value = 1.0 + (rng() % 1_000_000) as f64 / 1000.0;
                let got = indicator.next((ts, value));
                let expected = naive(&indicator.get_window());
                assert_eq!(
                    got, expected,
                    "incremental {got} != naive {expected} (dur={duration:?})"
                );
            }
        }
    }

    #[test]
    fn guards_non_positive_peaks_and_recovers_from_nan() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();

        // Non-positive series must not divide by zero or invert sign into bogus drawdowns.
        let mut mdd = MaxDrawdown::new(Duration::from_secs(10)).unwrap();
        assert_eq!(mdd.next((start, 0.0)), 0.0);
        assert_eq!(mdd.next((start + chrono::Duration::seconds(1), -1.0)), 0.0);

        let mut neg = MaxDrawdown::new(Duration::from_secs(10)).unwrap();
        assert_eq!(neg.next((start, -10.0)), 0.0);
        assert_eq!(neg.next((start + chrono::Duration::seconds(1), -2.0)), 0.0);

        // NaN propagates while in-window and recovers after expiry.
        let mut with_nan = MaxDrawdown::new(Duration::from_secs(2)).unwrap();
        assert_eq!(with_nan.next((start, 100.0)), 0.0);
        assert!(with_nan
            .next((start + chrono::Duration::seconds(1), f64::NAN))
            .is_nan());
        assert!(with_nan
            .next((start + chrono::Duration::seconds(2), 80.0))
            .is_nan());
        assert!(with_nan
            .next((start + chrono::Duration::seconds(3), 40.0))
            .is_nan());
        // At t=4 (cutoff=2, strict `<`), t=1 (NaN) expired leaving [80, 40, 60] -> 50%.
        assert_eq!(
            with_nan.next((start + chrono::Duration::seconds(4), 60.0)),
            50.0
        );
    }
}
