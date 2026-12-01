use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use super::fixed_time_bucket::{BucketUpdate, FixedTimeBucket};
use crate::errors::{Result, TaError};
use crate::{Close, High, Low, Next, NextBatch, Reset, Volume};

/// Accumulation/Distribution Line over timestamped OHLCV bars.
///
/// Per bucket, money flow volume = close-location value × volume, where
/// CLV = ((close − low) − (high − close)) / (high − low) (0.0 on a flat
/// bucket). The line is the running total since construction (or `reset`).
///
/// Revisions inside `bucket_width` recompute directly from the sealed snapshot
/// taken before the live bucket began, avoiding drift or sticky `NaN` on
/// repeated live revisions, exactly like [`super::OnBalanceVolume`].
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct AccumulationDistribution {
    buckets: FixedTimeBucket,
    sealed_value: f64,
    value: f64,
}

impl AccumulationDistribution {
    pub fn new(bucket_width: Duration) -> Result<Self> {
        if bucket_width.is_zero() {
            return Err(TaError::InvalidParameter);
        }
        Ok(Self {
            buckets: FixedTimeBucket::new(bucket_width)?,
            sealed_value: 0.0,
            value: 0.0,
        })
    }
}

impl<T> Next<T> for AccumulationDistribution
where
    T: High + Low + Close + Volume,
{
    type Output = f64;

    fn next(&mut self, (timestamp, input): (DateTime<Utc>, T)) -> Self::Output {
        match self.buckets.update(timestamp) {
            BucketUpdate::First => {
                self.sealed_value = 0.0;
            }
            BucketUpdate::Append => {
                self.sealed_value = self.value;
            }
            BucketUpdate::Replace => {}
        }
        let (high, low, close, volume) = (input.high(), input.low(), input.close(), input.volume());
        let contribution = if high.is_nan() || low.is_nan() || close.is_nan() || volume.is_nan() {
            f64::NAN
        } else if high > low {
            (((close - low) - (high - close)) / (high - low)) * volume
        } else {
            0.0
        };
        self.value = self.sealed_value + contribution;
        self.value
    }
}

impl<T> NextBatch<T> for AccumulationDistribution where T: Copy + High + Low + Close + Volume {}

impl Reset for AccumulationDistribution {
    fn reset(&mut self) {
        self.buckets.reset();
        self.sealed_value = 0.0;
        self.value = 0.0;
    }
}

impl Default for AccumulationDistribution {
    fn default() -> Self {
        Self::new(Duration::from_secs(86_400)).unwrap()
    }
}

impl fmt::Display for AccumulationDistribution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ADL({}s buckets)", self.buckets.width().as_secs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DataItem;
    use chrono::TimeZone;

    fn bar(high: f64, low: f64, close: f64, volume: f64) -> DataItem {
        DataItem::builder()
            .open(close)
            .high(high)
            .low(low)
            .close(close)
            .volume(volume)
            .build()
            .unwrap()
    }

    #[test]
    fn close_at_high_accumulates_full_volume() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut adl = AccumulationDistribution::default();
        assert_eq!(adl.next((t, bar(12.0, 10.0, 12.0, 100.0))), 100.0);
        // CLV = ((11−10) − (12−11)) / 2 = 0 → line unchanged.
        assert_eq!(
            adl.next((t + chrono::Duration::days(1), bar(12.0, 10.0, 11.0, 100.0))),
            100.0
        );
    }

    #[test]
    fn sealed_snapshot_recovers_from_huge_and_nan_same_bucket_revisions() {
        #[derive(Clone, Copy)]
        struct RawBar(f64, f64, f64, f64);
        impl High for RawBar {
            fn high(&self) -> f64 {
                self.0
            }
        }
        impl Low for RawBar {
            fn low(&self) -> f64 {
                self.1
            }
        }
        impl Close for RawBar {
            fn close(&self) -> f64 {
                self.2
            }
        }
        impl Volume for RawBar {
            fn volume(&self) -> f64 {
                self.3
            }
        }

        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut adl = AccumulationDistribution::default();
        assert_eq!(adl.next((t, RawBar(12.0, 10.0, 12.0, 1.0))), 1.0);
        let t1 = t + chrono::Duration::days(1);
        let _ = adl.next((t1, RawBar(12.0, 10.0, 12.0, 1e16)));
        assert!(adl
            .next((
                t1 + chrono::Duration::hours(1),
                RawBar(f64::NAN, 10.0, 12.0, 5.0)
            ))
            .is_nan());
        assert_eq!(
            adl.next((
                t1 + chrono::Duration::hours(2),
                RawBar(12.0, 10.0, 12.0, 2.0)
            )),
            3.0
        );
    }
}
