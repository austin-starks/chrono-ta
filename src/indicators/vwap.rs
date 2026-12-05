use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use super::fixed_time_bucket::{BucketUpdate, FixedTimeBucket};
use super::{cutoff_nanos, timestamp_nanos};
use crate::{errors::Result, Close, High, Low, Next, NextBatch, Reset, Volume};

#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone, Copy)]
struct VwapPoint {
    timestamp: DateTime<Utc>,
    price_volume: f64,
    volume: f64,
}

fn point<T>(timestamp: DateTime<Utc>, input: &T) -> VwapPoint
where
    T: High + Low + Close + Volume + ?Sized,
{
    let typical_price = (input.high() + input.low() + input.close()) / 3.0;
    let volume = input.volume();
    if volume.is_nan() || typical_price.is_nan() {
        return VwapPoint {
            timestamp,
            price_volume: f64::NAN,
            volume: f64::NAN,
        };
    }
    if volume <= 0.0 {
        return VwapPoint {
            timestamp,
            price_volume: 0.0,
            volume: 0.0,
        };
    }
    VwapPoint {
        timestamp,
        price_volume: typical_price * volume,
        volume,
    }
}

fn value(price_volume: f64, volume: f64) -> Option<f64> {
    if price_volume.is_nan() || volume.is_nan() {
        Some(f64::NAN)
    } else if volume > 0.0 {
        Some(price_volume / volume)
    } else {
        None
    }
}

/// Volume-weighted average typical price over an elapsed-time window.
#[doc(alias = "VWAP")]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct RollingVwap {
    duration: Duration,
    buckets: FixedTimeBucket,
    window: VecDeque<VwapPoint>,
    price_volume: f64,
    volume: f64,
    /// Number of observations in `window` with strictly positive volume.
    /// Transient; rebuilt after deserialization so zero-volume-only windows
    /// never divide residual floating-point dust.
    #[cfg_attr(feature = "serde", serde(skip))]
    nonzero_vol_count: usize,
    /// Number of `NaN` observations currently in `window`. Transient; rebuilt
    /// after deserialization so active `NaN` volume/price bars propagate
    /// `Some(NaN)` until they expire or are replaced.
    #[cfg_attr(feature = "serde", serde(skip))]
    nan_count: usize,
    /// Number of eviction/replacement mutations since the last exact resync.
    #[cfg_attr(feature = "serde", serde(skip))]
    ops_since_recompute: usize,
    /// False after deserialization until transient counters and sums are synced.
    #[cfg_attr(feature = "serde", serde(skip))]
    stats_synced: bool,
}

