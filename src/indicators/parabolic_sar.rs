use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use super::fixed_time_bucket::{BucketUpdate, FixedTimeBucket};
use crate::errors::{Result, TaError};
use crate::{Close, High, Low, Next, NextBatch, Reset};

/// Fixed-capacity stack ring holding at most the last two sealed extremes
/// (avoiding per-bar heap allocations).
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone, Copy, Default)]
struct LastTwo {
    values: [f64; 2],
    len: u8,
}

impl LastTwo {
    fn push(&mut self, value: f64) {
        match self.len {
            0 => {
                self.values[0] = value;
                self.len = 1;
            }
            1 => {
                self.values[1] = value;
                self.len = 2;
            }
            _ => {
                self.values[0] = self.values[1];
                self.values[1] = value;
            }
        }
    }

    fn as_slice(&self) -> &[f64] {
        &self.values[..usize::from(self.len).min(2)]
    }

    fn last(&self) -> Option<f64> {
        self.as_slice().last().copied()
    }

    fn clear(&mut self) {
        self.values = [0.0; 2];
        self.len = 0;
    }
}

/// Sealed-bucket state restored when a live-bar revision re-evaluates.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone, Copy)]
struct SarSnapshot {
    long: bool,
    extreme: Option<f64>,
    acceleration: f64,
    sar: Option<f64>,
    highs: LastTwo,
    lows: LastTwo,
}

/// Parabolic SAR over timestamped OHLC bars.
///
/// Standard Wilder formulation: in an uptrend SAR trails below as
/// `sar += af × (ep − sar)` with the extreme point ratcheted to each new
/// high and the acceleration factor stepping up by `step` (capped at
/// `maximum`) per new extreme; mirrored in a downtrend. The trend reverses
/// when the price crosses the SAR, and the new SAR seeds at the prior
/// extreme point clamped against the current and prior bar's high/low.
/// Starts long from the first bar.
///
/// Path-dependent state (trend, extreme point, acceleration factor, SAR) is
/// snapshotted on every new bucket. Revisions inside `bucket_width` restore
/// the snapshot before re-applying, so a live bar re-evaluates from the
/// sealed state instead of compounding onto its own earlier revision.
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct ParabolicSar {
    step: f64,
    maximum: f64,
    buckets: FixedTimeBucket,
    long: bool,
    extreme: Option<f64>,
    acceleration: f64,
    sar: Option<f64>,
    /// Highs/lows of the last two *sealed* buckets for Wilder's SAR clamp.
    /// The live bar seals into these on the next append; it never clamps
    /// itself. Restored with the snapshot on revision.
    highs: LastTwo,
    lows: LastTwo,
    live: Option<(f64, f64)>,
    snapshot: Option<SarSnapshot>,
}

impl ParabolicSar {
    pub fn new(bucket_width: Duration, step: f64, maximum: f64) -> Result<Self> {
        if bucket_width.is_zero() {
            return Err(TaError::InvalidParameter);
        }
        if !step.is_finite() || step <= 0.0 || !maximum.is_finite() || maximum < step {
            return Err(TaError::InvalidParameter);
        }
        Ok(Self {
            step,
            maximum,
            buckets: FixedTimeBucket::new(bucket_width)?,
            long: true,
            extreme: None,
            acceleration: step,
            sar: None,
            highs: LastTwo::default(),
            lows: LastTwo::default(),
            live: None,
            snapshot: None,
        })
    }
}

