use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use super::average_true_range::AverageTrueRange;
use super::fixed_time_bucket::{BucketUpdate, FixedTimeBucket};
use crate::errors::{Result, TaError};
use crate::{Close, High, Low, Next, NextBatch, Reset};

/// Keltner channel output: EMA midline with ATR bands around it.
#[derive(Debug, Clone, PartialEq)]
pub struct KeltnerOutput {
    pub upper: f64,
    pub middle: f64,
    pub lower: f64,
}

/// Keltner channel over timestamped OHLC bars.
///
/// Middle = exponential moving average of closes over `length / bucket_width`
/// periods (`k = 2 / (periods + 1)`); bands sit `multiplier` average-true-ranges
/// above and below. Both the EMA midline and the ATR bands share the exact same
/// `bucket_width` bucketing, so revisions inside `bucket_width` revise both legs
/// together rather than stacking duplicate observations.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct KeltnerChannel {
    length: Duration,
    multiplier: f64,
    buckets: FixedTimeBucket,
    k: f64,
    ema_current: Option<f64>,
    ema_prev: Option<f64>,
    atr: AverageTrueRange,
}

impl KeltnerChannel {
    pub fn new(length: Duration, bucket_width: Duration, multiplier: f64) -> Result<Self> {
        if length.is_zero() || bucket_width.is_zero() || bucket_width > length {
            return Err(TaError::InvalidParameter);
        }
        if !multiplier.is_finite() || multiplier <= 0.0 {
            return Err(TaError::InvalidParameter);
        }
        let periods = (length.as_secs_f64() / bucket_width.as_secs_f64()).max(1.0);
        Ok(Self {
            length,
            multiplier,
            buckets: FixedTimeBucket::new(bucket_width)?,
            k: 2.0 / (periods + 1.0),
            ema_current: None,
            ema_prev: None,
            atr: AverageTrueRange::new(length, bucket_width)?,
        })
    }
}

impl<T> Next<T> for KeltnerChannel
where
    T: High + Low + Close,
{
    type Output = KeltnerOutput;

    fn next(&mut self, (timestamp, input): (DateTime<Utc>, T)) -> Self::Output {
        let close = input.close();
        let update = self.buckets.update(timestamp);
        let middle = match update {
            BucketUpdate::First => {
                self.ema_prev = None;
                self.ema_current = Some(close);
                close
            }
            BucketUpdate::Replace => {
                let value = match self.ema_prev {
                    Some(prev) if self.k != 1.0 => self.k * close + (1.0 - self.k) * prev,
                    _ => close,
                };
                self.ema_current = Some(value);
                value
            }
            BucketUpdate::Append => {
                self.ema_prev = self.ema_current;
                let value = match self.ema_prev {
                    Some(prev) if self.k != 1.0 => self.k * close + (1.0 - self.k) * prev,
                    _ => close,
                };
                self.ema_current = Some(value);
                value
            }
        };
        let range = self.multiplier * self.atr.next((timestamp, input));
        KeltnerOutput {
            upper: middle + range,
            middle,
            lower: middle - range,
        }
    }
}

impl<T> NextBatch<T> for KeltnerChannel where T: Copy + High + Low + Close {}

impl Reset for KeltnerChannel {
    fn reset(&mut self) {
        self.buckets.reset();
        self.ema_current = None;
        self.ema_prev = None;
        self.atr.reset();
    }
}

impl Default for KeltnerChannel {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(20 * 86_400),
            Duration::from_secs(86_400),
            2.0,
        )
        .unwrap()
    }
}

impl fmt::Display for KeltnerChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Keltner({}s length, x{})",
            self.length.as_secs(),
            self.multiplier,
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
    fn bands_bracket_the_midline_symmetrically() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut kc = KeltnerChannel::new(
            Duration::from_secs(3 * 86_400),
            Duration::from_secs(86_400),
            2.0,
        )
        .unwrap();
        let mut out = None;
        for i in 0..5 {
            out = Some(kc.next((t + chrono::Duration::days(i), bar(11.0, 9.0, 10.0))));
        }
        let out = out.unwrap();
        assert!((out.upper - out.middle - (out.middle - out.lower)).abs() < 1e-9);
        assert!(out.upper >= out.middle && out.middle >= out.lower);
    }

    #[test]
    fn ema_and_atr_share_bucket_width_and_period_count() {
        // 15-minute window over 5-minute buckets -> 3 periods -> k = 2 / (3 + 1) = 0.5.
        let t = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let length = Duration::from_secs(15 * 60);
        let bucket = Duration::from_secs(5 * 60);

        let mut revised = KeltnerChannel::new(length, bucket, 2.0).unwrap();
        // First 5-min bucket at 14:30, then revised 2 minutes later (14:32) inside the SAME 5-min bucket.
        revised.next((t, bar(102.0, 98.0, 100.0)));
        let r1 = revised.next((t + chrono::Duration::minutes(2), bar(104.0, 96.0, 100.0)));
        // Next 5-min bucket at 14:35, then revised at 14:37 inside the same 5-min bucket.
        revised.next((t + chrono::Duration::minutes(5), bar(112.0, 108.0, 110.0)));
        let r2 = revised.next((t + chrono::Duration::minutes(7), bar(116.0, 104.0, 110.0)));

        // Final-bar-only replay must match bit-for-bit on BOTH EMA midline and ATR bands.
        let mut final_only = KeltnerChannel::new(length, bucket, 2.0).unwrap();
        let f1 = final_only.next((t + chrono::Duration::minutes(2), bar(104.0, 96.0, 100.0)));
        let f2 = final_only.next((t + chrono::Duration::minutes(7), bar(116.0, 104.0, 110.0)));
        assert_eq!(r1, f1);
        assert_eq!(r2, f2);

        // Verify exact period count: k = 0.5 => middle = 0.5 * 110 + 0.5 * 100 = 105.0.
        assert!((r2.middle - 105.0).abs() < 1e-12, "middle = {}", r2.middle);
        // Bar 1 TR = 8, Bar 2 TR = max(12, |116-100|, |104-100|) = 16 => ATR = 12 => bands = 105 ± 24.
        assert!((r2.upper - 129.0).abs() < 1e-12, "upper = {}", r2.upper);
        assert!((r2.lower - 81.0).abs() < 1e-12, "lower = {}", r2.lower);
    }
}
