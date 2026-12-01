use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::indicators::{duration_nanos, timestamp_nanos, AdaptiveTimeDetector};
use crate::{errors::Result, Next, NextBatch, Reset};
use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[doc(alias = "SMA")]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct SimpleMovingAverage {
    duration: Duration,
    window: VecDeque<(DateTime<Utc>, f64)>,
    sum: f64,
    detector: AdaptiveTimeDetector,
    /// Cached nanosecond form of `duration`, computed once on first use
    /// so `next()` avoids repeated conversions. Not serialized; lazily
    /// recomputed after deserialization.
    #[cfg_attr(feature = "serde", serde(skip))]
    cached_window: Option<i128>,
    /// Number of eviction/replacement mutations since the last exact resync.
    #[cfg_attr(feature = "serde", serde(skip))]
    ops_since_recompute: usize,
}

impl SimpleMovingAverage {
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
            sum: 0.0,
            detector: AdaptiveTimeDetector::new(duration),
            cached_window: None,
            ops_since_recompute: 0,
        })
    }

    pub fn get_internal_state(&self) -> (Duration, VecDeque<(DateTime<Utc>, f64)>, f64) {
        (self.duration, self.window.clone(), self.sum)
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

    fn remove_old_data(&mut self, current_time: DateTime<Utc>) -> bool {
        let dur_nanos = *self
            .cached_window
            .get_or_insert_with(|| duration_nanos(self.duration));
        let cutoff_nanos = timestamp_nanos(current_time).saturating_sub(dur_nanos);
        let mut need_resync = false;
        while self
            .window
            .front()
            .is_some_and(|&(time, _)| timestamp_nanos(time) <= cutoff_nanos)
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

impl Next<f64> for SimpleMovingAverage {
    type Output = f64;

    fn next(&mut self, (timestamp, value): (DateTime<Utc>, f64)) -> Self::Output {
        // Check if we should replace the last value (same time bucket)
        let should_replace = self.detector.should_replace(timestamp);

        // ALWAYS remove old data first, regardless of replace/add
        let mut need_resync = self.remove_old_data(timestamp);

        if should_replace && !self.window.is_empty() {
            // Replace the last value in the same time bucket
            if let Some((_, old_value)) = self.window.pop_back() {
                need_resync |= self.subtract_value(old_value);
            }
            if self.window.is_empty() {
                self.sum = 0.0;
                self.ops_since_recompute = 0;
                need_resync = false;
            }
        }

        // Add new data point
        self.window.push_back((timestamp, value));
        self.sum += value;

        if need_resync
            || (!self.sum.is_finite() && value.is_finite())
            || self.ops_since_recompute >= self.window.len().max(64)
        {
            self.recompute_sum();
        }

        // Calculate moving average
        if self.window.is_empty() {
            0.0
        } else {
            self.sum / self.window.len() as f64
        }
    }
}

impl NextBatch<f64> for SimpleMovingAverage {}

impl Reset for SimpleMovingAverage {
    fn reset(&mut self) {
        self.window.clear();
        self.sum = 0.0;
        self.ops_since_recompute = 0;
        self.detector.reset();
    }
}

impl Default for SimpleMovingAverage {
    fn default() -> Self {
        // Use std::time::Duration constructor
        Self::new(Duration::from_secs(14 * 24 * 60 * 60)).unwrap() // 14 days in seconds
    }
}

impl fmt::Display for SimpleMovingAverage {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Use as_secs() instead of Debug format
        write!(f, "SMA({}s)", self.duration.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn test_new() {
        assert!(SimpleMovingAverage::new(Duration::from_secs(0)).is_err());
        assert!(SimpleMovingAverage::new(Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn test_next() {
        let duration = Duration::from_secs(4);
        let mut sma = SimpleMovingAverage::new(duration).unwrap();
        let start_time = Utc::now();
        let elapsed_time = chrono::Duration::seconds(1);
        assert_eq!(sma.next((start_time, 4.0)), 4.0);
        assert_eq!(sma.next((start_time + elapsed_time, 5.0)), 4.5);
        assert_eq!(sma.next((start_time + elapsed_time * 2, 6.0)), 5.0);
        assert_eq!(sma.next((start_time + elapsed_time * 3, 6.0)), 5.25);
        assert_eq!(sma.next((start_time + elapsed_time * 4, 6.0)), 5.75);
        assert_eq!(sma.next((start_time + elapsed_time * 5, 6.0)), 6.0);
        assert_eq!(sma.next((start_time + elapsed_time * 6, 2.0)), 5.0);
        // test explicit out of bounds
        let chrono_duration = chrono::Duration::from_std(duration).unwrap();
        assert_eq!(
            sma.next((start_time + elapsed_time * 6 + chrono_duration, 2.0)),
            2.0
        );
    }

    #[test]
    fn test_reset() {
        let duration = Duration::from_secs(4);
        let mut sma = SimpleMovingAverage::new(duration).unwrap();
        let start_time = Utc::now();
        let elapsed_time = chrono::Duration::seconds(1);
        assert_eq!(sma.next((start_time, 4.0)), 4.0);
        assert_eq!(sma.next((start_time + elapsed_time, 5.0)), 4.5);
        assert_eq!(sma.next((start_time + elapsed_time * 2, 6.0)), 5.0);

        sma.reset();
        assert_eq!(sma.next((start_time + elapsed_time * 3, 99.0)), 99.0);
    }

    #[test]
    fn test_default() {
        let _sma = SimpleMovingAverage::default();
    }

    #[test]
    fn test_display() {
        let indicator = SimpleMovingAverage::new(Duration::from_secs(7)).unwrap();
        assert_eq!(format!("{}", indicator), "SMA(7s)");
    }

    #[test]
    fn test_large_window_does_not_subsample() {
        // 10-hour 1-minute SMA (600 bars) must retain all 600 bars and compute the exact mean.
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 10, 0, 0).unwrap();
        let mut sma = SimpleMovingAverage::new(Duration::from_secs(10 * 3600)).unwrap();
        let mut total = 0.0;
        let mut got = 0.0;
        for i in 0..600i64 {
            // Put a distinct spike at bar 200 (formerly inside the thinned middle).
            let v = if i == 200 { 6100.0 } else { 100.0 };
            total += v;
            got = sma.next((base + chrono::Duration::minutes(i), v));
        }
        assert_eq!(sma.get_window().len(), 600);
        let expected = total / 600.0;
        assert!(
            (got - expected).abs() < 1e-10,
            "got {got}, expected {expected}"
        );
    }

    #[test]
    fn test_multi_century_duration_does_not_truncate_at_292_years() {
        // 400-year window: 1700 -> 2025 is 325 years (< 400 years), so both
        // observations must remain in the window and average to 20.0.
        let four_hundred_years = Duration::from_secs(400 * 365 * 86_400);
        let mut sma = SimpleMovingAverage::new(four_hundred_years).unwrap();
        let t_1700 = Utc.with_ymd_and_hms(1700, 1, 1, 12, 0, 0).unwrap();
        let t_2025 = Utc.with_ymd_and_hms(2025, 1, 1, 12, 0, 0).unwrap();
        let t_2101 = Utc.with_ymd_and_hms(2101, 1, 1, 12, 0, 0).unwrap();

        assert_eq!(sma.next((t_1700, 10.0)), 10.0);
        assert_eq!(sma.next((t_2025, 30.0)), 20.0);
        assert_eq!(sma.get_window().len(), 2);

        // 2101 is > 400 years after 1700 (expires 1700), but only 76 years after 2025.
        assert_eq!(sma.next((t_2101, 50.0)), 40.0);
        assert_eq!(sma.get_window().len(), 2);
    }
}
