//! Sliding-window aggregation (SWAG) over an associative monoid.
//!
//! Used by `MaxDrawdown` / `MaxDrawup` to replace their O(W)-per-bar full
//! window rescan with amortized O(1)-per-op maintenance, while producing
//! bit-identical output (see the randomized equivalence tests in each
//! indicator). The aggregates assume strictly positive inputs (prices /
//! equity), which is the only domain the indicators are fed.

use std::collections::VecDeque;

use chrono::{DateTime, Utc};

/// A segment aggregate that forms a monoid under [`combine`](WindowAggregate::combine).
/// `self` is the older (left) segment, `other` the newer (right) one; order matters.
pub trait WindowAggregate: Clone {
    fn leaf(value: f64) -> Self;
    fn combine(&self, other: &Self) -> Self;
    /// The metric the indicator reports, as a 0..1 ratio (pre-`*100`).
    fn ratio(&self) -> f64;
}

/// Two-stack sliding-window aggregation supporting `push_back` + `pop_front`
/// in amortized O(1). Each stack entry caches the running aggregate so the
/// whole-window aggregate is one `combine` away.
#[derive(Debug, Clone)]
pub struct MonoidWindow<A: WindowAggregate> {
    front: Vec<(f64, A)>, // pop side; top = oldest, agg covers self..bottom (old->new)
    back: Vec<(f64, A)>,  // push side; top = newest, agg covers bottom..self (old->new)
}

impl<A: WindowAggregate> Default for MonoidWindow<A> {
    fn default() -> Self {
        Self {
            front: Vec::new(),
            back: Vec::new(),
        }
    }
}

impl<A: WindowAggregate> MonoidWindow<A> {
    pub fn clear(&mut self) {
        self.front.clear();
        self.back.clear();
    }

    pub fn push_back(&mut self, value: f64) {
        let leaf = A::leaf(value);
        let agg = match self.back.last() {
            Some((_, below)) => below.combine(&leaf),
            None => leaf,
        };
        self.back.push((value, agg));
    }

    pub fn pop_front(&mut self) -> Option<f64> {
        if self.front.is_empty() {
            // Rotate `back` (old->new bottom->top) into `front` so its top is oldest.
            let mut acc: Option<A> = None;
            while let Some((value, _)) = self.back.pop() {
                let leaf = A::leaf(value);
                let agg = match &acc {
                    Some(below) => leaf.combine(below),
                    None => leaf,
                };
                acc = Some(agg.clone());
                self.front.push((value, agg));
            }
        }
        self.front.pop().map(|(value, _)| value)
    }

    /// Whole-window aggregate (`front` is older, `back` is newer), or `None` if empty.
    pub fn aggregate(&self) -> Option<A> {
        match (self.front.last(), self.back.last()) {
            (Some((_, f)), Some((_, b))) => Some(f.combine(b)),
            (Some((_, f)), None) => Some(f.clone()),
            (None, Some((_, b))) => Some(b.clone()),
            (None, None) => None,
        }
    }
}

/// Maximum drawdown aggregate: peak-to-trough decline, peak before trough.
///
/// Defined for positive price / equity series. Non-positive peaks (`max <= 0.0`)
/// contribute `0.0` instead of dividing by zero or inverting signs, and `NaN`
/// propagates until all `NaN` observations expire from the window.
#[derive(Debug, Clone)]
pub struct DrawdownAgg {
    min: f64,
    highest_peak: f64,
    lowest_peak: f64,
    ratio: f64,
}

impl WindowAggregate for DrawdownAgg {
    fn leaf(value: f64) -> Self {
        if value.is_nan() {
            Self {
                min: f64::NAN,
                highest_peak: f64::NAN,
                lowest_peak: f64::NAN,
                ratio: f64::NAN,
            }
        } else {
            Self {
                min: value,
                highest_peak: if value.is_finite() {
                    value.max(0.0)
                } else {
                    0.0
                },
                lowest_peak: if value.is_finite() && value > 0.0 {
                    value
                } else {
                    f64::INFINITY
                },
                ratio: 0.0,
            }
        }
    }

