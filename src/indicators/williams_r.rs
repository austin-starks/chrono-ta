use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use super::fixed_time_bucket::{BucketUpdate, FixedTimeBucket};
use super::window_aggregate::SlidingExtrema;
use crate::errors::{Result, TaError};
use crate::{Close, High, Low, Next, NextBatch, Reset};

/// Williams %R over timestamped OHLC bars.
///
/// %R = −100 × (highest high − close) / (highest high − lowest low) over the
/// lookback window, so the range is [−100, 0]. A flat window (highest ==
/// lowest) yields −50.0 (neutral) rather than a divide-by-zero.
///
/// Revisions inside `bucket_width` revise the current bar.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct WilliamsR {
    window: Duration,
    buckets: FixedTimeBucket,
    bars: VecDeque<(DateTime<Utc>, f64, f64, f64)>,
    /// Highest/lowest over committed bars; the live bar folds in at query.
    /// Derived state, rebuilt from `bars` after deserialize via `ensure_built`.
    #[cfg_attr(feature = "serde", serde(skip))]
    ext: SlidingExtrema,
    #[cfg_attr(feature = "serde", serde(skip))]
    ext_built: bool,
}

impl WilliamsR {
    pub fn new(window: Duration, bucket_width: Duration) -> Result<Self> {
        if window.is_zero() || bucket_width.is_zero() || bucket_width > window {
            return Err(TaError::InvalidParameter);
        }
        Ok(Self {
            window,
            buckets: FixedTimeBucket::new(bucket_width)?,
            bars: VecDeque::new(),
            ext: SlidingExtrema::default(),
            ext_built: true,
        })
    }

    fn cutoff_nanos(&self, now: DateTime<Utc>) -> i128 {
        super::cutoff_nanos(now, self.window)
    }

    fn remove_expired(&mut self, now: DateTime<Utc>) {
        let cutoff = self.cutoff_nanos(now);
        while self
            .bars
            .front()
            .is_some_and(|&(ts, _, _, _)| super::timestamp_nanos(ts) <= cutoff)
        {
            self.bars.pop_front();
        }
        self.ext.expire_before(cutoff);
    }

    fn ensure_built(&mut self) {
        if self.ext_built {
            return;
        }
        self.ext.clear();
        let committed = self.bars.len().saturating_sub(1);
        for &(ts, h, l, _) in self.bars.iter().take(committed) {
            self.ext.commit(ts, h, l);
        }
        self.ext_built = true;
    }
}

impl<T> Next<T> for WilliamsR
where
    T: High + Low + Close,
{
    type Output = f64;

    fn next(&mut self, (timestamp, input): (DateTime<Utc>, T)) -> Self::Output {
        self.ensure_built();
        let update = self.buckets.update(timestamp);
        if update == BucketUpdate::Replace {
            self.bars.pop_back();
        } else if let Some(&(ts, h, l, _)) = self.bars.back() {
            self.ext.commit(ts, h, l);
        }
        let (high, low, close) = (input.high(), input.low(), input.close());
        self.bars.push_back((timestamp, high, low, close));
        self.remove_expired(timestamp);

        let (highest, lowest) = self.ext.extremes(high, low);
        if highest.is_nan() || lowest.is_nan() || close.is_nan() {
            f64::NAN
        } else if highest > lowest {
            -100.0 * (highest - close) / (highest - lowest)
        } else if !highest.is_finite() || !lowest.is_finite() || !close.is_finite() {
            f64::NAN
        } else {
            -50.0
        }
    }
}

impl<T> NextBatch<T> for WilliamsR where T: Copy + High + Low + Close {}

impl Reset for WilliamsR {
    fn reset(&mut self) {
        self.buckets.reset();
        self.bars.clear();
        self.ext.clear();
        self.ext_built = true;
    }
}

impl Default for WilliamsR {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(14 * 86_400),
            Duration::from_secs(86_400),
        )
        .unwrap()
    }
}

impl fmt::Display for WilliamsR {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "WilliamsR({}s window, {}s buckets)",
            self.window.as_secs(),
            self.buckets.width().as_secs(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DataItem;
    use chrono::TimeZone;

    fn bar(high: f64, low: f64, close: f64) -> DataItem {
        DataItem::builder()
            .open(close)
            .high(high)
            .low(low)
            .close(close)
            .volume(1.0)
            .build()
            .unwrap()
    }

    #[test]
    fn close_at_high_reads_zero() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut w =
            WilliamsR::new(Duration::from_secs(3 * 86_400), Duration::from_secs(86_400)).unwrap();
        let mut out = 0.0;
        for (i, c) in [8.0, 9.0, 10.0].iter().enumerate() {
            out = w.next((
                t + chrono::Duration::days(i as i64),
                bar(c + 1.0, c - 1.0, *c),
            ));
        }
        // Highest = 11, close = 10 → −100 × 1/4 = −25.
        assert!((out + 25.0).abs() < 1e-9, "williams = {out}");
    }

    /// Incremental extrema match the definitional rescan under mixed
    /// appends, same-bucket revisions, and window evictions (exact).
    #[test]
    fn equivalence_with_naive_under_appends_replaces_and_evictions() {
        let mut state: u64 = 0x51ab3f9d2c7e401b;
        let mut rng = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let start = Utc.with_ymd_and_hms(2021, 6, 1, 0, 0, 0).unwrap();

        for _ in 0..100 {
            let window_days = 2 + rng() % 30;
            let mut w = WilliamsR::new(
                Duration::from_secs(window_days * 86_400),
                Duration::from_secs(86_400),
            )
            .unwrap();
            let mut bars: Vec<(i64, f64, f64, f64)> = Vec::new();
            let mut day: i64 = 0;
            for _ in 0..400 {
                let roll = rng() % 10;
                if roll < 3 && !bars.is_empty() {
                    // Same bucket: revise the live bar.
                } else if roll < 4 {
                    day += 1 + (rng() % 40) as i64;
                } else {
                    day += 1;
                }
                let base = 10.0 + (rng() % 10_000) as f64 / 100.0;
                let (h, l, c) = (
                    base + (rng() % 500) as f64 / 100.0,
                    base - (rng() % 500) as f64 / 100.0,
                    base,
                );
                let got = w.next((start + chrono::Duration::days(day), bar(h, l, c)));
                if roll < 3 && !bars.is_empty() {
                    *bars.last_mut().unwrap() = (day, h, l, c);
                } else {
                    bars.push((day, h, l, c));
                }
                bars.retain(|(d, _, _, _)| *d > day - window_days as i64);
                let highest = bars
                    .iter()
                    .map(|(_, h, _, _)| *h)
                    .fold(f64::NEG_INFINITY, f64::max);
                let lowest = bars
                    .iter()
                    .map(|(_, _, l, _)| *l)
                    .fold(f64::INFINITY, f64::min);
                let expected = if highest > lowest {
                    -100.0 * (highest - c) / (highest - lowest)
                } else {
                    -50.0
                };
                assert_eq!(got, expected, "mismatch (day={day})");
            }
        }
    }
}
