use chrono::{DateTime, Utc};
use std::time::Duration;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BucketUpdate {
    First,
    Replace,
    Append,
}

/// Tracks fixed-width UTC buckets for indicators whose window does not imply a
/// sampling cadence, such as true range and crossovers.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub(crate) struct FixedTimeBucket {
    width: Duration,
    current: Option<i128>,
}

impl FixedTimeBucket {
    pub(crate) fn new(width: Duration) -> crate::errors::Result<Self> {
        if width.is_zero() {
            return Err(crate::errors::TaError::InvalidParameter);
        }
        Ok(Self {
            width,
            current: None,
        })
    }

    pub(crate) fn update(&mut self, timestamp: DateTime<Utc>) -> BucketUpdate {
        let width_nanos = super::duration_nanos(self.width);
        let ts_nanos = super::timestamp_nanos(timestamp);
        let bucket = ts_nanos.div_euclid(width_nanos);

        let update = match self.current {
            None => BucketUpdate::First,
            Some(current) if current == bucket => BucketUpdate::Replace,
            Some(_) => BucketUpdate::Append,
        };
        self.current = Some(bucket);
        update
    }

    pub(crate) fn reset(&mut self) {
        self.current = None;
    }

    pub(crate) fn width(&self) -> Duration {
        self.width
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn handles_out_of_order_timestamps_without_panicking() {
        let mut buckets = FixedTimeBucket::new(Duration::from_secs(60)).unwrap();
        let t1 = Utc.with_ymd_and_hms(2026, 1, 1, 10, 2, 0).unwrap();
        let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 10, 1, 0).unwrap();
        assert_eq!(buckets.update(t1), BucketUpdate::First);
        assert_eq!(buckets.update(t0), BucketUpdate::Append);
        assert_eq!(
            buckets.update(t0 + chrono::Duration::seconds(30)),
            BucketUpdate::Replace
        );
    }

    #[test]
    fn handles_nanosecond_buckets_beyond_i64_range() {
        let mut buckets = FixedTimeBucket::new(Duration::from_nanos(1)).unwrap();
        let t_far_1 = Utc.with_ymd_and_hms(2500, 1, 1, 0, 0, 0).unwrap();
        let t_far_2 = t_far_1 + chrono::Duration::nanoseconds(1);
        assert_eq!(buckets.update(t_far_1), BucketUpdate::First);
        assert_eq!(buckets.update(t_far_1), BucketUpdate::Replace);
        assert_eq!(buckets.update(t_far_2), BucketUpdate::Append);
    }
}
