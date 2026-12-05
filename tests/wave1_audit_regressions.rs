use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
#[cfg(feature = "serde")]
use chrono_ta::indicators::{
    AccumulationDistribution, AverageTrueRange, ChaikinMoneyFlow, CrossAbove, CrossBelow,
    OnBalanceVolume, TrueRange,
};
use chrono_ta::indicators::{
    AnchoredVwap, BollingerBands, CommodityChannelIndex, DonchianChannel, ExponentialMovingAverage,
    IchimokuCloud, KeltnerChannel, Maximum, Minimum, MoneyFlowIndex, ParabolicSar, RateOfChange,
    RelativeStrengthIndex, RollingVwap, Stochastic, Supertrend, WilliamsR,
};
use chrono_ta::simd::{ema_continuation_into, rate_of_change as simd_roc};
use chrono_ta::{Close, High, Low, Next, NextBatch, Volume};

#[derive(Clone, Copy, Debug)]
struct RawBar {
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
}

impl RawBar {
    fn ohlc(high: f64, low: f64, close: f64) -> Self {
        Self {
            high,
            low,
            close,
            volume: 100.0,
        }
    }

    fn ohlcv(high: f64, low: f64, close: f64, volume: f64) -> Self {
        Self {
            high,
            low,
            close,
            volume,
        }
    }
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

impl Volume for RawBar {
    fn volume(&self) -> f64 {
        self.volume
    }
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap()
}

fn day(i: i64) -> DateTime<Utc> {
    t0() + ChronoDuration::days(i)
}

// ============================================================================
// H1: SlidingExtrema NaN propagation & recovery across all 4 indicators
// ============================================================================

#[test]
fn h1_stochastic_propagates_nan_and_recovers() {
    let mut s = Stochastic::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        1,
        1,
    )
    .unwrap();

    // All-NaN first bar must emit NaN (never fabricated 50.0).
    let first = s.next((day(0), RawBar::ohlc(f64::NAN, f64::NAN, f64::NAN)));
    assert!(first.k.is_nan(), "expected NaN k, got {}", first.k);
    assert!(first.d.is_nan(), "expected NaN d, got {}", first.d);

    // Same-bucket replacement with finite bar recovers immediately.
    let replaced = s.next((
        day(0) + ChronoDuration::hours(1),
        RawBar::ohlc(12.0, 8.0, 10.0),
    ));
    assert_eq!(replaced.k, 50.0);
    assert_eq!(replaced.d, 50.0);

    // Inject high-only NaN on day 1 -> must propagate NaN through SlidingExtrema.
    let nan_day1 = s.next((day(1), RawBar::ohlc(f64::NAN, 8.0, 10.0)));
    assert!(nan_day1.k.is_nan(), "high-NaN swallowed: {}", nan_day1.k);

    // Day 2 still has day 1's NaN inside the 2-day window.
    let still_nan = s.next((day(2), RawBar::ohlc(15.0, 9.0, 12.0)));
    assert!(
        still_nan.k.is_nan(),
        "committed NaN swallowed: {}",
        still_nan.k
    );

    // Day 3 expires day 1's NaN (<= cutoff), recovering exact finite value.
    // Remaining bars: day 2 (15, 9, 12) and day 3 (13, 10, 13) -> HH=15, LL=9, C=13 -> 4/6*100.
    let recovered = s.next((day(3), RawBar::ohlc(13.0, 10.0, 13.0)));
    assert!((recovered.k - 200.0 / 3.0).abs() < 1e-12);
    assert!((recovered.d - 200.0 / 3.0).abs() < 1e-12);

    // Flat window with NaN close must also emit NaN (not 50.0).
    let mut flat = Stochastic::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        1,
        1,
    )
    .unwrap();
    let flat_nan_close = flat.next((day(0), RawBar::ohlc(10.0, 10.0, f64::NAN)));
    assert!(flat_nan_close.k.is_nan());

    // Flat +Inf window (+Inf - +Inf is indeterminate) must emit NaN, not 50.0.
    let mut inf_flat = Stochastic::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        1,
        1,
    )
    .unwrap();
    let inf_out = inf_flat.next((
        day(0),
        RawBar::ohlc(f64::INFINITY, f64::INFINITY, f64::INFINITY),
    ));
    assert!(inf_out.k.is_nan());
}

#[test]
fn h1_williams_r_propagates_nan_and_recovers() {
    let mut w =
        WilliamsR::new(Duration::from_secs(2 * 86_400), Duration::from_secs(86_400)).unwrap();

    // All-NaN first bar must emit NaN (never fabricated -50.0).
    assert!(w
        .next((day(0), RawBar::ohlc(f64::NAN, f64::NAN, f64::NAN)))
        .is_nan());

    // Same-bucket replacement recovers immediately.
    assert_eq!(
        w.next((
            day(0) + ChronoDuration::hours(1),
            RawBar::ohlc(12.0, 8.0, 10.0)
        )),
        -50.0
    );

    // Low-only NaN propagates while in window, recovers on expiry.
    assert!(w
        .next((day(1), RawBar::ohlc(14.0, f64::NAN, 11.0)))
        .is_nan());
    assert!(w.next((day(2), RawBar::ohlc(15.0, 9.0, 12.0))).is_nan());

    // Day 3 expires day 1: HH=15, LL=9, C=15 -> 0.0.
    let recovered = w.next((day(3), RawBar::ohlc(15.0, 10.0, 15.0)));
    assert_eq!(recovered, 0.0);

    // Flat window with NaN close must emit NaN (not -50.0).
    let mut flat =
        WilliamsR::new(Duration::from_secs(2 * 86_400), Duration::from_secs(86_400)).unwrap();
    assert!(flat
        .next((day(0), RawBar::ohlc(10.0, 10.0, f64::NAN)))
        .is_nan());

    // Flat +Inf window must emit NaN (not -50.0).
    let mut inf_flat =
        WilliamsR::new(Duration::from_secs(2 * 86_400), Duration::from_secs(86_400)).unwrap();
    assert!(inf_flat
        .next((
            day(0),
            RawBar::ohlc(f64::INFINITY, f64::INFINITY, f64::INFINITY)
        ))
        .is_nan());
}

