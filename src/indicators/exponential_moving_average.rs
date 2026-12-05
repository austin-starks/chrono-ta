use std::fmt;
use std::time::Duration;

use crate::errors::{Result, TaError};
use crate::indicators::AdaptiveTimeDetector;
use crate::simd::ema::ema_continuation_into;
use crate::{Next, NextBatch, Reset};
use chrono::{DateTime, Utc};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[doc(alias = "EMA")]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct ExponentialMovingAverage {
    duration: Duration,
    k: f64,
    current: f64,
    is_new: bool,
    detector: AdaptiveTimeDetector,
    last_value: f64,
    /// EMA value sealed before the current bucket began (`None` before the
    /// second bucket). Same-bucket revisions recompute directly from this
    /// value instead of inverting `(current - k * last_value) / (1 - k)`.
    #[cfg_attr(feature = "serde", serde(default))]
    prev_current: Option<f64>,
    /// True while the indicator has seen observations in only its first bucket.
    /// Kept separate from `prev_current.is_none()` so legacy state deserialized
    /// without these fields still uses the backward-compatible fallback.
    #[cfg_attr(feature = "serde", serde(default))]
    is_first_bucket: bool,
}

impl ExponentialMovingAverage {
    pub fn new(duration: Duration) -> Result<Self> {
        if duration.as_secs() == 0 && duration.subsec_nanos() == 0 {
            Err(TaError::InvalidParameter)
        } else {
            // Derive the period unit directly from the detector's effective bucket
            // cadence so EMA's smoothing factor always matches how often distinct
            // observations are appended:
            // - < 5 minutes: 1-second buckets
            // - 5 minutes .. < 1 day: 1-minute (60s) buckets
            // - >= 1 day: daily (86400s) buckets
            let detector = AdaptiveTimeDetector::new(duration);
            let unit_seconds = detector.bucket_width_secs();

            // Clamp periods >= 1.0 so sub-second durations cannot yield k > 1.0
            // (which would cause overshoot and instability).
            let periods = (duration.as_secs_f64() / unit_seconds).max(1.0);

            Ok(Self {
                duration,
                k: 2.0 / (periods + 1.0),
                current: 0.0,
                is_new: true,
                detector,
                last_value: 0.0,
                prev_current: None,
                is_first_bucket: false,
            })
        }
    }

    /// Create an EMA whose bucket replacement follows `duration`, using an
    /// explicit smoothing `periods` count (`k = 2 / (periods + 1)`).
    ///
    /// Useful when the caller's observation cadence differs from the detector's
    /// default bucket width (for example, smoothing 5-minute bars over a
    /// 15-minute window with `periods = 3.0`, or smoothing 1-minute bars over
    /// a 3-minute window with `periods = 3.0`).
    pub fn with_periods(duration: Duration, periods: f64) -> Result<Self> {
        if (duration.as_secs() == 0 && duration.subsec_nanos() == 0)
            || !periods.is_finite()
            || periods < 1.0
        {
            return Err(TaError::InvalidParameter);
        }
        Ok(Self {
            duration,
            k: 2.0 / (periods + 1.0),
            current: 0.0,
            is_new: true,
            detector: AdaptiveTimeDetector::new(duration),
            last_value: 0.0,
            prev_current: None,
            is_first_bucket: false,
        })
    }
}

impl Next<f64> for ExponentialMovingAverage {
    type Output = f64;

    fn next(&mut self, (timestamp, value): (DateTime<Utc>, f64)) -> Self::Output {
        // Check if we should replace the last value (same time bucket)
        let should_replace = self.detector.should_replace(timestamp);

        if should_replace && !self.is_new {
            if self.is_first_bucket {
                // First bucket has no prior EMA state; a revision replaces the seed directly.
                self.current = value;
            } else if let Some(prev) = self.prev_current {
                self.current = if self.k == 1.0 {
                    value
                } else {
                    (self.k * value) + ((1.0 - self.k) * prev)
                };
            } else {
                // Legacy fallback only for state deserialized without `prev_current`
                // and `is_first_bucket`.
                if self.k == 1.0 {
                    self.prev_current = Some(value);
                    self.current = value;
                } else {
                    let old_current = (self.current - self.k * self.last_value) / (1.0 - self.k);
                    self.prev_current = Some(old_current);
                    self.current = (self.k * value) + ((1.0 - self.k) * old_current);
                }
            }
        } else if self.is_new {
            self.is_new = false;
            self.is_first_bucket = true;
            self.prev_current = None;
            self.current = value;
        } else {
            self.is_first_bucket = false;
            self.prev_current = Some(self.current);
            self.current = if self.k == 1.0 {
                value
            } else {
                (self.k * value) + ((1.0 - self.k) * self.current)
            };
        }

        self.last_value = value;
        self.current
    }
}