    fn combine(&self, other: &Self) -> Self {
        if self.ratio.is_nan() || other.ratio.is_nan() {
            return Self {
                min: f64::NAN,
                highest_peak: f64::NAN,
                lowest_peak: f64::NAN,
                ratio: f64::NAN,
            };
        }
        // For a negative trough, the smallest eligible denominator gives the largest decline.
        let peak = if other.min < 0.0 {
            self.lowest_peak
        } else {
            self.highest_peak
        };
        let cross = if peak.is_finite() && peak > 0.0 {
            ((peak - other.min) / peak).max(0.0)
        } else {
            0.0
        };
        Self {
            min: self.min.min(other.min),
            highest_peak: self.highest_peak.max(other.highest_peak),
            lowest_peak: self.lowest_peak.min(other.lowest_peak),
            ratio: self.ratio.max(other.ratio).max(cross),
        }
    }

    fn ratio(&self) -> f64 {
        self.ratio
    }
}

#[inline]
fn nan_propagating_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

#[inline]
fn nan_propagating_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

/// Bare window extrema: highest high and lowest low. One `MonoidWindow` per
/// leg (highs, lows); the pair answers range queries in O(1).
///
/// Propagates `NaN` across combinations so any active `NaN` inside the window
/// yields `NaN` until it expires, matching `Maximum`/`Minimum`.
#[derive(Debug, Clone)]
pub struct MinMaxAgg {
    pub lo: f64,
    pub hi: f64,
}

impl WindowAggregate for MinMaxAgg {
    fn leaf(value: f64) -> Self {
        Self {
            lo: value,
            hi: value,
        }
    }

    fn combine(&self, other: &Self) -> Self {
        Self {
            lo: nan_propagating_min(self.lo, other.lo),
            hi: nan_propagating_max(self.hi, other.hi),
        }
    }

    /// No ratio metric for bare extrema; read [`MinMaxAgg::lo`]/[`MinMaxAgg::hi`].
    fn ratio(&self) -> f64 {
        0.0
    }
}

/// Paired high/low [`MonoidWindow`]s over committed (sealed) bars plus their
/// timestamps for lockstep expiry. The live bar stays out (see `MaxDrawdown`'s
/// `swag`): the caller commits the previous live bar on append, pops it
/// untouched on replace, and folds the live values in at query time via
/// [`SlidingExtrema::extremes`]. All ops amortized O(1).
#[derive(Debug, Clone, Default)]
pub struct SlidingExtrema {
    highs: MonoidWindow<MinMaxAgg>,
    lows: MonoidWindow<MinMaxAgg>,
    stamps: VecDeque<DateTime<Utc>>,
}

impl SlidingExtrema {
    pub fn commit(&mut self, timestamp: DateTime<Utc>, high: f64, low: f64) {
        self.highs.push_back(high);
        self.lows.push_back(low);
        self.stamps.push_back(timestamp);
    }

    pub fn expire_before(&mut self, cutoff_nanos: i128) {
        while self
            .stamps
            .front()
            .is_some_and(|&ts| super::timestamp_nanos(ts) <= cutoff_nanos)
        {
            self.stamps.pop_front();
            self.highs.pop_front();
            self.lows.pop_front();
        }
    }

    /// Highest high / lowest low over committed bars and the live bar.
    pub fn extremes(&self, live_high: f64, live_low: f64) -> (f64, f64) {
        let hi = self
            .highs
            .aggregate()
            .map_or(live_high, |agg| nan_propagating_max(agg.hi, live_high));
        let lo = self
            .lows
            .aggregate()
            .map_or(live_low, |agg| nan_propagating_min(agg.lo, live_low));
        (hi, lo)
    }

    pub fn clear(&mut self) {
        self.highs.clear();
        self.lows.clear();
        self.stamps.clear();
    }
}