#[test]
fn h1_donchian_channel_propagates_nan_and_recovers() {
    let mut dc =
        DonchianChannel::new(Duration::from_secs(2 * 86_400), Duration::from_secs(86_400)).unwrap();

    let b0 = dc.next((day(0), RawBar::ohlc(12.0, 8.0, 10.0)));
    assert_eq!(b0.upper, 12.0);
    assert_eq!(b0.lower, 8.0);
    assert_eq!(b0.middle, 10.0);

    // Inject NaN on day 1 -> must NOT be swallowed by day 0's finite extremes.
    let b1 = dc.next((day(1), RawBar::ohlc(f64::NAN, f64::NAN, f64::NAN)));
    assert!(b1.upper.is_nan());
    assert!(b1.lower.is_nan());
    assert!(b1.middle.is_nan());

    // Day 2 still retains day 1's NaN in committed extrema.
    let b2 = dc.next((day(2), RawBar::ohlc(20.0, 15.0, 18.0)));
    assert!(b2.upper.is_nan());
    assert!(b2.lower.is_nan());
    assert!(b2.middle.is_nan());

    // Day 3 expires day 1's NaN -> exact finite recovery over [day 2, day 3].
    let b3 = dc.next((day(3), RawBar::ohlc(22.0, 16.0, 21.0)));
    assert_eq!(b3.upper, 22.0);
    assert_eq!(b3.lower, 15.0);
    assert_eq!(b3.middle, 18.5);
}

#[test]
fn h1_ichimoku_cloud_propagates_nan_with_staggered_window_recovery() {
    let mut ichi = IchimokuCloud::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(3 * 86_400),
        Duration::from_secs(4 * 86_400),
        Duration::from_secs(86_400),
    )
    .unwrap();

    let b0 = ichi.next((day(0), RawBar::ohlc(12.0, 8.0, 10.0)));
    assert_eq!(b0.tenkan, 10.0);

    // Day 1: NaN enters all three windows.
    let b1 = ichi.next((day(1), RawBar::ohlc(f64::NAN, 9.0, 10.0)));
    assert!(b1.tenkan.is_nan());
    assert!(b1.kijun.is_nan());
    assert!(b1.senkou_a.is_nan());
    assert!(b1.senkou_b.is_nan());

    // Day 2: NaN still in all three windows (age = 1d).
    let b2 = ichi.next((day(2), RawBar::ohlc(14.0, 10.0, 12.0)));
    assert!(b2.tenkan.is_nan());
    assert!(b2.kijun.is_nan());
    assert!(b2.senkou_b.is_nan());

    // Day 3: NaN exits conversion (2d), stays in base (3d) and span (4d).
    let b3 = ichi.next((day(3), RawBar::ohlc(16.0, 12.0, 14.0)));
    assert_eq!(b3.tenkan, 13.0);
    assert!(b3.kijun.is_nan());
    assert!(b3.senkou_a.is_nan());
    assert!(b3.senkou_b.is_nan());

    // Day 4: NaN exits base (3d), stays in span (4d).
    let b4 = ichi.next((day(4), RawBar::ohlc(18.0, 14.0, 16.0)));
    assert_eq!(b4.tenkan, 15.0);
    assert_eq!(b4.kijun, 14.0);
    assert_eq!(b4.senkou_a, 14.5);
    assert!(b4.senkou_b.is_nan());

    // Day 5: NaN exits span (4d) -> full recovery.
    let b5 = ichi.next((day(5), RawBar::ohlc(20.0, 16.0, 18.0)));
    assert!(b5.senkou_b.is_finite());
    assert_eq!(b5.senkou_b, 15.0);
}

// ============================================================================
// H2: Maximum & Minimum out-of-order timestamps
// ============================================================================

#[test]
fn h2_maximum_and_minimum_handle_out_of_order_timestamps_without_panic_or_corruption() {
    let base = t0();
    let sec = |s: i64| base + ChronoDuration::seconds(s);

    // Exact reproducer: (100, 10), (105, 5), out-of-order (102, 20), (106, 1), (114, 2), (115, 3)
    let mut max = Maximum::new(Duration::from_secs(10)).unwrap();
    let seq = [
        (100, 10.0),
        (105, 5.0),
        (102, 20.0),
        (106, 1.0),
        (114, 2.0),
        (115, 3.0),
    ];
    for &(s, v) in &seq {
        let got = max.next((sec(s), v));
        let expected = max
            .get_window()
            .iter()
            .map(|&(_, x)| x)
            .fold(f64::NEG_INFINITY, f64::max);
        assert_eq!(got, expected, "Maximum desynced at t={s}");
    }

    // Symmetrical Minimum reproducer
    let mut min = Minimum::new(Duration::from_secs(10)).unwrap();
    let min_seq = [
        (100, 10.0),
        (105, 25.0),
        (102, 1.0),
        (106, 30.0),
        (114, 20.0),
        (115, 15.0),
    ];
    for &(s, v) in &min_seq {
        let got = min.next((sec(s), v));
        let expected = min
            .get_window()
            .iter()
            .map(|&(_, x)| x)
            .fold(f64::INFINITY, f64::min);
        assert_eq!(got, expected, "Minimum desynced at t={s}");
    }
}

#[test]
fn h2_maximum_and_minimum_randomized_out_of_order_matches_authoritative_scan() {
    let mut state: u64 = 0xCAFE_BABE_1234_5678;
    let mut rng = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let base = t0();
    for &window_secs in &[5u64, 60, 3600, 3 * 86_400] {
        let mut max = Maximum::new(Duration::from_secs(window_secs)).unwrap();
        let mut min = Minimum::new(Duration::from_secs(window_secs)).unwrap();
        let mut cur_secs: i64 = 10_000_000;

        for step_idx in 0..1000 {
            let roll = rng() % 10;
            let ts_secs = if roll < 2 {
                // Out-of-order jump backwards within or beyond the window.
                cur_secs - (1 + (rng() % (window_secs * 2)) as i64)
            } else if roll < 4 {
                // Same-bucket revision (possibly slightly earlier or later).
                cur_secs
            } else {
                cur_secs += 1 + (rng() % (window_secs / 2 + 2)) as i64;
                cur_secs
            };
            let ts = base + ChronoDuration::seconds(ts_secs);
            let val = match rng() % 25 {
                0 => f64::NAN,
                1 => f64::INFINITY,
                2 => f64::NEG_INFINITY,
                _ => ((rng() % 2000) as f64) - 1000.0,
            };

            let got_max = max.next((ts, val));
            let got_min = min.next((ts, val));

            let exp_max = {
                let mut m = f64::NEG_INFINITY;
                for &(_, x) in max.get_window().iter() {
                    if x.is_nan() {
                        m = f64::NAN;
                        break;
                    }
                    m = m.max(x);
                }
                m
            };
            let exp_min = {
                let mut m = f64::INFINITY;
                for &(_, x) in min.get_window().iter() {
                    if x.is_nan() {
                        m = f64::NAN;
                        break;
                    }
                    m = m.min(x);
                }
                m
            };

            if exp_max.is_nan() {
                assert!(
                    got_max.is_nan(),
                    "max NaN mismatch at step {step_idx} w={window_secs}"
                );
            } else {
                assert_eq!(
                    got_max, exp_max,
                    "max mismatch at step {step_idx} w={window_secs}"
                );
            }

            if exp_min.is_nan() {
                assert!(
                    got_min.is_nan(),
                    "min NaN mismatch at step {step_idx} w={window_secs}"
                );
            } else {
                assert_eq!(
                    got_min, exp_min,
                    "min mismatch at step {step_idx} w={window_secs}"
                );
            }
        }
    }
}

