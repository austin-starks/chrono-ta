use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::indicators::{cutoff_nanos, timestamp_nanos, AdaptiveTimeDetector};
use crate::{errors::Result, Next, NextBatch, Reset};

/// Sum of observations retained in an elapsed-time window.
///
/// Revisions in the current adaptive time bucket replace the prior observation
/// before the sum is calculated. Unlike NexusTrade's historical `TrailingSum`,
/// equal consecutive values are still distinct observations.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct RollingSum {
    duration: Duration,
    window: VecDeque<(DateTime<Utc>, f64)>,
    sum: f64,
    detector: AdaptiveTimeDetector,
    /// Number of eviction/replacement mutations since the last exact resync.
    #[cfg_attr(feature = "serde", serde(skip))]
    ops_since_recompute: usize,
}

impl RollingSum {
    pub fn new(duration: Duration) -> Result<Self> {
        if duration.is_zero() {
            return Err(crate::errors::TaError::InvalidParameter);
        }
        Ok(Self {
            duration,
            window: VecDeque::new(),
            sum: 0.0,
            detector: AdaptiveTimeDetector::new(duration),
            ops_since_recompute: 0,
        })
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    fn recompute_sum(&mut self) {
        self.sum = self.window.iter().map(|&(_, v)| v).sum();
        self.ops_since_recompute = 0;
    }

    fn subtract_value(&mut self, value: f64) -> bool {
        let old_sum = self.sum;
        self.sum -= value;
        self.ops_since_recompute += 1;
        !self.sum.is_finite() || (old_sum.abs() > 0.0 && self.sum.abs() < 0.25 * old_sum.abs())
    }

    fn remove_expired(&mut self, current_time: DateTime<Utc>) -> bool {
        let cutoff = cutoff_nanos(current_time, self.duration);
        let mut need_resync = false;
        while self
            .window
            .front()
            .is_some_and(|&(timestamp, _)| timestamp_nanos(timestamp) <= cutoff)
        {
            if let Some((_, value)) = self.window.pop_front() {
                need_resync |= self.subtract_value(value);
            }
        }
        if self.window.is_empty() {
            self.sum = 0.0;
            self.ops_since_recompute = 0;
            need_resync = false;
        }
        need_resync
    }
}

impl Next<f64> for RollingSum {
    type Output = f64;

    fn next(&mut self, (timestamp, value): (DateTime<Utc>, f64)) -> Self::Output {
        let replace = self.detector.should_replace(timestamp);
        let mut need_resync = self.remove_expired(timestamp);

        if replace {
            if let Some((_, old_value)) = self.window.pop_back() {
                need_resync |= self.subtract_value(old_value);
            }
            if self.window.is_empty() {
                self.sum = 0.0;
                self.ops_since_recompute = 0;
                need_resync = false;
            }
        }

        self.window.push_back((timestamp, value));
        self.sum += value;

        if need_resync
            || (!self.sum.is_finite() && value.is_finite())
            || self.ops_since_recompute >= self.window.len().max(64)
        {
            self.recompute_sum();
        }
        self.sum
    }
}

impl NextBatch<f64> for RollingSum {}

impl Reset for RollingSum {
    fn reset(&mut self) {
        self.window.clear();
        self.sum = 0.0;
        self.ops_since_recompute = 0;
        self.detector.reset();
    }
}

impl Default for RollingSum {
    fn default() -> Self {
        Self::new(Duration::from_secs(14 * 86_400)).unwrap()
    }
}

impl fmt::Display for RollingSum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RollingSum({}s)", self.duration.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, TimeZone};

    fn start() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
    }

    #[test]
    fn expires_exact_boundary_and_keeps_equal_values() {
        let mut sum = RollingSum::new(Duration::from_secs(3)).unwrap();
        let t = start();
        assert_eq!(sum.next((t, 2.0)), 2.0);
        assert_eq!(sum.next((t + ChronoDuration::seconds(1), 2.0)), 4.0);
        assert_eq!(sum.next((t + ChronoDuration::seconds(2), 3.0)), 7.0);
        assert_eq!(sum.next((t + ChronoDuration::seconds(3), 4.0)), 9.0);
    }

    #[test]
    fn replaces_current_bucket() {
        let mut sum = RollingSum::new(Duration::from_secs(60)).unwrap();
        let t = start();
        assert_eq!(sum.next((t, 2.0)), 2.0);
        assert_eq!(sum.next((t + ChronoDuration::milliseconds(500), 7.0)), 7.0);
    }
}
