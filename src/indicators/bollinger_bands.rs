use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::errors::Result;
use crate::indicators::StandardDeviation as Sd;
use crate::{Next, NextBatch, Reset};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Bollinger Bands over an elapsed-time window.
///
/// For 3.x API compatibility, [`Next::next`] returns the single scalar band
/// `average + sd * multiplier` (upper band for positive `multiplier`, lower
/// band for negative `multiplier`, midline for `0.0`). Call [`Self::next_bands`]
/// to receive all three lines as [`BollingerBandsOutput`].
#[doc(alias = "BB")]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[derive(Debug, Clone)]
pub struct BollingerBands {
    duration: Duration,
    multiplier: f64,
    sd: Sd,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BollingerBandsOutput {
    pub average: f64,
    pub upper: f64,
    pub lower: f64,
}

impl BollingerBands {
    pub fn get_window(&self) -> VecDeque<(DateTime<Utc>, f64)> {
        self.sd.get_window()
    }

    pub fn new(duration: Duration, multiplier: f64) -> Result<Self> {
        if (duration.as_secs() == 0 && duration.subsec_nanos() == 0) || !multiplier.is_finite() {
            return Err(crate::errors::TaError::InvalidParameter);
        }
        Ok(Self {
            duration,
            multiplier,
            sd: Sd::new(duration)?,
        })
    }

    pub fn multiplier(&self) -> f64 {
        self.multiplier
    }

    /// Advances the indicator and returns the midline, upper, and lower bands.
    pub fn next_bands(&mut self, input: (DateTime<Utc>, f64)) -> BollingerBandsOutput {
        let sd = self.sd.next(input);
        let average = self.sd.mean();
        let spread = if self.multiplier == 0.0 {
            if sd.is_nan() {
                f64::NAN
            } else {
                0.0
            }
        } else {
            sd * self.multiplier.abs()
        };
        BollingerBandsOutput {
            average,
            upper: average + spread,
            lower: average - spread,
        }
    }
}

impl Next<f64> for BollingerBands {
    type Output = f64;

    /// Advances the indicator and returns `average + sd * multiplier`.
    ///
    /// Use [`Self::next_bands`] when you need `average`, `upper`, and `lower`
    /// together as [`BollingerBandsOutput`].
    fn next(&mut self, input: (DateTime<Utc>, f64)) -> Self::Output {
        let sd = self.sd.next(input);
        let mean = self.sd.mean();
        if self.multiplier == 0.0 {
            if sd.is_nan() {
                f64::NAN
            } else {
                mean
            }
        } else {
            mean + sd * self.multiplier
        }
    }
}

impl NextBatch<f64> for BollingerBands {}

impl Reset for BollingerBands {
    fn reset(&mut self) {
        self.sd.reset();
    }
}

impl Default for BollingerBands {
    fn default() -> Self {
        Self::new(Duration::from_secs(14 * 24 * 60 * 60), 2_f64).unwrap()
    }
}

impl fmt::Display for BollingerBands {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "BB({}s, {})", self.duration.as_secs(), self.multiplier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helper::*;
    use chrono::{TimeZone, Utc};

    test_indicator!(BollingerBands);

    #[test]
    fn test_new() {
        assert!(BollingerBands::new(Duration::from_secs(0), 2_f64).is_err());
        assert!(BollingerBands::new(Duration::from_secs(86400), f64::NAN).is_err());
        assert!(BollingerBands::new(Duration::from_secs(86400), f64::INFINITY).is_err());
        assert!(BollingerBands::new(Duration::from_secs(86400), f64::NEG_INFINITY).is_err());
        assert!(BollingerBands::new(Duration::from_secs(86400), -2_f64).is_ok());
        assert!(BollingerBands::new(Duration::from_secs(86400), 2_f64).is_ok()); // 1 day
        assert!(BollingerBands::new(Duration::from_secs(172800), 2_f64).is_ok());
        // 2 days
    }