impl RollingVwap {
    pub fn new(duration: Duration, bucket_width: Duration) -> Result<Self> {
        if duration.is_zero() || bucket_width > duration {
            return Err(crate::errors::TaError::InvalidParameter);
        }
        Ok(Self {
            duration,
            buckets: FixedTimeBucket::new(bucket_width)?,
            window: VecDeque::new(),
            price_volume: 0.0,
            volume: 0.0,
            nonzero_vol_count: 0,
            nan_count: 0,
            ops_since_recompute: 0,
            stats_synced: true,
        })
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn bucket_width(&self) -> Duration {
        self.buckets.width()
    }

    fn recompute_totals(&mut self) {
        let mut pv = 0.0;
        let mut vol = 0.0;
        let mut nonzero = 0usize;
        let mut nans = 0usize;
        for p in &self.window {
            if p.price_volume.is_nan() || p.volume.is_nan() {
                nans += 1;
                continue;
            }
            pv += p.price_volume;
            vol += p.volume;
            if p.volume > 0.0 {
                nonzero += 1;
            }
        }
        self.price_volume = pv;
        self.volume = vol;
        self.nonzero_vol_count = nonzero;
        self.nan_count = nans;
        self.ops_since_recompute = 0;
        self.stats_synced = true;
    }

    fn subtract_point(&mut self, removed: VwapPoint) -> bool {
        if removed.price_volume.is_nan() || removed.volume.is_nan() {
            self.nan_count = self.nan_count.saturating_sub(1);
            self.ops_since_recompute += 1;
            return false;
        }
        let old_pv = self.price_volume;
        let old_vol = self.volume;
        self.price_volume -= removed.price_volume;
        self.volume -= removed.volume;
        if removed.volume > 0.0 {
            self.nonzero_vol_count = self.nonzero_vol_count.saturating_sub(1);
        }
        self.ops_since_recompute += 1;
        !self.price_volume.is_finite()
            || !self.volume.is_finite()
            || self.volume < 0.0
            || (old_vol > 0.0 && self.volume < 0.25 * old_vol)
            || (old_pv.abs() > 0.0 && self.price_volume.abs() < 0.25 * old_pv.abs())
    }

    fn remove_expired(&mut self, current_time: DateTime<Utc>) -> bool {
        let cutoff = cutoff_nanos(current_time, self.duration);
        let mut need_resync = false;
        while self
            .window
            .front()
            .is_some_and(|point| timestamp_nanos(point.timestamp) <= cutoff)
        {
            if let Some(expired) = self.window.pop_front() {
                need_resync |= self.subtract_point(expired);
            }
        }
        if self.window.is_empty() {
            self.price_volume = 0.0;
            self.volume = 0.0;
            self.nonzero_vol_count = 0;
            self.nan_count = 0;
            self.ops_since_recompute = 0;
            need_resync = false;
        }
        need_resync
    }
}

impl<T> Next<T> for RollingVwap
where
    T: High + Low + Close + Volume,
{
    type Output = Option<f64>;

    fn next(&mut self, (timestamp, input): (DateTime<Utc>, T)) -> Self::Output {
        if !self.stats_synced {
            self.recompute_totals();
        }

        let update = self.buckets.update(timestamp);
        let mut need_resync = self.remove_expired(timestamp);

        if update == BucketUpdate::Replace {
            if let Some(replaced) = self.window.pop_back() {
                need_resync |= self.subtract_point(replaced);
            }
            if self.window.is_empty() {
                self.price_volume = 0.0;
                self.volume = 0.0;
                self.nonzero_vol_count = 0;
                self.nan_count = 0;
                self.ops_since_recompute = 0;
                need_resync = false;
            }
        }

        let current = point(timestamp, &input);
        if current.price_volume.is_nan() || current.volume.is_nan() {
            self.nan_count += 1;
        } else {
            self.price_volume += current.price_volume;
            self.volume += current.volume;
            if current.volume > 0.0 {
                self.nonzero_vol_count += 1;
            }
        }
        self.window.push_back(current);

        if self.nan_count > 0 {
            return Some(f64::NAN);
        }

        if self.nonzero_vol_count == 0 {
            self.price_volume = 0.0;
            self.volume = 0.0;
            self.ops_since_recompute = 0;
            return None;
        }

        if need_resync
            || (!self.price_volume.is_finite() && current.price_volume.is_finite())
            || (!self.volume.is_finite() && current.volume.is_finite())
            || self.volume <= 0.0
            || self.ops_since_recompute >= self.window.len().max(64)
        {
            self.recompute_totals();
        }

        if self.nan_count > 0 {
            Some(f64::NAN)
        } else if self.nonzero_vol_count == 0 {
            None
        } else {
            value(self.price_volume, self.volume)
        }
    }
}

impl<T> NextBatch<T> for RollingVwap where T: Copy + High + Low + Close + Volume {}

impl Reset for RollingVwap {
    fn reset(&mut self) {
        self.buckets.reset();
        self.window.clear();
        self.price_volume = 0.0;
        self.volume = 0.0;
        self.nonzero_vol_count = 0;
        self.nan_count = 0;
        self.ops_since_recompute = 0;
        self.stats_synced = true;
    }
}

impl Default for RollingVwap {
    fn default() -> Self {
        Self::new(Duration::from_secs(86_400), Duration::from_secs(60)).unwrap()
    }
}

impl fmt::Display for RollingVwap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RollingVwap({}s window, {}s buckets)",
            self.duration.as_secs(),
            self.bucket_width().as_secs()
        )
    }
}

/// Volume-weighted average typical price accumulated until [`Reset::reset`].
///
/// Stores the sealed cumulative `(price_volume, volume)` snapshot before the
/// live bucket so repeated revisions inside `bucket_width` recompute directly
/// from sealed state without accumulating floating-point drift or staying
/// poisoned by a transient `NaN`.
#[doc(alias = "VWAP")]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct AnchoredVwap {
    buckets: FixedTimeBucket,
    sealed_price_volume: f64,
    sealed_volume: f64,
    price_volume: f64,
    volume: f64,
}

impl AnchoredVwap {
    pub fn new(bucket_width: Duration) -> Result<Self> {
        Ok(Self {
            buckets: FixedTimeBucket::new(bucket_width)?,
            sealed_price_volume: 0.0,
            sealed_volume: 0.0,
            price_volume: 0.0,
            volume: 0.0,
        })
    }

    pub fn bucket_width(&self) -> Duration {
        self.buckets.width()
    }
}