impl<T> Next<T> for ParabolicSar
where
    T: High + Low + Close,
{
    type Output = f64;

    fn next(&mut self, (timestamp, input): (DateTime<Utc>, T)) -> Self::Output {
        let update = self.buckets.update(timestamp);
        if matches!(update, BucketUpdate::First | BucketUpdate::Append) {
            if let Some((live_high, live_low)) = self.live.take() {
                self.highs.push(live_high);
                self.lows.push(live_low);
            }
            self.snapshot = Some(SarSnapshot {
                long: self.long,
                extreme: self.extreme,
                acceleration: self.acceleration,
                sar: self.sar,
                highs: self.highs,
                lows: self.lows,
            });
        } else if let Some(snap) = self.snapshot {
            self.long = snap.long;
            self.extreme = snap.extreme;
            self.acceleration = snap.acceleration;
            self.sar = snap.sar;
            self.highs = snap.highs;
            self.lows = snap.lows;
        }
        let (high, low) = (input.high(), input.low());
        if !high.is_finite() || !low.is_finite() {
            self.live = None;
            self.sar = Some(f64::NAN);
            return f64::NAN;
        }
        self.live = Some((high, low));

        // Seed from the first bar (or re-seed cleanly after a non-finite bar):
        // long with the low as the initial SAR.
        let mut sar = match self.sar {
            Some(sar) if sar.is_finite() && self.extreme.is_none_or(f64::is_finite) => sar,
            _ => {
                self.long = true;
                self.highs.clear();
                self.lows.clear();
                self.extreme = Some(high);
                self.acceleration = self.step;
                self.sar = Some(low);
                return low;
            }
        };
        let mut extreme = self.extreme.unwrap_or(if self.long { high } else { low });

        if self.long {
            if low < sar {
                self.long = false;
                self.extreme = Some(low);
                self.acceleration = self.step;
                // Wilder reversal clamp: short SAR cannot sit below the prior
                // extreme, current bar's high, or immediately preceding bar's high.
                sar = extreme.max(high);
                if let Some(prev_high) = self.highs.last() {
                    if prev_high.is_finite() {
                        sar = sar.max(prev_high);
                    }
                }
            } else {
                if high > extreme {
                    extreme = high;
                    self.acceleration = (self.acceleration + self.step).min(self.maximum);
                }
                sar += self.acceleration * (extreme - sar);
                if !sar.is_finite() {
                    self.live = None;
                    self.sar = Some(f64::NAN);
                    return f64::NAN;
                }
                // Wilder's clamp: never above the prior two sealed periods' lows.
                for &prior in self.lows.as_slice() {
                    if prior.is_finite() {
                        sar = sar.min(prior);
                    }
                }
                self.extreme = Some(extreme);
            }
        } else if high > sar {
            self.long = true;
            self.extreme = Some(high);
            self.acceleration = self.step;
            // Wilder reversal clamp: long SAR cannot sit above the prior
            // extreme, current bar's low, or immediately preceding bar's low.
            sar = extreme.min(low);
            if let Some(prev_low) = self.lows.last() {
                if prev_low.is_finite() {
                    sar = sar.min(prev_low);
                }
            }
        } else {
            if low < extreme {
                extreme = low;
                self.acceleration = (self.acceleration + self.step).min(self.maximum);
            }
            sar += self.acceleration * (extreme - sar);
            if !sar.is_finite() {
                self.live = None;
                self.sar = Some(f64::NAN);
                return f64::NAN;
            }
            // Wilder's clamp: never below the prior two sealed periods' highs.
            for &prior in self.highs.as_slice() {
                if prior.is_finite() {
                    sar = sar.max(prior);
                }
            }
            self.extreme = Some(extreme);
        }
        self.sar = Some(sar);
        sar
    }
}

impl<T> NextBatch<T> for ParabolicSar where T: Copy + High + Low + Close {}

impl Reset for ParabolicSar {
    fn reset(&mut self) {
        self.buckets.reset();
        self.long = true;
        self.extreme = None;
        self.acceleration = self.step;
        self.sar = None;
        self.highs.clear();
        self.lows.clear();
        self.live = None;
        self.snapshot = None;
    }
}

impl Default for ParabolicSar {
    fn default() -> Self {
        Self::new(Duration::from_secs(86_400), 0.02, 0.2).unwrap()
    }
}