    #[test]
    fn test_next() {
        let mut bb = BollingerBands::new(Duration::from_secs(3 * 86400), 2.0).unwrap(); // 3 days
        let now = Utc::now();

        let a = bb.next((now, 2.0));
        let b = bb.next((now + chrono::Duration::days(1), 5.0));
        let c = bb.next((now + chrono::Duration::days(2), 1.0));
        let d = bb.next((now + chrono::Duration::days(3), 6.25));

        assert_eq!(round(a), 2.0);
        assert_eq!(round(b), 6.5);
        assert_eq!(round(c), 6.066);
        assert_eq!(round(d), 8.562);
    }

    #[test]
    fn test_next_bands_returns_all_three_lines() {
        let mut bb = BollingerBands::new(Duration::from_secs(3 * 86400), 2.0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();

        let a = bb.next_bands((now, 2.0));
        assert_eq!(
            a,
            BollingerBandsOutput {
                average: 2.0,
                upper: 2.0,
                lower: 2.0
            }
        );

        let b = bb.next_bands((now + chrono::Duration::days(1), 5.0));
        assert_eq!(round(b.average), 3.5);
        assert_eq!(round(b.upper), 6.5);
        assert_eq!(round(b.lower), 0.5);
    }

    #[test]
    fn test_flat_series_never_nan() {
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
        let mut bb = BollingerBands::new(Duration::from_secs(3600), 2.0).unwrap();
        for i in 0..5 {
            let out = bb.next_bands((base + chrono::Duration::minutes(i), 100.10));
            assert_eq!(out.average, 100.10);
            assert_eq!(out.upper, 100.10);
            assert_eq!(out.lower, 100.10);
        }
    }

    #[test]
    fn test_nan_is_preserved_and_recovers_after_expiry() {
        let base = Utc.with_ymd_and_hms(2026, 1, 5, 21, 0, 0).unwrap();
        let mut bb = BollingerBands::new(Duration::from_secs(2 * 86_400), 2.0).unwrap();

        assert_eq!(bb.next((base, 10.0)), 10.0);
        let out = bb.next_bands((base + chrono::Duration::days(1), f64::NAN));
        assert!(out.average.is_nan());
        assert!(out.upper.is_nan());
        assert!(out.lower.is_nan());

        // Day 2 still has day 1's NaN in window.
        assert!(bb.next((base + chrono::Duration::days(2), 20.0)).is_nan());

        // Day 3 expires day 1's NaN, leaving [20.0, 30.0]: mean=25, sd=5, bands=[15, 35].
        let recovered = bb.next_bands((base + chrono::Duration::days(3), 30.0));
        assert_eq!(
            recovered,
            BollingerBandsOutput {
                average: 25.0,
                upper: 35.0,
                lower: 15.0
            }
        );
    }

    #[test]
    fn test_reset() {
        let mut bb = BollingerBands::new(Duration::from_secs(5 * 86400), 2.0_f64).unwrap(); // 5 days
        let now = Utc::now();

        let out = bb.next((now, 3.0));

        assert_eq!(out, 3.0);

        bb.next((now + chrono::Duration::days(1), 2.5));
        bb.next((now + chrono::Duration::days(2), 3.5));
        bb.next((now + chrono::Duration::days(3), 4.0));

        let out = bb.next((now + chrono::Duration::days(4), 2.0));

        assert_eq!(round(out), 4.414);

        bb.reset();
        let out = bb.next((now, 3.0));
        assert_eq!(out, 3.0);
    }

    #[test]
    fn test_default() {
        BollingerBands::default();
    }

    #[test]
    fn test_display() {
        let duration = Duration::from_secs(10 * 86400); // 10 days
        let bb = BollingerBands::new(duration, 3.0_f64).unwrap();
        assert_eq!(format!("{}", bb), format!("BB({}s, 3)", 10 * 86400));
    }
}