impl<T> Next<T> for AnchoredVwap
where
    T: High + Low + Close + Volume,
{
    type Output = Option<f64>;

    fn next(&mut self, (timestamp, input): (DateTime<Utc>, T)) -> Self::Output {
        match self.buckets.update(timestamp) {
            BucketUpdate::First => {
                self.sealed_price_volume = 0.0;
                self.sealed_volume = 0.0;
            }
            BucketUpdate::Append => {
                self.sealed_price_volume = self.price_volume;
                self.sealed_volume = self.volume;
            }
            BucketUpdate::Replace => {}
        }

        let current = point(timestamp, &input);
        self.price_volume = self.sealed_price_volume + current.price_volume;
        self.volume = self.sealed_volume + current.volume;
        value(self.price_volume, self.volume)
    }
}

impl<T> NextBatch<T> for AnchoredVwap where T: Copy + High + Low + Close + Volume {}

impl Reset for AnchoredVwap {
    fn reset(&mut self) {
        self.buckets.reset();
        self.sealed_price_volume = 0.0;
        self.sealed_volume = 0.0;
        self.price_volume = 0.0;
        self.volume = 0.0;
    }
}

impl Default for AnchoredVwap {
    fn default() -> Self {
        Self::new(Duration::from_secs(60)).unwrap()
    }
}

impl fmt::Display for AnchoredVwap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AnchoredVwap({}s buckets)",
            self.bucket_width().as_secs()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DataItem;
    use chrono::{Duration as ChronoDuration, TimeZone};

    fn bar(price: f64, volume: f64) -> DataItem {
        DataItem::builder()
            .open(price)
            .high(price)
            .low(price)
            .close(price)
            .volume(volume)
            .build()
            .unwrap()
    }

    #[test]
    fn anchored_vwap_replaces_current_bucket() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut vwap = AnchoredVwap::new(Duration::from_secs(60)).unwrap();
        assert_eq!(vwap.next((t, bar(10.0, 2.0))), Some(10.0));
        assert_eq!(
            vwap.next((t + ChronoDuration::seconds(30), bar(20.0, 2.0))),
            Some(20.0)
        );
        assert_eq!(
            vwap.next((t + ChronoDuration::minutes(1), bar(10.0, 2.0))),
            Some(15.0)
        );
    }

    #[test]
    fn rolling_vwap_returns_none_on_zero_volume_only_window_without_dust_blowup() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut vwap = RollingVwap::new(Duration::from_secs(120), Duration::from_secs(60)).unwrap();
        // Huge volume + tiny fractional volume to introduce float dust on subtraction.
        assert!(vwap.next((t, bar(100.0, 1e15))).is_some());
        assert!(vwap
            .next((t + ChronoDuration::minutes(1), bar(100.0, 0.1)))
            .is_some());
        // Advance past both active bars so only zero-volume bars remain.
        assert_eq!(
            vwap.next((t + ChronoDuration::minutes(2), bar(100.0, 0.0))),
            Some(100.0)
        );
        assert_eq!(
            vwap.next((t + ChronoDuration::minutes(3), bar(100.0, 0.0))),
            None
        );
        assert_eq!(
            vwap.next((t + ChronoDuration::minutes(4), bar(50.0, 2.0))),
            Some(50.0)
        );
    }

    #[test]
    fn anchored_vwap_sealed_snapshot_prevents_revision_drift_and_nan_poisoning() {
        #[derive(Clone, Copy)]
        struct RawBar(f64, f64);
        impl High for RawBar {
            fn high(&self) -> f64 {
                self.0
            }
        }
        impl Low for RawBar {
            fn low(&self) -> f64 {
                self.0
            }
        }
        impl Close for RawBar {
            fn close(&self) -> f64 {
                self.0
            }
        }
        impl Volume for RawBar {
            fn volume(&self) -> f64 {
                self.1
            }
        }

        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut vwap = AnchoredVwap::new(Duration::from_secs(60)).unwrap();
        assert_eq!(vwap.next((t, RawBar(10.0, 1.0))), Some(10.0));
        // Live bucket receives a huge revision, then a NaN revision, then settles to (20.0, 1.0).
        let t1 = t + ChronoDuration::minutes(1);
        let _ = vwap.next((t1, RawBar(100.0, 1e16)));
        assert!(vwap
            .next((t1 + ChronoDuration::seconds(10), RawBar(f64::NAN, 5.0)))
            .unwrap()
            .is_nan());
        assert_eq!(
            vwap.next((t1 + ChronoDuration::seconds(20), RawBar(20.0, 1.0))),
            Some(15.0)
        );
    }
}