// ============================================================================
// H3: FixedTimeBucket zero-width deserialization rejection
// ============================================================================

#[cfg(feature = "serde")]
#[test]
fn h3_deserializing_zero_width_fixed_time_bucket_returns_error_not_panic() {
    use serde::Serialize;

    // Craft a bincode payload for TrueRange whose inner FixedTimeBucket has width = Duration::ZERO.
    #[derive(Serialize)]
    struct PoisonedBucket {
        width: Duration,
        current: Option<[i64; 2]>,
    }

    #[derive(Serialize)]
    struct PoisonedTrueRange {
        buckets: PoisonedBucket,
        sealed_close: Option<f64>,
        current_close: Option<f64>,
    }

    let poisoned_tr = PoisonedTrueRange {
        buckets: PoisonedBucket {
            width: Duration::ZERO,
            current: None,
        },
        sealed_close: None,
        current_close: None,
    };
    let bytes = bincode::serialize(&poisoned_tr).unwrap();
    let result = bincode::deserialize::<TrueRange>(&bytes);
    assert!(
        result.is_err(),
        "deserializing zero-width FixedTimeBucket must fail with serde error"
    );

    // Also verify AnchoredVwap rejects a zero-width FixedTimeBucket.
    #[derive(Serialize)]
    struct PoisonedAnchoredVwap {
        buckets: PoisonedBucket,
        sealed_price_volume: f64,
        sealed_volume: f64,
        price_volume: f64,
        volume: f64,
    }
    let poisoned_vwap = PoisonedAnchoredVwap {
        buckets: PoisonedBucket {
            width: Duration::ZERO,
            current: Some([0, 0]),
        },
        sealed_price_volume: 0.0,
        sealed_volume: 0.0,
        price_volume: 0.0,
        volume: 0.0,
    };
    let vwap_bytes = bincode::serialize(&poisoned_vwap).unwrap();
    assert!(bincode::deserialize::<AnchoredVwap>(&vwap_bytes).is_err());

    // Also verify CrossAbove rejects a zero-width FixedTimeBucket.
    #[derive(Serialize)]
    struct PoisonedCrossAbove {
        buckets: PoisonedBucket,
        sealed_diff: Option<f64>,
        current_diff: Option<f64>,
    }
    let poisoned_cross = PoisonedCrossAbove {
        buckets: PoisonedBucket {
            width: Duration::ZERO,
            current: None,
        },
        sealed_diff: None,
        current_diff: None,
    };
    let cross_bytes = bincode::serialize(&poisoned_cross).unwrap();
    assert!(bincode::deserialize::<CrossAbove>(&cross_bytes).is_err());

    // Verify valid serialization round-trips cleanly across all 18 FixedTimeBucket indicators.
    let bar0 = RawBar::ohlcv(12.0, 8.0, 10.0, 50.0);
    let bar1 = RawBar::ohlcv(15.0, 9.0, 14.0, 75.0);
    let dur = Duration::from_secs(3 * 86_400);
    let bucket = Duration::from_secs(86_400);

    fn round_trip<T: serde::Serialize + serde::de::DeserializeOwned>(value: &T) -> T {
        bincode::deserialize(&bincode::serialize(value).unwrap()).unwrap()
    }

    macro_rules! check_rt {
        ($ind:expr, $i0:expr, $i1:expr) => {{
            let mut a = $ind;
            let _ = a.next($i0);
            let mut b = round_trip(&a);
            assert_eq!(a.next($i1), b.next($i1));
        }};
    }

    check_rt!(
        TrueRange::new(bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        AverageTrueRange::new(dur, bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        RollingVwap::new(dur, bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        AnchoredVwap::new(bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        Stochastic::new(dur, bucket, 2, 2).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        WilliamsR::new(dur, bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        DonchianChannel::new(dur, bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        IchimokuCloud::new(
            Duration::from_secs(2 * 86_400),
            Duration::from_secs(3 * 86_400),
            Duration::from_secs(4 * 86_400),
            bucket,
        )
        .unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        MoneyFlowIndex::new(dur, bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        CommodityChannelIndex::new(dur, bucket, 0.015).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        KeltnerChannel::new(dur, bucket, 2.0).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        Supertrend::new(dur, bucket, 3.0).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        ParabolicSar::new(bucket, 0.02, 0.2).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        CrossAbove::new(bucket).unwrap(),
        (day(0), (1.0, 2.0)),
        (day(1), (3.0, 2.0))
    );
    check_rt!(
        CrossBelow::new(bucket).unwrap(),
        (day(0), (3.0, 2.0)),
        (day(1), (1.0, 2.0))
    );
    check_rt!(
        OnBalanceVolume::new(bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        AccumulationDistribution::new(bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
    check_rt!(
        ChaikinMoneyFlow::new(dur, bucket).unwrap(),
        (day(0), bar0),
        (day(1), bar1)
    );
}

// ============================================================================
// M1: SIMD ema_continuation_into finite-input overflow & EMA/RSI batch parity
// ============================================================================

#[test]
fn m1_simd_ema_and_rsi_batch_do_not_overflow_on_large_finite_inputs() {
    // 1e308 with k = 0.2 -> previously unscaled xc = 1e308 * (1 + 0.8 + 0.64 + 0.512) > f64::MAX -> +Inf!
    let k = 2.0 / 15.0; // 14-day EMA
    let values = [1e308; 16];
    let mut out = vec![0.0; values.len()];
    ema_continuation_into(&values, k, 1e308, &mut out);
    for (i, &v) in out.iter().enumerate() {
        assert!(
            v.is_finite(),
            "ema_continuation_into overflowed at {i}: {v}"
        );
        assert!((v - 1e308).abs() <= 1e295, "unexpected drift at {i}: {v}");
    }

    // EMA::next_batch vs scalar EMA::next on large finite values
    let inputs: Vec<(DateTime<Utc>, f64)> = (0..20)
        .map(|i| {
            let v = if i % 2 == 0 { 1.0e308 } else { 0.5e308 };
            (day(i), v)
        })
        .collect();

    let dur = Duration::from_secs(14 * 86_400);
    let mut ema_scalar = ExponentialMovingAverage::new(dur).unwrap();
    let mut ema_batch = ExponentialMovingAverage::new(dur).unwrap();
    let s_ema: Vec<f64> = inputs.iter().map(|&inp| ema_scalar.next(inp)).collect();
    let b_ema = ema_batch.next_batch(&inputs);
    for (i, (&s, &b)) in s_ema.iter().zip(b_ema.iter()).enumerate() {
        assert!(
            s.is_finite() && b.is_finite(),
            "non-finite EMA at {i}: s={s} b={b}"
        );
        let tol = 1e-10 * s.abs().max(b.abs()).max(1.0);
        assert!(
            (s - b).abs() <= tol,
            "EMA parity mismatch at {i}: scalar={s} batch={b}"
        );
    }

    // RSI::next_batch vs scalar RSI::next on large finite oscillating values
    // (previously diverged by 32.3+ points due to gain/loss EMA overflow to +Inf!).
    let rsi_inputs: Vec<(DateTime<Utc>, f64)> = (0..25)
        .map(|i| {
            let v = match i % 3 {
                0 => 0.2e308,
                1 => 1.0e308,
                _ => 0.6e308,
            };
            (day(i), v)
        })
        .collect();
    let mut rsi_scalar = RelativeStrengthIndex::new(dur).unwrap();
    let mut rsi_batch = RelativeStrengthIndex::new(dur).unwrap();
    let s_rsi: Vec<f64> = rsi_inputs.iter().map(|&inp| rsi_scalar.next(inp)).collect();
    let b_rsi = rsi_batch.next_batch(&rsi_inputs);
    for (i, (&s, &b)) in s_rsi.iter().zip(b_rsi.iter()).enumerate() {
        assert!(
            s.is_finite() && b.is_finite(),
            "non-finite RSI at {i}: s={s} b={b}"
        );
        assert!(
            (s - b).abs() <= 1e-9,
            "RSI parity mismatch at {i}: scalar={s} batch={b}"
        );
    }
}

// ============================================================================
// M3: MoneyFlowIndex negative-price sign inversion
// ============================================================================

#[test]
fn m3_money_flow_index_handles_negative_prices_without_sign_inversion() {
    let dur = Duration::from_secs(5 * 86_400);
    let bucket = Duration::from_secs(86_400);

    // Strictly rising negative prices (-10 -> -8 -> -5): ALL positive flow -> MFI = 100.0.
    let mut rising = MoneyFlowIndex::new(dur, bucket).unwrap();
    let mut out = 0.0;
    for (i, &tp) in [-10.0, -8.0, -5.0].iter().enumerate() {
        out = rising.next((day(i as i64), RawBar::ohlcv(tp, tp, tp, 100.0)));
    }
    assert_eq!(out, 100.0, "rising negative prices must yield MFI 100.0");

    // Strictly falling negative prices (-5 -> -8 -> -10): ALL negative flow -> MFI = 0.0.
    let mut falling = MoneyFlowIndex::new(dur, bucket).unwrap();
    for (i, &tp) in [-5.0, -8.0, -10.0].iter().enumerate() {
        out = falling.next((day(i as i64), RawBar::ohlcv(tp, tp, tp, 100.0)));
    }
    assert_eq!(out, 0.0, "falling negative prices must yield MFI 0.0");

    // Mixed negative prices: -10 -> -5 (up, |mf|=500), -5 -> -10 (down, |mf|=1000).
    // MR = 500 / 1000 = 0.5 -> MFI = 100 - 100 / 1.5 = 33.333...
    let mut mixed = MoneyFlowIndex::new(dur, bucket).unwrap();
    mixed.next((day(0), RawBar::ohlcv(-10.0, -10.0, -10.0, 100.0)));
    assert_eq!(
        mixed.next((day(1), RawBar::ohlcv(-5.0, -5.0, -5.0, 100.0))),
        100.0
    );
    let mfi = mixed.next((day(2), RawBar::ohlcv(-10.0, -10.0, -10.0, 100.0)));
    assert!(
        (mfi - 100.0 / 3.0).abs() < 1e-12,
        "expected 33.333..., got {mfi}"
    );
}

// ============================================================================
// M4: +Inf -> NaN swallowing & non-finite guards
// ============================================================================

#[test]
fn m4_supertrend_guards_inf_and_recovers_after_expiry() {
    let mut st = Supertrend::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        2.0,
    )
    .unwrap();

    let b0 = st.next((day(0), RawBar::ohlc(11.0, 9.0, 10.0)));
    assert!(b0.value.is_finite());

    // +Inf high causes hl2=+Inf, atr=+Inf, basic_lower=+Inf - +Inf = NaN;
    // must NOT be swallowed by `.max(prev)`!
    let b1 = st.next((day(1), RawBar::ohlc(f64::INFINITY, 9.0, 10.0)));
    assert!(
        b1.value.is_nan(),
        "Supertrend swallowed +Inf -> NaN, got {}",
        b1.value
    );

    // Day 2 still has day 1's +Inf TR in the 2-day ATR window.
    let b2 = st.next((day(2), RawBar::ohlc(11.0, 9.0, 10.0)));
    assert!(b2.value.is_nan());

    // Day 3 expires day 1's +Inf from ATR -> clean finite recovery.
    let b3 = st.next((day(3), RawBar::ohlc(11.0, 9.0, 10.0)));
    assert!(
        b3.value.is_finite(),
        "Supertrend failed to recover after +Inf expiry: {}",
        b3.value
    );
}

#[test]
fn m4_parabolic_sar_guards_inf_and_reseeds_cleanly() {
    let mut sar = ParabolicSar::new(Duration::from_secs(86_400), 0.02, 0.2).unwrap();

    assert_eq!(sar.next((day(0), RawBar::ohlc(12.0, 10.0, 11.0))), 10.0);

    // +Inf high must emit NaN rather than poisoning extreme/+Inf clamped into stale prior low.
    let inf_out = sar.next((day(1), RawBar::ohlc(f64::INFINITY, 11.0, 12.0)));
    assert!(inf_out.is_nan(), "expected NaN on +Inf bar, got {inf_out}");

    // Subsequent finite bars must re-seed cleanly, matching a fresh ParabolicSar.
    let mut fresh = ParabolicSar::new(Duration::from_secs(86_400), 0.02, 0.2).unwrap();
    let finite_bars = [
        RawBar::ohlc(102.0, 100.0, 101.0),
        RawBar::ohlc(105.0, 101.0, 104.0),
        RawBar::ohlc(108.0, 103.0, 107.0),
    ];
    for (i, bar) in finite_bars.into_iter().enumerate() {
        let ts = day(2 + i as i64);
        assert_eq!(sar.next((ts, bar)), fresh.next((ts, bar)));
    }
}

#[test]
fn m4_vwap_propagates_nan_volume_and_price_and_recovers() {
    let mut rvwap =
        RollingVwap::new(Duration::from_secs(2 * 86_400), Duration::from_secs(86_400)).unwrap();
    let mut avwap = AnchoredVwap::new(Duration::from_secs(86_400)).unwrap();

    // Single bar with volume = NaN must yield Some(NaN), NOT None.
    assert!(rvwap
        .next((day(0), RawBar::ohlcv(10.0, 10.0, 10.0, f64::NAN)))
        .unwrap()
        .is_nan());
    assert!(avwap
        .next((day(0), RawBar::ohlcv(10.0, 10.0, 10.0, f64::NAN)))
        .unwrap()
        .is_nan());

    // Same-bucket replacement with finite bar recovers immediately.
    assert_eq!(
        rvwap.next((
            day(0) + ChronoDuration::hours(1),
            RawBar::ohlcv(10.0, 10.0, 10.0, 2.0)
        )),
        Some(10.0)
    );
    assert_eq!(
        avwap.next((
            day(0) + ChronoDuration::hours(1),
            RawBar::ohlcv(10.0, 10.0, 10.0, 2.0)
        )),
        Some(10.0)
    );

    // Day 1: volume = NaN after finite day 0 must yield Some(NaN), not silently ignore!
    assert!(rvwap
        .next((day(1), RawBar::ohlcv(20.0, 20.0, 20.0, f64::NAN)))
        .unwrap()
        .is_nan());
    assert!(avwap
        .next((day(1), RawBar::ohlcv(20.0, 20.0, 20.0, f64::NAN)))
        .unwrap()
        .is_nan());

    // Day 2: RollingVwap still holds day 1's NaN; Day 3 expires day 1 and recovers.
    assert!(rvwap
        .next((day(2), RawBar::ohlcv(30.0, 30.0, 30.0, 1.0)))
        .unwrap()
        .is_nan());
    assert_eq!(
        rvwap.next((day(3), RawBar::ohlcv(50.0, 50.0, 50.0, 1.0))),
        Some(40.0)
    );

    // Zero volume with NaN price must also propagate Some(NaN).
    let mut rvwap2 =
        RollingVwap::new(Duration::from_secs(2 * 86_400), Duration::from_secs(86_400)).unwrap();
    assert!(rvwap2
        .next((day(0), RawBar::ohlcv(f64::NAN, 10.0, 10.0, 0.0)))
        .unwrap()
        .is_nan());
}

#[test]
fn m4_rate_of_change_and_simd_roc_propagate_nan() {
    // Single-bar NaN emits NaN (not 0.0).
    let mut roc1 = RateOfChange::new(Duration::from_secs(3 * 86_400)).unwrap();
    assert!(roc1.next((day(0), f64::NAN)).is_nan());

    // [0.0, NaN] emits NaN (not 0.0).
    let mut roc2 = RateOfChange::new(Duration::from_secs(3 * 86_400)).unwrap();
    assert_eq!(roc2.next((day(0), 0.0)), 0.0);
    assert!(roc2.next((day(1), f64::NAN)).is_nan());

    // Normal [0.0, 10.0] still emits 0.0.
    let mut roc3 = RateOfChange::new(Duration::from_secs(3 * 86_400)).unwrap();
    assert_eq!(roc3.next((day(0), 0.0)), 0.0);
    assert_eq!(roc3.next((day(1), 10.0)), 0.0);

    // SIMD rate_of_change: single-bar NaN and [0.0, NaN] in both SIMD body and scalar tail!
    let single = simd_roc(&[f64::NAN], 1);
    assert!(single[0].is_nan());

    // 7 elements with lag 1 exercises SIMD body (indices 1..5) and scalar tail (indices 5..7).
    let vals = [0.0, f64::NAN, 0.0, 10.0, 0.0, f64::NAN, 20.0];
    let out = simd_roc(&vals, 1);
    assert_eq!(out[0], 0.0);
    assert!(
        out[1].is_nan(),
        "SIMD body swallowed [0.0, NaN]: {}",
        out[1]
    );
    assert!(out[2].is_nan());
    assert_eq!(out[3], 0.0);
    assert_eq!(out[4], -100.0);
    assert!(
        out[5].is_nan(),
        "scalar tail swallowed [0.0, NaN]: {}",
        out[5]
    );
    assert!(out[6].is_nan());
}

#[test]
fn m4_ema_and_keltner_k_equals_one_do_not_poison_on_prior_inf_or_nan() {
    // 1-day EMA has periods = 1.0 -> k = 1.0.
    let dur = Duration::from_secs(86_400);
    for prior in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        let mut ema = ExponentialMovingAverage::new(dur).unwrap();
        let first = ema.next((day(0), prior));
        assert!(!first.is_finite());
        assert_eq!(ema.next((day(1), 42.0)), 42.0);
        // Same-bucket revision on day 1 when prev_current was non-finite.
        assert_eq!(ema.next((day(1) + ChronoDuration::hours(1), 45.0)), 45.0);

        // Batch parity with k == 1.0!
        let mut ema_b = ExponentialMovingAverage::new(dur).unwrap();
        let batch = ema_b.next_batch(&[(day(0), prior), (day(1), 42.0), (day(2), 50.0)]);
        assert_eq!(batch[1], 42.0);
        assert_eq!(batch[2], 50.0);

        // KeltnerChannel with length == bucket_width -> k == 1.0.
        let mut kc = KeltnerChannel::new(dur, dur, 2.0).unwrap();
        let _ = kc.next((day(0), RawBar::ohlc(prior, prior, prior)));
        let k1 = kc.next((day(1), RawBar::ohlc(12.0, 8.0, 10.0)));
        assert_eq!(k1.middle, 10.0);
        // Note day 1's TR still references day 0's prior close; day 2 expires day 1's TR.
        let k2 = kc.next((day(2), RawBar::ohlc(14.0, 10.0, 12.0)));
        assert_eq!(k2.middle, 12.0);
        assert!(k2.upper.is_finite() && k2.lower.is_finite());
    }
}

#[test]
fn m4_commodity_channel_index_guards_infinite_inputs() {
    let mut cci = CommodityChannelIndex::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        0.015,
    )
    .unwrap();

    // [+Inf] and [+Inf, +Inf] must emit NaN (not 0.0 from highest == lowest).
    assert!(cci
        .next((
            day(0),
            RawBar::ohlc(f64::INFINITY, f64::INFINITY, f64::INFINITY)
        ))
        .is_nan());
    assert!(cci
        .next((
            day(1),
            RawBar::ohlc(f64::INFINITY, f64::INFINITY, f64::INFINITY)
        ))
        .is_nan());

    // Day 2 still retains day 1's +Inf.
    assert!(cci.next((day(2), RawBar::ohlc(12.0, 8.0, 10.0))).is_nan());

    // Day 3 expires day 1's +Inf -> clean recovery.
    let recovered = cci.next((day(3), RawBar::ohlc(12.0, 8.0, 10.0)));
    assert_eq!(recovered, 0.0);
}

#[test]
fn m4_bollinger_bands_zero_multiplier_avoids_zero_times_inf_nan() {
    let dur = Duration::from_secs(3 * 86_400);
    let mut bb_bands = BollingerBands::new(dur, 0.0).unwrap();
    let mut bb_scalar = BollingerBands::new(dur, 0.0).unwrap();

    // [1e200, -1e200] has finite mean = 0.0 and overflowing sd = +Inf.
    // With multiplier == 0.0, bands must stay 0.0 (not 0.0 * +Inf = NaN).
    let _ = bb_bands.next_bands((day(0), 1e200));
    let out = bb_bands.next_bands((day(1), -1e200));
    assert_eq!(out.average, 0.0);
    assert_eq!(out.upper, 0.0);
    assert_eq!(out.lower, 0.0);

    let _ = bb_scalar.next((day(0), 1e200));
    let scalar_out = bb_scalar.next((day(1), -1e200));
    assert_eq!(scalar_out, 0.0);

    // True NaN input must still propagate NaN even with multiplier == 0.0.
    let nan_out = bb_bands.next_bands((day(2), f64::NAN));
    assert!(nan_out.average.is_nan());
    assert!(nan_out.upper.is_nan());
    assert!(nan_out.lower.is_nan());
    assert!(bb_scalar.next((day(2), f64::NAN)).is_nan());

    // Negative zero multiplier (-0.0) behaves identically to +0.0.
    let mut bb_neg_zero = BollingerBands::new(dur, -0.0).unwrap();
    let _ = bb_neg_zero.next_bands((day(0), 1e200));
    let nz_out = bb_neg_zero.next_bands((day(1), -1e200));
    assert_eq!(nz_out.average, 0.0);
    assert_eq!(nz_out.upper, 0.0);
    assert_eq!(nz_out.lower, 0.0);
}

#[test]
fn h1_stochastic_smoothed_nan_recovery_over_smooth_k_and_smooth_d() {
    let mut s = Stochastic::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        2,
        2,
    )
    .unwrap();

    let _ = s.next((day(0), RawBar::ohlc(12.0, 8.0, 10.0)));
    assert!(s
        .next((day(1), RawBar::ohlc(f64::NAN, 8.0, 10.0)))
        .k
        .is_nan());
    // Day 2: NaN still in 2-day window -> raw_k = NaN, k = NaN, d = NaN.
    let d2 = s.next((day(2), RawBar::ohlc(14.0, 9.0, 12.0)));
    assert!(d2.k.is_nan() && d2.d.is_nan());
    // Day 3: NaN expires from window -> raw_k finite, but raw_k still holds day 2's NaN (smooth_k=2).
    let d3 = s.next((day(3), RawBar::ohlc(16.0, 10.0, 14.0)));
    assert!(d3.k.is_nan() && d3.d.is_nan());
    // Day 4: raw_k has [d3, d4] finite -> k finite, smooth_history still holds d3's NaN (smooth_d=2).
    let d4 = s.next((day(4), RawBar::ohlc(18.0, 12.0, 16.0)));
    assert!(d4.k.is_finite() && d4.d.is_nan());
    // Day 5: both k and d fully recovered.
    let d5 = s.next((day(5), RawBar::ohlc(20.0, 14.0, 18.0)));
    assert!(d5.k.is_finite() && d5.d.is_finite());
}

#[cfg(feature = "serde")]
#[test]
fn h1_and_h2_and_m4_serde_round_trip_preserves_nan_and_out_of_order_state() {
    fn rt<T: serde::Serialize + serde::de::DeserializeOwned>(v: &T) -> T {
        bincode::deserialize(&bincode::serialize(v).unwrap()).unwrap()
    }

    let dur = Duration::from_secs(2 * 86_400);
    let bucket = Duration::from_secs(86_400);

    // SlidingExtrema indicators with active NaN survive serde and recover on expiry.
    let mut stoch = Stochastic::new(dur, bucket, 1, 1).unwrap();
    let mut williams = WilliamsR::new(dur, bucket).unwrap();
    let mut donchian = DonchianChannel::new(dur, bucket).unwrap();
    let mut ichi = IchimokuCloud::new(dur, dur, dur, bucket).unwrap();

    for (d, b) in [
        (0, RawBar::ohlc(12.0, 8.0, 10.0)),
        (1, RawBar::ohlc(f64::NAN, f64::NAN, 10.0)),
    ] {
        stoch.next((day(d), b));
        williams.next((day(d), b));
        donchian.next((day(d), b));
        ichi.next((day(d), b));
    }

    let mut stoch_rt = rt(&stoch);
    let mut williams_rt = rt(&williams);
    let mut donchian_rt = rt(&donchian);
    let mut ichi_rt = rt(&ichi);

    let b2 = RawBar::ohlc(15.0, 9.0, 12.0);
    let b3 = RawBar::ohlc(17.0, 11.0, 14.0);
    assert!(stoch_rt.next((day(2), b2)).k.is_nan());
    assert!(williams_rt.next((day(2), b2)).is_nan());
    assert!(donchian_rt.next((day(2), b2)).upper.is_nan());
    assert!(ichi_rt.next((day(2), b2)).tenkan.is_nan());

    let _ = stoch.next((day(2), b2));
    let _ = williams.next((day(2), b2));
    let _ = donchian.next((day(2), b2));
    let _ = ichi.next((day(2), b2));

    assert_eq!(stoch_rt.next((day(3), b3)), stoch.next((day(3), b3)));
    assert_eq!(williams_rt.next((day(3), b3)), williams.next((day(3), b3)));
    assert_eq!(donchian_rt.next((day(3), b3)), donchian.next((day(3), b3)));
    assert_eq!(ichi_rt.next((day(3), b3)), ichi.next((day(3), b3)));

    // Maximum & Minimum with out-of-order timestamps + NaN survive serde.
    let base = t0();
    let sec = |s: i64| base + ChronoDuration::seconds(s);
    let mut max = Maximum::new(Duration::from_secs(10)).unwrap();
    let mut min = Minimum::new(Duration::from_secs(10)).unwrap();
    for &(s, v) in &[(100, 10.0), (105, 5.0), (102, 20.0)] {
        max.next((sec(s), v));
        min.next((sec(s), v));
    }
    let mut max_rt = rt(&max);
    let mut min_rt = rt(&min);
    for &(s, v) in &[(106, 1.0), (114, 2.0), (115, 3.0)] {
        assert_eq!(max_rt.next((sec(s), v)), max.next((sec(s), v)));
        assert_eq!(min_rt.next((sec(s), v)), min.next((sec(s), v)));
    }

    // RollingVwap with active volume=NaN survives serde and recovers on expiry.
    let mut rvwap = RollingVwap::new(dur, bucket).unwrap();
    rvwap.next((day(0), RawBar::ohlcv(10.0, 10.0, 10.0, 2.0)));
    assert!(rvwap
        .next((day(1), RawBar::ohlcv(20.0, 20.0, 20.0, f64::NAN)))
        .unwrap()
        .is_nan());
    let mut rvwap_rt = rt(&rvwap);
    assert!(rvwap_rt
        .next((day(2), RawBar::ohlcv(30.0, 30.0, 30.0, 1.0)))
        .unwrap()
        .is_nan());
    assert_eq!(
        rvwap_rt.next((day(3), RawBar::ohlcv(50.0, 50.0, 50.0, 1.0))),
        Some(40.0)
    );
}

#[test]
fn m3_money_flow_index_negative_zero_crossing_replaces_and_evictions() {
    let dur = Duration::from_secs(3 * 86_400);
    let bucket = Duration::from_secs(86_400);
    let mut mfi = MoneyFlowIndex::new(dur, bucket).unwrap();

    // Cross zero repeatedly with same-bucket revision and eviction; compare against naive rescan.
    let steps = [
        (0, 0, -10.0, 100.0),
        (1, 0, -5.0, 100.0),
        (1, 2, -4.0, 150.0), // revise day 1 in same bucket
        (2, 0, 0.0, 200.0),  // zero price: magnitude 0
        (3, 0, 5.0, 100.0),
        (4, 0, 0.0, 100.0), // falling to 0.0 must not inject -0.0 into down_count
        (5, 0, -5.0, 100.0),
        (6, 0, -2.0, 100.0),
    ];

    let mut bars: Vec<(i64, f64, f64)> = Vec::new();
    for &(d, h, tp, vol) in &steps {
        let ts = day(d) + ChronoDuration::hours(h);
        let got = mfi.next((ts, RawBar::ohlcv(tp, tp, tp, vol)));
        if bars.last().is_some_and(|&(ld, _, _)| ld == d) {
            *bars.last_mut().unwrap() = (d, tp, vol);
        } else {
            bars.push((d, tp, vol));
        }
        bars.retain(|&(bd, _, _)| bd > d - 3);

        let mut pos = 0.0;
        let mut neg = 0.0;
        for pair in bars.windows(2) {
            let prev = pair[0].1;
            let (cur, v) = (pair[1].1, pair[1].2);
            let mag = (cur * v).abs();
            if cur > prev {
                pos += mag;
            } else if cur < prev {
                neg += mag;
            }
        }
        let expected = if neg == 0.0 {
            100.0
        } else {
            100.0 - 100.0 / (1.0 + pos / neg)
        };
        assert!(
            (got - expected).abs() < 1e-12,
            "MFI mismatch at day {d}h{h}: got {got}, expected {expected}"
        );
    }
}

#[test]
fn m4_supertrend_downtrend_neg_inf_and_same_bucket_recovery() {
    let mut st = Supertrend::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        2.0,
    )
    .unwrap();

    // Establish uptrend then flip into downtrend.
    for d in 0..3 {
        st.next((day(d), RawBar::ohlc(11.0, 9.0, 10.0)));
    }
    let flipped = st.next((day(3), RawBar::ohlc(3.0, 1.0, 2.0)));
    assert_eq!(
        flipped.direction,
        chrono_ta::indicators::TrendDirection::Down
    );

    // In downtrend, -Inf low makes hl2=-Inf, atr=+Inf, basic_upper=-Inf + +Inf = NaN.
    // Must emit NaN (not swallowed by `.min(prev)`).
    let neg_inf = st.next((day(4), RawBar::ohlc(3.0, f64::NEG_INFINITY, 2.0)));
    assert!(
        neg_inf.value.is_nan(),
        "downtrend Supertrend swallowed -Inf -> NaN: {}",
        neg_inf.value
    );

    // Same-bucket revision with finite bar recovers immediately from snapshot.
    let revised = st.next((
        day(4) + ChronoDuration::hours(1),
        RawBar::ohlc(3.0, 1.0, 2.0),
    ));
    assert!(
        revised.value.is_finite(),
        "same-bucket revision failed to recover: {}",
        revised.value
    );
}

#[test]
fn m4_parabolic_sar_finite_overflow_and_cci_neg_inf_and_keltner_replace() {
    // ParabolicSar: finite extreme - sar overflow (1e308 - (-1e308) = +Inf) -> NaN, then clean re-seed.
    let mut sar = ParabolicSar::new(Duration::from_secs(86_400), 0.5, 0.5).unwrap();
    assert_eq!(
        sar.next((day(0), RawBar::ohlc(-1e308, -1e308, -1e308))),
        -1e308
    );
    assert!(sar
        .next((day(1), RawBar::ohlc(1e308, -0.5e308, 0.0)))
        .is_nan());
    assert_eq!(sar.next((day(2), RawBar::ohlc(12.0, 10.0, 11.0))), 10.0);

    // CCI: [-Inf, -Inf] emits NaN and same-bucket replacement recovers immediately.
    let mut cci = CommodityChannelIndex::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        0.015,
    )
    .unwrap();
    assert!(cci
        .next((
            day(0),
            RawBar::ohlc(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY)
        ))
        .is_nan());
    assert_eq!(
        cci.next((
            day(0) + ChronoDuration::hours(1),
            RawBar::ohlc(10.0, 10.0, 10.0)
        )),
        0.0
    );

    // KeltnerChannel with k == 1.0: same-bucket revision after prior +Inf returns close directly.
    let dur = Duration::from_secs(86_400);
    let mut kc = KeltnerChannel::new(dur, dur, 2.0).unwrap();
    let _ = kc.next((
        day(0),
        RawBar::ohlc(f64::INFINITY, f64::INFINITY, f64::INFINITY),
    ));
    let _ = kc.next((day(1), RawBar::ohlc(12.0, 8.0, 10.0)));
    let rev = kc.next((
        day(1) + ChronoDuration::hours(1),
        RawBar::ohlc(14.0, 10.0, 13.0),
    ));
    assert_eq!(rev.middle, 13.0);
}

#[test]
fn review_rolling_vwap_resyncs_outlier_eviction_and_replace_during_concurrent_nan() {
    // 1) Expiry case: huge outlier on day 0 expires on day 3 concurrently with a NaN bar entering.
    // Skipping `recompute_totals()` leaves catastrophic-cancellation dust that corrupts recovery.
    let mut rvwap =
        RollingVwap::new(Duration::from_secs(3 * 86_400), Duration::from_secs(86_400)).unwrap();
    assert_eq!(
        rvwap.next((day(0), RawBar::ohlcv(100.0, 100.0, 100.0, 1e16))),
        Some(100.0)
    );
    assert!(rvwap
        .next((day(1), RawBar::ohlcv(10.0, 10.0, 10.0, 0.1)))
        .is_some());
    assert!(rvwap
        .next((day(2), RawBar::ohlcv(10.0, 10.0, 10.0, 0.1)))
        .is_some());
    // Day 3 expires day 0 (vol=1e16) while injecting NaN on day 3.
    assert!(rvwap
        .next((day(3), RawBar::ohlcv(10.0, 10.0, 10.0, f64::NAN)))
        .unwrap()
        .is_nan());

    let mut rvwap_expiry = rvwap.clone();
    // Same-bucket replacement of day 3 NaN: active bars [day1(10,0.1), day2(10,0.1), day3(20,0.2)] -> 15.0.
    let after_replace = rvwap
        .next((
            day(3) + ChronoDuration::hours(1),
            RawBar::ohlcv(20.0, 20.0, 20.0, 0.2),
        ))
        .unwrap();
    assert!(
        (after_replace - 15.0).abs() < 1e-9,
        "RollingVwap post-replace VWAP corrupted by skipped resync: got {after_replace}, expected 15.0"
    );

    // Expiry recovery: keep day 3 as NaN until day 6 expires it -> [day4(10,0.1), day5(10,0.1), day6(20,0.2)] -> 15.0.
    assert!(rvwap_expiry
        .next((day(4), RawBar::ohlcv(10.0, 10.0, 10.0, 0.1)))
        .unwrap()
        .is_nan());
    assert!(rvwap_expiry
        .next((day(5), RawBar::ohlcv(10.0, 10.0, 10.0, 0.1)))
        .unwrap()
        .is_nan());
    let after_expiry = rvwap_expiry
        .next((day(6), RawBar::ohlcv(20.0, 20.0, 20.0, 0.2)))
        .unwrap();
    assert!(
        (after_expiry - 15.0).abs() < 1e-9,
        "RollingVwap post-expiry VWAP corrupted by skipped resync: got {after_expiry}, expected 15.0"
    );

    // 2) Same-bucket replacement of huge outlier directly with NaN, then recovery on expiry.
    let mut rvwap_rep =
        RollingVwap::new(Duration::from_secs(2 * 86_400), Duration::from_secs(86_400)).unwrap();
    assert_eq!(
        rvwap_rep.next((day(0), RawBar::ohlcv(10.0, 10.0, 10.0, 0.1))),
        Some(10.0)
    );
    let _ = rvwap_rep.next((day(1), RawBar::ohlcv(100.0, 100.0, 100.0, 1e16)));
    assert!(rvwap_rep
        .next((
            day(1) + ChronoDuration::hours(1),
            RawBar::ohlcv(10.0, 10.0, 10.0, f64::NAN),
        ))
        .unwrap()
        .is_nan());
    assert!(rvwap_rep
        .next((day(2), RawBar::ohlcv(30.0, 30.0, 30.0, 0.1)))
        .unwrap()
        .is_nan());
    // Day 1's revised NaN was stamped at day(1) + 1h, so day(3) + 1h expires it (<= cutoff).
    let recovered = rvwap_rep
        .next((
            day(3) + ChronoDuration::hours(1),
            RawBar::ohlcv(50.0, 50.0, 50.0, 0.1),
        ))
        .unwrap();
    assert!(
        (recovered - 40.0).abs() < 1e-9,
        "RollingVwap post-replace-to-NaN recovery corrupted: got {recovered}, expected 40.0"
    );
}

#[test]
fn review_supertrend_avoids_hl2_overflow_and_guards_infinite_basic_bands() {
    // Finite (1e308, 1e308, 1e308): hl2 = high*0.5 + low*0.5 = 1e308 (no overflow, no spurious Down flip).
    let mut st_flat = Supertrend::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        3.0,
    )
    .unwrap();
    let flat_out = st_flat.next((day(0), RawBar::ohlc(1e308, 1e308, 1e308)));
    assert_eq!(
        flat_out.direction,
        chrono_ta::indicators::TrendDirection::Up
    );
    assert_eq!(flat_out.value, 1e308);

    // Finite (1e308, 0.0, 0.5e308) with multiplier=3.0: multiplier*atr = +Inf -> basic bands ±Inf -> NaN.
    let mut st_wide = Supertrend::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(86_400),
        3.0,
    )
    .unwrap();
    let wide_out = st_wide.next((day(0), RawBar::ohlc(1e308, 0.0, 0.5e308)));
    assert!(
        wide_out.value.is_nan(),
        "expected NaN when basic bands overflow to ±Inf, got {}",
        wide_out.value
    );
    assert_eq!(
        wide_out.direction,
        chrono_ta::indicators::TrendDirection::Up
    );
}

#[test]
fn review_stochastic_and_williams_r_flat_window_with_infinite_close_emits_nan() {
    let dur = Duration::from_secs(2 * 86_400);
    let bucket = Duration::from_secs(86_400);

    for inf_close in [f64::INFINITY, f64::NEG_INFINITY] {
        let mut s = Stochastic::new(dur, bucket, 1, 1).unwrap();
        let out = s.next((day(0), RawBar::ohlc(10.0, 10.0, inf_close)));
        assert!(
            out.k.is_nan() && out.d.is_nan(),
            "Stochastic flat window with close={inf_close} emitted {}, {}",
            out.k,
            out.d
        );

        let mut w = WilliamsR::new(dur, bucket).unwrap();
        let w_out = w.next((day(0), RawBar::ohlc(10.0, 10.0, inf_close)));
        assert!(
            w_out.is_nan(),
            "WilliamsR flat window with close={inf_close} emitted {w_out}"
        );
    }
}