/// Maximum drawup aggregate: trough-to-peak rise, trough before peak.
///
/// Defined for positive price / equity series. Tracks the minimum strictly
/// positive trough (`min_positive`) so non-positive observations (`<= 0.0`)
/// never produce `+Inf`, invert signs, or mask subsequent positive troughs.
/// `NaN` propagates until all `NaN` observations expire from the window.
#[derive(Debug, Clone)]
pub struct DrawupAgg {
    min_positive: f64,
    max: f64,
    ratio: f64,
}

impl WindowAggregate for DrawupAgg {
    fn leaf(value: f64) -> Self {
        if value.is_nan() {
            Self {
                min_positive: f64::NAN,
                max: f64::NAN,
                ratio: f64::NAN,
            }
        } else {
            Self {
                min_positive: if value > 0.0 { value } else { f64::INFINITY },
                max: value,
                ratio: 0.0,
            }
        }
    }

    fn combine(&self, other: &Self) -> Self {
        if self.ratio.is_nan() || other.ratio.is_nan() {
            return Self {
                min_positive: f64::NAN,
                max: f64::NAN,
                ratio: f64::NAN,
            };
        }
        let cross = if self.min_positive.is_finite() && self.min_positive > 0.0 {
            ((other.max - self.min_positive) / self.min_positive).max(0.0)
        } else {
            0.0
        };
        Self {
            min_positive: self.min_positive.min(other.min_positive),
            max: self.max.max(other.max),
            ratio: self.ratio.max(other.ratio).max(cross),
        }
    }

    fn ratio(&self) -> f64 {
        self.ratio
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawdown_is_independent_of_window_grouping() {
        for (a, b, c, expected) in [(f64::INFINITY, 100.0, 50.0, 0.5), (1.0, 2.0, -1.0, 2.0)] {
            let (a, b, c) = (
                DrawdownAgg::leaf(a),
                DrawdownAgg::leaf(b),
                DrawdownAgg::leaf(c),
            );
            assert_eq!(a.combine(&b).combine(&c).ratio(), expected);
            assert_eq!(a.combine(&b.combine(&c)).ratio(), expected);
        }
    }

    #[test]
    fn drawdown_agg_guards_infinite_peak() {
        let combined = DrawdownAgg::leaf(f64::INFINITY).combine(&DrawdownAgg::leaf(10.0));
        assert!(!combined.ratio().is_nan());
        assert_eq!(combined.ratio(), 0.0);

        let mut window = MonoidWindow::<DrawdownAgg>::default();
        window.push_back(f64::INFINITY);
        window.push_back(10.0);
        let agg = window.aggregate().unwrap();
        assert!(!agg.ratio().is_nan());
        assert_eq!(agg.ratio(), 0.0);
    }

    #[test]
    fn min_max_agg_propagates_nan_and_recovers_on_expiry() {
        use chrono::TimeZone;

        let a = MinMaxAgg::leaf(10.0);
        let nan = MinMaxAgg::leaf(f64::NAN);
        let b = MinMaxAgg::leaf(20.0);

        assert!(a.combine(&nan).hi.is_nan());
        assert!(a.combine(&nan).lo.is_nan());
        assert!(nan.combine(&b).hi.is_nan());
        assert!(nan.combine(&b).lo.is_nan());
        assert!(a.combine(&nan).combine(&b).hi.is_nan());
        assert!(a.combine(&nan.combine(&b)).hi.is_nan());

        let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let mut ext = SlidingExtrema::default();
        ext.commit(t0, 12.0, 8.0);
        ext.commit(t0 + chrono::Duration::days(1), f64::NAN, 9.0);
        let (hi, lo) = ext.extremes(15.0, 7.0);
        assert!(hi.is_nan());
        assert_eq!(lo, 7.0);

        // Expire both t0 and day 1 -> exact finite recovery.
        ext.expire_before(super::super::timestamp_nanos(
            t0 + chrono::Duration::days(1),
        ));
        assert_eq!(ext.extremes(15.0, 7.0), (15.0, 7.0));
    }
}