impl fmt::Display for ParabolicSar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ParabolicSAR(step={}, max={})", self.step, self.maximum)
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
    fn uptrend_sar_trails_below_price() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut sar = ParabolicSar::default();
        let mut out = 0.0;
        for i in 0..6 {
            let c = 10.0 + i as f64;
            out = sar.next((t + chrono::Duration::days(i), bar(c + 0.5, c - 0.5, c)));
        }
        assert!(out < 15.0, "sar = {out}");
        assert!(sar.long);
    }

    #[test]
    fn crash_reverses_to_short() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut sar = ParabolicSar::default();
        for i in 0..4 {
            let c = 10.0 + i as f64;
            sar.next((t + chrono::Duration::days(i), bar(c + 0.5, c - 0.5, c)));
        }
        sar.next((t + chrono::Duration::days(4), bar(9.0, 3.0, 4.0)));
        assert!(!sar.long);
    }

    #[test]
    fn first_bar_revision_matches_final_bar_only() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut revised = ParabolicSar::default();
        revised.next((t, bar(12.0, 9.0, 11.0)));
        let r1 = revised.next((t + chrono::Duration::hours(2), bar(14.0, 10.0, 13.0)));
        let r2 = revised.next((t + chrono::Duration::days(1), bar(15.0, 12.0, 14.0)));

        let mut final_only = ParabolicSar::default();
        let f1 = final_only.next((t + chrono::Duration::hours(2), bar(14.0, 10.0, 13.0)));
        let f2 = final_only.next((t + chrono::Duration::days(1), bar(15.0, 12.0, 14.0)));

        assert_eq!(r1, f1);
        assert_eq!(r2, f2);
        assert_eq!(revised.long, final_only.long);
    }

    #[test]
    fn outside_reversal_bar_clamps_sar_against_current_and_prior_extremes() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut sar = ParabolicSar::default();
        // Bar 0: long, EP = 12, SAR = 10.
        assert_eq!(sar.next((t, bar(12.0, 10.0, 11.0))), 10.0);
        // Bar 1: outside reversal bar breaks below SAR=10 while also printing a new high 15.
        // Wilder reversal clamp must keep the new short SAR >= max(EP=12, cur_high=15, prev_high=12) = 15.
        let short_sar = sar.next((t + chrono::Duration::days(1), bar(15.0, 9.0, 9.5)));
        assert!(!sar.long);
        assert_eq!(short_sar, 15.0);

        // Bar 2: outside reversal bar breaks above SAR=15 while also printing a new low 6.
        // Wilder reversal clamp must keep the new long SAR <= min(EP=9, cur_low=6, prev_low=9) = 6.
        let long_sar = sar.next((t + chrono::Duration::days(2), bar(16.0, 6.0, 15.5)));
        assert!(sar.long);
        assert_eq!(long_sar, 6.0);
    }

    #[derive(Clone, Copy)]
    struct RawBar {
        high: f64,
        low: f64,
        close: f64,
    }

    impl High for RawBar {
        fn high(&self) -> f64 {
            self.high
        }
    }

    impl Low for RawBar {
        fn low(&self) -> f64 {
            self.low
        }
    }

    impl Close for RawBar {
        fn close(&self) -> f64 {
            self.close
        }
    }

    #[test]
    fn reseed_after_downtrend_nan_and_half_nan_starts_clean_uptrend() {
        let t = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut sar = ParabolicSar::default();

        // Drive ParabolicSar into a confirmed downtrend (long == false).
        for i in 0..4 {
            let c = 20.0 + i as f64;
            sar.next((
                t + chrono::Duration::days(i),
                RawBar {
                    high: c + 0.5,
                    low: c - 0.5,
                    close: c,
                },
            ));
        }
        sar.next((
            t + chrono::Duration::days(4),
            RawBar {
                high: 18.0,
                low: 10.0,
                close: 11.0,
            },
        ));
        sar.next((
            t + chrono::Duration::days(5),
            RawBar {
                high: 12.0,
                low: 8.0,
                close: 9.0,
            },
        ));
        assert!(!sar.long);

        // Feed a full NaN bar and half-NaN bars; none may leak into live/highs/lows.
        assert!(sar
            .next((
                t + chrono::Duration::days(6),
                RawBar {
                    high: f64::NAN,
                    low: f64::NAN,
                    close: f64::NAN,
                },
            ))
            .is_nan());
        assert!(sar.live.is_none());

        assert!(sar
            .next((
                t + chrono::Duration::days(7),
                RawBar {
                    high: 500.0,
                    low: f64::NAN,
                    close: f64::NAN,
                },
            ))
            .is_nan());
        assert!(sar.live.is_none());

        assert!(sar
            .next((
                t + chrono::Duration::days(8),
                RawBar {
                    high: f64::NAN,
                    low: 1.0,
                    close: f64::NAN,
                },
            ))
            .is_nan());
        assert!(sar.live.is_none());

        // Now feed rising finite bars and verify an exact clean uptrend re-seed
        // matching a brand-new ParabolicSar with no stale highs/lows or inverted long flag.
        let rising = [
            RawBar {
                high: 102.0,
                low: 100.0,
                close: 101.0,
            },
            RawBar {
                high: 105.0,
                low: 101.0,
                close: 104.0,
            },
            RawBar {
                high: 109.0,
                low: 104.0,
                close: 108.0,
            },
            RawBar {
                high: 114.0,
                low: 108.0,
                close: 113.0,
            },
        ];

        let mut fresh = ParabolicSar::default();
        for (idx, item) in rising.into_iter().enumerate() {
            let ts = t + chrono::Duration::days(9 + idx as i64);
            let got = sar.next((ts, item));
            let expected = fresh.next((ts, item));
            assert!(sar.long, "expected uptrend on post-NaN bar {idx}");
            assert_eq!(got, expected, "post-NaN bar {idx} diverged from fresh SAR");
        }
    }
}