impl NextBatch<f64> for ExponentialMovingAverage {
    /// SIMD-accelerated batch path. Falls back to the default scalar
    /// `Next::next` loop if any timestamp in `inputs` would trigger
    /// adaptive same-bucket replacement, since the SIMD closed-form
    /// assumes no replacements within the batch.
    ///
    /// Output is bit-identical to repeatedly calling `next` on the same
    /// inputs (modulo the reordered floating-point ops in the SIMD
    /// closed form, which agree to ~10 ULPs — verified by parity tests).
    fn next_batch(&mut self, inputs: &[(DateTime<Utc>, f64)]) -> Vec<f64> {
        if inputs.is_empty() {
            return Vec::new();
        }

        // Dry-run the detector on a clone to check whether any input
        // would trigger same-bucket replacement. The recurrence form
        // doesn't handle replacements, so we fall back to scalar if so.
        let mut probe = self.detector.clone();
        for &(ts, _) in inputs {
            if probe.should_replace(ts) {
                return inputs.iter().map(|&i| self.next(i)).collect();
            }
        }

        let values: Vec<f64> = inputs.iter().map(|&(_, v)| v).collect();
        let mut out = vec![0.0; values.len()];
        let prior_current = (!self.is_new).then_some(self.current);

        let cont_start = if self.is_new {
            // Bootstrap: first sample is emitted unsmoothed (matches
            // streaming `Next::next`).
            out[0] = values[0];
            self.is_new = false;
            self.is_first_bucket = true;
            self.prev_current = None;
            self.current = values[0];
            1
        } else {
            0
        };

        if cont_start < values.len() {
            ema_continuation_into(
                &values[cont_start..],
                self.k,
                self.current,
                &mut out[cont_start..],
            );
            self.is_first_bucket = false;
            self.prev_current = if out.len() >= 2 {
                Some(out[out.len() - 2])
            } else {
                prior_current
            };
            self.current = *out.last().expect("len > 0");
        }

        // Commit the probed detector walk directly (avoiding a second O(n) pass).
        self.detector = probe;
        self.last_value = values[values.len() - 1];

        out
    }
}

impl Reset for ExponentialMovingAverage {
    fn reset(&mut self) {
        self.current = 0.0;
        self.is_new = true;
        self.is_first_bucket = false;
        self.prev_current = None;
        self.detector.reset();
        self.last_value = 0.0;
    }
}

impl Default for ExponentialMovingAverage {
    fn default() -> Self {
        // Use std::time::Duration constructor
        Self::new(Duration::from_secs(14 * 24 * 60 * 60)).unwrap() // 14 days in seconds
    }
}

