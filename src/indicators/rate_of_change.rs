use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::errors::{Result, TaError};
use crate::indicators::{duration_nanos, timestamp_nanos, AdaptiveTimeDetector};
use crate::traits::{Next, NextBatch, Reset};
use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Percentage rate of change over a closed elapsed-time window `[t - duration, t]`.
///
/// Unlike half-open `(t - duration, t]` rolling-window indicators such as
/// [`SimpleMovingAverage`](crate::indicators::SimpleMovingAverage), `RateOfChange`
/// intentionally retains the anchor observation at `t - duration` (expiring only
/// timestamps strictly `< t - duration`) so a `duration`-long ROC compares `t`
/// against the value observed `duration` ago.
#[doc(alias = "ROC")]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct RateOfChange {
    duration: Duration,
    window: VecDeque<(DateTime<Utc>, f64)>,
    detector: AdaptiveTimeDetector,
    /// Cached nanosecond form of `duration` (computed once on first use)
    /// so `next()` skips repeated conversions. Not serialized; lazily
    /// recomputed after deserialization.
    #[cfg_attr(feature = "serde", serde(skip))]
    cached_window: Option<i128>,
}

impl RateOfChange {
    pub fn get_window(&self) -> VecDeque<(DateTime<Utc>, f64)> {
        self.window.clone()
    }
    pub fn new(duration: Duration) -> Result<Self> {
        // std::time::Duration can't be negative, so just check if it's zero
        if duration.as_secs() == 0 && duration.subsec_nanos() == 0 {
            Err(TaError::InvalidParameter)
        } else {
            Ok(Self {
                duration,
                window: VecDeque::new(),
                detector: AdaptiveTimeDetector::new(duration),
                cached_window: None,
            })
        }
    }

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
            self.window.pop_front();
        }
    }
}

impl Next<f64> for RateOfChange {
    type Output = f64;

    fn next(&mut self, (timestamp, value): (DateTime<Utc>, f64)) -> Self::Output {
        // Check if we should replace the last value (same time bucket)
        let should_replace = self.detector.should_replace(timestamp);

        // ALWAYS remove old data first, regardless of replace/add
        self.remove_old_data(timestamp);

        if should_replace && !self.window.is_empty() {
            // Replace the last value in the same time bucket
            self.window.pop_back();
        }

        // Add the new data point
        self.window.push_back((timestamp, value));

        // Calculate the rate of change if we have at least two data points
        if self.window.len() > 1 {
            let (_, oldest_value) = self.window.front().expect("Window has at least one item");
            let (_, newest_value) = self.window.back().expect("Window has at least one item");

            // Propagate NaN; avoid dividing by zero on finite 0.0 anchor.
            if oldest_value.is_nan() || newest_value.is_nan() {
                f64::NAN
            } else if *oldest_value != 0.0 {
                (newest_value - oldest_value) / oldest_value * 100.0
            } else {
                0.0
            }
        } else if value.is_nan() {
            f64::NAN
        } else {
            0.0
        }
    }
}

impl NextBatch<f64> for RateOfChange {}

impl Default for RateOfChange {
    fn default() -> Self {
        // Use std::time::Duration constructor
        Self::new(Duration::from_secs(14 * 24 * 60 * 60)).unwrap() // 14 days in seconds
    }
}

impl fmt::Display for RateOfChange {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Use as_secs() instead of Debug format
        write!(f, "ROC({}s)", self.duration.as_secs())
    }
}

impl Reset for RateOfChange {
    fn reset(&mut self) {
        self.window.clear();
        self.detector.reset();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helper::*;
    use chrono::{TimeZone, Utc};

    test_indicator!(RateOfChange);

    #[test]
    fn test_new() {
        assert!(RateOfChange::new(Duration::from_secs(0)).is_err());
        assert!(RateOfChange::new(Duration::from_secs(1)).is_ok());
        assert!(RateOfChange::new(Duration::from_secs(100_000)).is_ok());
    }

    #[test]
    fn test_next_f64() {
        let mut roc = RateOfChange::new(Duration::from_secs(3)).unwrap();
        let start_time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();

        assert_eq!(round(roc.next((start_time, 10.0))), 0.0);
        assert_eq!(
            round(roc.next((start_time + chrono::Duration::seconds(1), 10.4))),
            4.0
        );
        assert_eq!(
            round(roc.next((start_time + chrono::Duration::seconds(2), 10.57))),
            5.7
        );
        assert_eq!(
            round(roc.next((start_time + chrono::Duration::seconds(3), 10.8))),
            8.0
        );
        assert_eq!(
            round(roc.next((start_time + chrono::Duration::seconds(4), 10.9))),
            4.808
        );
        assert_eq!(
            round(roc.next((start_time + chrono::Duration::seconds(5), 10.0))),
            -5.393
        );
    }

    #[test]
    fn test_reset() {
        let mut roc = RateOfChange::new(Duration::from_secs(3)).unwrap();
        let start_time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();

        roc.next((start_time, 12.3));
        roc.next((start_time + chrono::Duration::seconds(1), 15.0));

        roc.reset();

        assert_eq!(round(roc.next((start_time, 10.0))), 0.0);
        assert_eq!(
            round(roc.next((start_time + chrono::Duration::seconds(1), 10.4))),
            4.0
        );
        assert_eq!(
            round(roc.next((start_time + chrono::Duration::seconds(2), 10.57))),
            5.7
        );
    }

    #[test]
    fn test_large_window_does_not_subsample() {
        // 600-minute window: push 801 one-minute bars so bar 201 becomes the
        // exact window front (previously dropped by middle thinning).
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 10, 0, 0).unwrap();
        let mut roc = RateOfChange::new(Duration::from_secs(600 * 60)).unwrap();
        let mut got = 0.0;
        for i in 0..=801i64 {
            let v = if i == 201 {
                200.0
            } else if i == 801 {
                300.0
            } else {
                100.0
            };
            got = roc.next((base + chrono::Duration::minutes(i), v));
        }
        assert_eq!(roc.get_window().len(), 601);
        assert!((got - 50.0).abs() < 1e-12, "expected 50%, got {got}");
    }
}