impl fmt::Display for ExponentialMovingAverage {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let days = self.duration.as_secs() / 86400;
        if days > 0 && self.duration.as_secs().is_multiple_of(86400) {
            write!(f, "EMA({} days)", days)
        } else {
            write!(f, "EMA({}s)", self.duration.as_secs())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn test_new() {
        assert!(ExponentialMovingAverage::new(Duration::from_secs(0)).is_err());
        assert!(ExponentialMovingAverage::new(Duration::from_secs(86400)).is_ok());
        // 1 day
    }

    #[test]
    fn test_next() {
        let mut ema = ExponentialMovingAverage::new(Duration::from_secs(3 * 86400)).unwrap(); // 3 days
        let now = Utc::now();

        assert_eq!(ema.next((now, 2.0)), 2.0);
        assert_eq!(ema.next((now + chrono::Duration::days(1), 5.0)), 3.5);
        assert_eq!(ema.next((now + chrono::Duration::days(2), 1.0)), 2.25);
        assert_eq!(ema.next((now + chrono::Duration::days(3), 6.25)), 4.25);
    }

    #[test]
    fn test_reset() {
        let mut ema = ExponentialMovingAverage::new(Duration::from_secs(5 * 86400)).unwrap(); // 5 days
        let now = Utc::now();

        assert_eq!(ema.next((now, 4.0)), 4.0);
        ema.next((now + chrono::Duration::days(1), 10.0));
        ema.next((now + chrono::Duration::days(2), 15.0));
        ema.next((now + chrono::Duration::days(3), 20.0));
        assert_ne!(ema.next((now + chrono::Duration::days(4), 4.0)), 4.0);

        ema.reset();
        assert_eq!(ema.next((now, 4.0)), 4.0);
    }

    #[test]
    fn test_default() {
        let _ema = ExponentialMovingAverage::default();
    }

    #[test]
    fn test_display() {
        let ema = ExponentialMovingAverage::new(Duration::from_secs(7 * 86400)).unwrap(); // 7 days
        assert_eq!(format!("{}", ema), "EMA(7 days)");
    }

    #[test]
    fn test_next_batch_matches_next_loop() {
        // SIMD next_batch must match scalar next() loop on regular-cadence
        // input across many sizes and durations.
        for n in [0usize, 1, 4, 5, 16, 17, 100, 1000] {
            for period_days in [1u64, 3, 7, 30, 90] {
                let duration = Duration::from_secs(period_days * 86400);
                let mut a = ExponentialMovingAverage::new(duration).unwrap();
                let mut b = ExponentialMovingAverage::new(duration).unwrap();

                let start = Utc::now();
                let inputs: Vec<(DateTime<Utc>, f64)> = (0..n)
                    .map(|i| {
                        (
                            start + chrono::Duration::days(i as i64),
                            100.0 + ((i as f64) * 0.13).sin() * 5.0,
                        )
                    })
                    .collect();

                let scalar_out: Vec<f64> = inputs.iter().map(|&i| a.next(i)).collect();
                let simd_out = b.next_batch(&inputs);

                assert_eq!(scalar_out.len(), simd_out.len());
                for (i, (s, v)) in scalar_out.iter().zip(simd_out.iter()).enumerate() {
                    let diff = (s - v).abs();
                    let tol = 1e-10 * s.abs().max(v.abs()).max(1.0);
                    assert!(
                        diff <= tol,
                        "n={} period={}d index={}: next()={} next_batch()={} diff={}",
                        n,
                        period_days,
                        i,
                        s,
                        v,
                        diff
                    );
                }

                // Internal state must agree post-batch — extending with
                // more `next()` calls should produce matching outputs.
                let extra_inputs: Vec<(DateTime<Utc>, f64)> = (n..n + 5)
                    .map(|i| {
                        (
                            start + chrono::Duration::days(i as i64),
                            42.0 + (i as f64).cos(),
                        )
                    })
                    .collect();
                for &inp in &extra_inputs {
                    let s = a.next(inp);
                    let v = b.next(inp);
                    let diff = (s - v).abs();
                    let tol = 1e-10 * s.abs().max(v.abs()).max(1.0);
                    assert!(
                        diff <= tol,
                        "post-batch state diverged: scalar={} simd={}",
                        s,
                        v
                    );
                }
            }
        }
    }

    #[test]
    fn test_next_batch_falls_back_on_replacement() {
        // Two timestamps inside the same intraday bucket would trigger
        // adaptive replacement. The SIMD path must fall back to scalar
        // and produce identical output to the scalar loop.
        let duration = Duration::from_secs(60 * 60); // 1 hour EMA
        let mut a = ExponentialMovingAverage::new(duration).unwrap();
        let mut b = ExponentialMovingAverage::new(duration).unwrap();

        let start = Utc::now();
        let inputs = vec![
            (start, 100.0),
            (start + chrono::Duration::minutes(1), 101.0),
            (start + chrono::Duration::minutes(1), 102.0), // same bucket → replace
            (start + chrono::Duration::minutes(2), 103.0),
        ];

        let scalar: Vec<f64> = inputs.iter().map(|&i| a.next(i)).collect();
        let batch = b.next_batch(&inputs);

        for (s, v) in scalar.iter().zip(batch.iter()) {
            assert!((s - v).abs() < 1e-12, "scalar={} batch={}", s, v);
        }
    }

    #[test]
    fn test_intraday_instability() {
        // 30 minute EMA
        // Old formula: k = 2 / (days + 1) = 2 / (0.02 + 1) = 1.96 (> 1.0, unstable)
        // New formula: k = 2 / (periods + 1) = 2 / (30 + 1) = 0.0645 (stable)
        let mut ema = ExponentialMovingAverage::new(Duration::from_secs(30 * 60)).unwrap();
        let now = Utc::now();

        // Feed constant value 100.0
        ema.next((now, 100.0));

        // Step change to 110.0
        let val_step = ema.next((now + chrono::Duration::minutes(1), 110.0));

        // With k ~ 0.0645:
        // val = 0.0645 * 110 + (1 - 0.0645) * 100
        // val = 7.095 + 93.55 = 100.645

        // With old buggy k ~ 1.96:
        // val = 1.96 * 110 + (1 - 1.96) * 100
        // val = 215.6 - 96 = 119.6 (Overshoot)

        assert!(
            val_step < 110.0,
            "EMA overshot the target value! Value: {}",
            val_step
        );
        assert!(
            val_step > 100.0,
            "EMA did not increase! Value: {}",
            val_step
        );
    }

    #[test]
    fn test_first_bar_replacement_matches_final_bars_only() {
        use chrono::TimeZone;

        // 9-day EMA: k = 2 / (9 + 1) = 0.2.
        // Path 1: day 1 opens at 100, revised to 110 in the same session, day 2 closes at 120.
        // Path 2: day 1 closes at 110, day 2 closes at 120.
        // Both paths describe the same final bars and must yield 110.0 then 112.0.
        let duration = Duration::from_secs(9 * 86400);
        let day1_open = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let day1_close = Utc.with_ymd_and_hms(2026, 1, 5, 21, 0, 0).unwrap();
        let day2_close = Utc.with_ymd_and_hms(2026, 1, 6, 21, 0, 0).unwrap();

        let mut corrected = ExponentialMovingAverage::new(duration).unwrap();
        assert_eq!(corrected.next((day1_open, 100.0)), 100.0);
        assert_eq!(corrected.next((day1_close, 110.0)), 110.0);
        assert_eq!(corrected.next((day2_close, 120.0)), 112.0);

        let mut final_only = ExponentialMovingAverage::new(duration).unwrap();
        assert_eq!(final_only.next((day1_close, 110.0)), 110.0);
        assert_eq!(final_only.next((day2_close, 120.0)), 112.0);

        // 3-day EMA: 2.0 at open revised to 5.0 at close must yield 5.0.
        let mut ema3 = ExponentialMovingAverage::new(Duration::from_secs(3 * 86400)).unwrap();
        assert_eq!(ema3.next((day1_open, 2.0)), 2.0);
        assert_eq!(ema3.next((day1_close, 5.0)), 5.0);
    }

    #[test]
    fn test_post_batch_same_bucket_revision_matches_scalar() {
        use chrono::TimeZone;

        let duration = Duration::from_secs(9 * 86400);
        let day1 = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let day2_open = Utc.with_ymd_and_hms(2026, 1, 6, 14, 30, 0).unwrap();
        let day2_close = Utc.with_ymd_and_hms(2026, 1, 6, 21, 0, 0).unwrap();

        let mut batched = ExponentialMovingAverage::new(duration).unwrap();
        batched.next_batch(&[(day1, 100.0), (day2_open, 120.0)]);
        let after_batch_rev = batched.next((day2_close, 110.0));

        let mut scalar = ExponentialMovingAverage::new(duration).unwrap();
        scalar.next((day1, 100.0));
        scalar.next((day2_open, 120.0));
        let after_scalar_rev = scalar.next((day2_close, 110.0));

        assert!((after_batch_rev - after_scalar_rev).abs() < 1e-12);
        assert!((after_batch_rev - 102.0).abs() < 1e-12);

        // Single-element batch followed by same-bucket first-bar revision.
        let mut single_batch = ExponentialMovingAverage::new(duration).unwrap();
        single_batch.next_batch(&[(day1, 100.0)]);
        assert_eq!(
            single_batch.next((day1 + chrono::Duration::hours(2), 110.0)),
            110.0
        );
    }

    #[test]
    fn test_sub_minute_durations_are_stable() {
        use chrono::TimeZone;

        let base = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();

        // 30-second EMA previously computed periods = 0.5 -> k = 1.333 > 1.0,
        // causing 100 -> 110 to overshoot to 113.33.
        let mut ema30s = ExponentialMovingAverage::new(Duration::from_secs(30)).unwrap();
        assert_eq!(ema30s.next((base, 100.0)), 100.0);
        let step = ema30s.next((base + chrono::Duration::seconds(1), 110.0));
        assert!(
            step > 100.0 && step < 110.0,
            "30s EMA must stay strictly between 100 and 110, got {step}"
        );

        // 1-second and sub-second durations must clamp k <= 1.0 (never overshoot).
        for dur in [Duration::from_secs(1), Duration::from_millis(500)] {
            let mut ema = ExponentialMovingAverage::new(dur).unwrap();
            assert_eq!(ema.next((base, 100.0)), 100.0);
            let step = ema.next((base + chrono::Duration::seconds(1), 110.0));
            assert!(
                (100.0..=110.0).contains(&step),
                "EMA({dur:?}) overshot: got {step}"
            );
        }
    }

    #[test]
    fn test_duration_boundaries_align_with_detector_bucket_width() {
        use chrono::TimeZone;

        let base = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();

        // 59s vs 60s: both use 1-second buckets (< 5 minutes), so 60s must smooth
        // continuously across the 1-minute mark rather than jumping to pass-through 110.
        let mut ema59 = ExponentialMovingAverage::new(Duration::from_secs(59)).unwrap();
        assert_eq!(ema59.next((base, 100.0)), 100.0);
        let v59 = ema59.next((base + chrono::Duration::seconds(1), 110.0));
        assert!((v59 - (100.0 + 10.0 * (2.0 / 60.0))).abs() < 1e-12);

        let mut ema60 = ExponentialMovingAverage::new(Duration::from_secs(60)).unwrap();
        assert_eq!(ema60.next((base, 100.0)), 100.0);
        let v60 = ema60.next((base + chrono::Duration::seconds(1), 110.0));
        assert!((v60 - (100.0 + 10.0 * (2.0 / 61.0))).abs() < 1e-12);
        assert!(v60 < v59, "longer 60s EMA should smooth more than 59s EMA");

        // 5-minute boundary: 299s uses 1s buckets (299 periods); 300s uses 60s buckets (5 periods).
        let mut ema299 = ExponentialMovingAverage::new(Duration::from_secs(299)).unwrap();
        assert_eq!(ema299.next((base, 100.0)), 100.0);
        let v299 = ema299.next((base + chrono::Duration::seconds(1), 110.0));
        assert!((v299 - (100.0 + 10.0 * (2.0 / 300.0))).abs() < 1e-12);

        let mut ema300 = ExponentialMovingAverage::new(Duration::from_secs(300)).unwrap();
        assert_eq!(ema300.next((base, 100.0)), 100.0);
        // Same 1-minute bucket replaces the seed; next minute applies k = 2 / (5 + 1) = 1/3.
        assert_eq!(
            ema300.next((base + chrono::Duration::seconds(1), 100.0)),
            100.0
        );
        let v300 = ema300.next((base + chrono::Duration::minutes(1), 110.0));
        assert!((v300 - (100.0 + 10.0 * (2.0 / 6.0))).abs() < 1e-12);

        // 1-day boundary: 86_399s uses 60s buckets; 86_400s uses daily buckets.
        let mut ema_sub_day = ExponentialMovingAverage::new(Duration::from_secs(86_399)).unwrap();
        assert_eq!(ema_sub_day.next((base, 100.0)), 100.0);
        let v_sub_day = ema_sub_day.next((base + chrono::Duration::minutes(1), 110.0));
        let expected_sub_day = 100.0 + 10.0 * (2.0 / (86_399.0 / 60.0 + 1.0));
        assert!((v_sub_day - expected_sub_day).abs() < 1e-12);

        let mut ema_one_day = ExponentialMovingAverage::new(Duration::from_secs(86_400)).unwrap();
        assert_eq!(ema_one_day.next((base, 100.0)), 100.0);
        // Same session replaces seed; next session has periods = 1 -> k = 1.0.
        assert_eq!(
            ema_one_day.next((base + chrono::Duration::minutes(1), 100.0)),
            100.0
        );
        assert_eq!(
            ema_one_day.next((base + chrono::Duration::days(1), 110.0)),
            110.0
        );

        let mut ema_two_day =
            ExponentialMovingAverage::new(Duration::from_secs(2 * 86_400)).unwrap();
        assert_eq!(ema_two_day.next((base, 100.0)), 100.0);
        let v_two_day = ema_two_day.next((base + chrono::Duration::days(1), 110.0));
        assert!((v_two_day - (100.0 + 10.0 * (2.0 / 3.0))).abs() < 1e-12);
    }

    #[test]
    fn test_with_periods_explicit_smoothing() {
        use chrono::TimeZone;
        assert!(ExponentialMovingAverage::with_periods(Duration::from_secs(0), 3.0).is_err());
        assert!(ExponentialMovingAverage::with_periods(Duration::from_secs(900), 0.5).is_err());
        assert!(
            ExponentialMovingAverage::with_periods(Duration::from_secs(900), f64::NAN).is_err()
        );

        // 15-minute window of 5-minute candles: periods = 3.0 -> k = 0.5.
        let mut ema =
            ExponentialMovingAverage::with_periods(Duration::from_secs(900), 3.0).unwrap();
        let base = Utc.with_ymd_and_hms(2024, 1, 1, 14, 30, 0).unwrap();
        assert_eq!(ema.next((base, 100.0)), 100.0);
        // Revision in same 1-minute bucket replaces seed cleanly.
        assert_eq!(
            ema.next((base + chrono::Duration::seconds(20), 102.0)),
            102.0
        );
        // Next 5-minute candle applies k = 0.5.
        assert!((ema.next((base + chrono::Duration::minutes(5), 110.0)) - 106.0).abs() < 1e-12);
    }

    #[test]
    fn test_next_batch_matches_streaming_on_nan_and_inf_without_backward_leak() {
        use chrono::TimeZone;
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let duration = Duration::from_secs(5 * 86_400);

        for special in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for pos in 0..8 {
                let mut inputs: Vec<(DateTime<Utc>, f64)> = (0..8)
                    .map(|i| (start + chrono::Duration::days(i as i64), 100.0 + i as f64))
                    .collect();
                inputs[pos].1 = special;

                let mut streaming = ExponentialMovingAverage::new(duration).unwrap();
                let mut batched = ExponentialMovingAverage::new(duration).unwrap();

                let s_out: Vec<f64> = inputs.iter().map(|&inp| streaming.next(inp)).collect();
                let b_out = batched.next_batch(&inputs);

                for i in 0..inputs.len() {
                    if i < pos {
                        assert!(
                            b_out[i].is_finite(),
                            "special={special} at pos={pos} leaked backward into index {i}"
                        );
                    }
                    if s_out[i].is_nan() {
                        assert!(b_out[i].is_nan());
                    } else {
                        assert!(
                            s_out[i] == b_out[i]
                                || (s_out[i] - b_out[i]).abs() <= 1e-12 * s_out[i].abs().max(1.0),
                            "mismatch at pos={pos} idx={i}: streaming={} batch={}",
                            s_out[i],
                            b_out[i]
                        );
                    }
                }
            }
        }
    }
}
