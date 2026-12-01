use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use chrono_ta::indicators::{
    AnchoredVwap, AverageTrueRange, CrossAbove, CrossBelow, Lag, RollingSum, RollingVwap, TrueRange,
};
use chrono_ta::{DataItem, Next, NextBatch, Reset};

fn start() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap()
}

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

fn flat_bar(price: f64, volume: f64) -> DataItem {
    bar(price, price, price, volume)
}

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-12,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn golden_scalar_vectors() {
    let t = start();

    let mut sum = RollingSum::new(Duration::from_secs(3)).unwrap();
    let sum_outputs = [
        sum.next((t, 2.0)),
        sum.next((t + ChronoDuration::seconds(1), 2.0)),
        sum.next((t + ChronoDuration::seconds(2), 3.0)),
        sum.next((t + ChronoDuration::seconds(3), 4.0)),
    ];
    assert_eq!(sum_outputs, [2.0, 4.0, 7.0, 9.0]);

    let mut lag = Lag::new(Duration::from_secs(2)).unwrap();
    let lag_outputs = [
        lag.next((t, 10.0)),
        lag.next((t + ChronoDuration::seconds(1), 20.0)),
        lag.next((t + ChronoDuration::seconds(2), 30.0)),
        lag.next((t + ChronoDuration::seconds(4), 40.0)),
    ];
    assert_eq!(lag_outputs, [None, None, Some(10.0), Some(30.0)]);

    let mut above = CrossAbove::new(Duration::from_secs(60)).unwrap();
    let mut below = CrossBelow::new(Duration::from_secs(60)).unwrap();
    let pairs = [
        (t, (1.0, 2.0)),
        (t + ChronoDuration::minutes(1), (3.0, 2.0)),
        (t + ChronoDuration::minutes(2), (1.0, 2.0)),
    ];
    assert_eq!(above.next_batch(&pairs), [false, true, false]);
    assert_eq!(below.next_batch(&pairs), [false, false, true]);

    let bars = [
        (t, bar(10.0, 8.0, 9.0, 100.0)),
        (t + ChronoDuration::minutes(1), bar(15.0, 12.0, 14.0, 100.0)),
        (t + ChronoDuration::minutes(2), bar(13.0, 10.0, 11.0, 100.0)),
        (t + ChronoDuration::minutes(3), bar(12.0, 10.0, 10.0, 100.0)),
    ];
    let mut tr = TrueRange::new(Duration::from_secs(60)).unwrap();
    assert_eq!(tr.next_batch(&bars), [2.0, 6.0, 4.0, 2.0]);

    let mut atr =
        AverageTrueRange::new(Duration::from_secs(3 * 60), Duration::from_secs(60)).unwrap();
    assert_eq!(atr.next_batch(&bars), [2.0, 4.0, 4.0, 4.0]);

    let vwap_bars = [
        (t, flat_bar(10.0, 2.0)),
        (t + ChronoDuration::minutes(1), flat_bar(20.0, 1.0)),
        (t + ChronoDuration::minutes(2), flat_bar(30.0, 1.0)),
    ];
    let mut rolling = RollingVwap::new(Duration::from_secs(120), Duration::from_secs(60)).unwrap();
    let rolling_outputs = rolling.next_batch(&vwap_bars);
    assert_close(rolling_outputs[0].unwrap(), 10.0);
    assert_close(rolling_outputs[1].unwrap(), 40.0 / 3.0);
    assert_close(rolling_outputs[2].unwrap(), 25.0);

    let mut anchored = AnchoredVwap::new(Duration::from_secs(60)).unwrap();
    let anchored_outputs = anchored.next_batch(&vwap_bars);
    assert_close(anchored_outputs[2].unwrap(), 17.5);
    anchored.reset();
    assert_eq!(anchored.next((t, flat_bar(5.0, 1.0))), Some(5.0));
}

#[test]
fn batch_matches_scalar_for_every_new_indicator() {
    let t = start();
    let numbers = [
        (t, 1.0),
        (t + ChronoDuration::seconds(1), 3.0),
        (t + ChronoDuration::seconds(2), 2.0),
    ];
    let pairs = [
        (t, (1.0, 2.0)),
        (t + ChronoDuration::minutes(1), (3.0, 2.0)),
        (t + ChronoDuration::minutes(2), (1.0, 2.0)),
    ];
    let bars = [
        (t, bar(10.0, 8.0, 9.0, 2.0)),
        (t + ChronoDuration::minutes(1), bar(15.0, 12.0, 14.0, 1.0)),
        (t + ChronoDuration::minutes(2), bar(13.0, 10.0, 11.0, 1.0)),
    ];

    macro_rules! parity {
        ($scalar:expr, $batch:expr, $inputs:expr) => {{
            let mut scalar = $scalar;
            let expected: Vec<_> = $inputs
                .iter()
                .copied()
                .map(|input| scalar.next(input))
                .collect();
            let mut batch = $batch;
            assert_eq!(batch.next_batch(&$inputs), expected);
        }};
    }

    parity!(
        RollingSum::new(Duration::from_secs(3)).unwrap(),
        RollingSum::new(Duration::from_secs(3)).unwrap(),
        numbers
    );
    parity!(
        Lag::new(Duration::from_secs(2)).unwrap(),
        Lag::new(Duration::from_secs(2)).unwrap(),
        numbers
    );
    parity!(
        CrossAbove::new(Duration::from_secs(60)).unwrap(),
        CrossAbove::new(Duration::from_secs(60)).unwrap(),
        pairs
    );
    parity!(
        CrossBelow::new(Duration::from_secs(60)).unwrap(),
        CrossBelow::new(Duration::from_secs(60)).unwrap(),
        pairs
    );
    parity!(
        TrueRange::new(Duration::from_secs(60)).unwrap(),
        TrueRange::new(Duration::from_secs(60)).unwrap(),
        bars
    );
    parity!(
        AverageTrueRange::new(Duration::from_secs(180), Duration::from_secs(60)).unwrap(),
        AverageTrueRange::new(Duration::from_secs(180), Duration::from_secs(60)).unwrap(),
        bars
    );
    parity!(
        RollingVwap::new(Duration::from_secs(180), Duration::from_secs(60)).unwrap(),
        RollingVwap::new(Duration::from_secs(180), Duration::from_secs(60)).unwrap(),
        bars
    );
    parity!(
        AnchoredVwap::new(Duration::from_secs(60)).unwrap(),
        AnchoredVwap::new(Duration::from_secs(60)).unwrap(),
        bars
    );
}

#[cfg(feature = "serde")]
#[test]
fn serde_round_trip_continues_every_new_indicator() {
    fn round_trip<T>(value: &T) -> T
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        bincode::deserialize(&bincode::serialize(value).unwrap()).unwrap()
    }

    let t = start();
    let bar0 = bar(10.0, 8.0, 9.0, 2.0);
    let bar1 = bar(15.0, 12.0, 14.0, 1.0);

    let mut sum = RollingSum::new(Duration::from_secs(10)).unwrap();
    sum.next((t, 1.0));
    let mut sum_restored = round_trip(&sum);
    assert_eq!(
        sum.next((t + ChronoDuration::seconds(1), 2.0)),
        sum_restored.next((t + ChronoDuration::seconds(1), 2.0))
    );

    let mut lag = Lag::new(Duration::from_secs(1)).unwrap();
    lag.next((t, 1.0));
    let mut lag_restored = round_trip(&lag);
    assert_eq!(
        lag.next((t + ChronoDuration::seconds(1), 2.0)),
        lag_restored.next((t + ChronoDuration::seconds(1), 2.0))
    );

    let mut above = CrossAbove::new(Duration::from_secs(60)).unwrap();
    above.next((t, (1.0, 2.0)));
    let mut above_restored = round_trip(&above);
    assert_eq!(
        above.next((t + ChronoDuration::minutes(1), (3.0, 2.0))),
        above_restored.next((t + ChronoDuration::minutes(1), (3.0, 2.0)))
    );

    let mut below = CrossBelow::new(Duration::from_secs(60)).unwrap();
    below.next((t, (2.0, 1.0)));
    let mut below_restored = round_trip(&below);
    assert_eq!(
        below.next((t + ChronoDuration::minutes(1), (1.0, 2.0))),
        below_restored.next((t + ChronoDuration::minutes(1), (1.0, 2.0)))
    );

    let mut tr = TrueRange::new(Duration::from_secs(60)).unwrap();
    tr.next((t, bar0));
    let mut tr_restored = round_trip(&tr);
    assert_eq!(
        tr.next((t + ChronoDuration::minutes(1), bar1)),
        tr_restored.next((t + ChronoDuration::minutes(1), bar1))
    );

    let mut atr = AverageTrueRange::new(Duration::from_secs(180), Duration::from_secs(60)).unwrap();
    atr.next((t, bar0));
    let mut atr_restored = round_trip(&atr);
    assert_eq!(
        atr.next((t + ChronoDuration::minutes(1), bar1)),
        atr_restored.next((t + ChronoDuration::minutes(1), bar1))
    );

    let mut rolling = RollingVwap::new(Duration::from_secs(180), Duration::from_secs(60)).unwrap();
    rolling.next((t, bar0));
    let mut rolling_restored = round_trip(&rolling);
    assert_eq!(
        rolling.next((t + ChronoDuration::minutes(1), bar1)),
        rolling_restored.next((t + ChronoDuration::minutes(1), bar1))
    );

    let mut anchored = AnchoredVwap::new(Duration::from_secs(60)).unwrap();
    anchored.next((t, bar0));
    let mut anchored_restored = round_trip(&anchored);
    assert_eq!(
        anchored.next((t + ChronoDuration::minutes(1), bar1)),
        anchored_restored.next((t + ChronoDuration::minutes(1), bar1))
    );
}

#[test]
fn multi_century_window_preserves_full_duration_across_windowed_indicators() {
    use chrono_ta::indicators::{
        ChaikinMoneyFlow, CommodityChannelIndex, DonchianChannel, IchimokuCloud, MaxDrawdown,
        MaxDrawup, Maximum, MeanAbsoluteDeviation, Minimum, MoneyFlowIndex, RateOfChange,
        SimpleMovingAverage, StandardDeviation, Stochastic, WilliamsR,
    };

    let window = Duration::from_secs(400 * 365 * 86_400);
    let bucket = Duration::from_secs(86_400);
    let t_1700 = Utc.with_ymd_and_hms(1700, 1, 1, 12, 0, 0).unwrap();
    let t_2025 = Utc.with_ymd_and_hms(2025, 1, 1, 12, 0, 0).unwrap();

    // Scalar windowed indicators: 10.0 in 1700 and 30.0 in 2025 stay in the 400-year window.
    let mut sma = SimpleMovingAverage::new(window).unwrap();
    sma.next((t_1700, 10.0));
    assert_eq!(sma.next((t_2025, 30.0)), 20.0);

    let mut sd = StandardDeviation::new(window).unwrap();
    sd.next((t_1700, 10.0));
    assert_eq!(sd.next((t_2025, 30.0)), 10.0);

    let mut max = Maximum::new(window).unwrap();
    max.next((t_1700, 50.0));
    assert_eq!(max.next((t_2025, 30.0)), 50.0);

    let mut min = Minimum::new(window).unwrap();
    min.next((t_1700, 10.0));
    assert_eq!(min.next((t_2025, 30.0)), 10.0);

    let mut roc = RateOfChange::new(window).unwrap();
    roc.next((t_1700, 10.0));
    assert_eq!(roc.next((t_2025, 30.0)), 200.0);

    let mut mad = MeanAbsoluteDeviation::new(window).unwrap();
    mad.next((t_1700, 10.0));
    assert_eq!(mad.next((t_2025, 30.0)), 10.0);

    let mut mdd = MaxDrawdown::new(window).unwrap();
    mdd.next((t_1700, 40.0));
    assert_eq!(mdd.next((t_2025, 20.0)), 50.0);

    let mut mdu = MaxDrawup::new(window).unwrap();
    mdu.next((t_1700, 20.0));
    assert_eq!(mdu.next((t_2025, 40.0)), 100.0);

    let mut sum = RollingSum::new(window).unwrap();
    sum.next((t_1700, 10.0));
    assert_eq!(sum.next((t_2025, 30.0)), 40.0);

    let mut lag = Lag::new(window).unwrap();
    assert_eq!(lag.next((t_1700, 10.0)), None);
    // 325 years < 400 years, so t_1700 is NOT yet 400 years ago.
    assert_eq!(lag.next((t_2025, 30.0)), None);
    // 401 years > 400 years, so t_1700 is now at or before target.
    let t_2101 = Utc.with_ymd_and_hms(2101, 1, 1, 12, 0, 0).unwrap();
    assert_eq!(lag.next((t_2101, 50.0)), Some(10.0));

    // OHLCV windowed indicators over the same 400-year window.
    let b1 = bar(12.0, 8.0, 10.0, 100.0);
    let b2 = bar(32.0, 28.0, 30.0, 100.0);

    let mut atr = AverageTrueRange::new(window, bucket).unwrap();
    atr.next((t_1700, b1));
    assert_eq!(atr.next((t_2025, b2)), 13.0); // mean(TR=4, TR=22) = 13

    let mut vwap = RollingVwap::new(window, bucket).unwrap();
    vwap.next((t_1700, b1));
    assert_eq!(vwap.next((t_2025, b2)), Some(20.0));

    let mut donchian = DonchianChannel::new(window, bucket).unwrap();
    donchian.next((t_1700, b1));
    let dc = donchian.next((t_2025, b2));
    assert_eq!(dc.upper, 32.0);
    assert_eq!(dc.lower, 8.0);

    let mut stoch = Stochastic::new(window, bucket, 1, 1).unwrap();
    stoch.next((t_1700, b1));
    // close=30, lowest=8, highest=32 -> 100 * 22 / 24
    assert_close(stoch.next((t_2025, b2)).k, 100.0 * 22.0 / 24.0);

    let mut wr = WilliamsR::new(window, bucket).unwrap();
    wr.next((t_1700, b1));
    assert_close(wr.next((t_2025, b2)), -100.0 * 2.0 / 24.0);

    let mut ichimoku = IchimokuCloud::new(window, window, window, bucket).unwrap();
    ichimoku.next((t_1700, b1));
    assert_eq!(ichimoku.next((t_2025, b2)).tenkan, 20.0);

    let mut mfi = MoneyFlowIndex::new(window, bucket).unwrap();
    mfi.next((t_1700, b1));
    assert_eq!(mfi.next((t_2025, b2)), 100.0);

    let mut cmf = ChaikinMoneyFlow::new(window, bucket).unwrap();
    cmf.next((t_1700, bar(12.0, 8.0, 12.0, 100.0)));
    assert_close(cmf.next((t_2025, bar(32.0, 28.0, 30.0, 100.0))), 0.5);

    let mut cci = CommodityChannelIndex::new(window, bucket, 0.015).unwrap();
    cci.next((t_1700, b1));
    assert_close(cci.next((t_2025, b2)), 10.0 / (0.015 * 10.0));
}

#[cfg(feature = "serde")]
#[test]
fn serde_round_trip_continues_all_twelve_v3_indicators() {
    use chrono_ta::indicators::{
        AccumulationDistribution, ChaikinMoneyFlow, CommodityChannelIndex, DonchianChannel,
        IchimokuCloud, KeltnerChannel, MoneyFlowIndex, OnBalanceVolume, ParabolicSar, Stochastic,
        Supertrend, WilliamsR,
    };

    fn round_trip<T>(value: &T) -> T
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        bincode::deserialize(&bincode::serialize(value).unwrap()).unwrap()
    }

    let t = start();
    let bucket = Duration::from_secs(86_400);
    let win = Duration::from_secs(5 * 86_400);
    let warmup = [
        (t, bar(12.0, 9.0, 10.0, 100.0)),
        (t + ChronoDuration::days(1), bar(14.0, 10.0, 13.0, 150.0)),
        (t + ChronoDuration::days(2), bar(13.0, 8.0, 9.0, 120.0)),
    ];
    let continuation = [
        // Same-bucket revision of day 2, followed by two new buckets.
        (
            t + ChronoDuration::days(2) + ChronoDuration::hours(2),
            bar(15.0, 9.5, 14.0, 200.0),
        ),
        (t + ChronoDuration::days(3), bar(16.0, 11.0, 15.0, 180.0)),
        (t + ChronoDuration::days(6), bar(12.0, 7.0, 8.0, 90.0)),
    ];

    macro_rules! verify_v3_serde {
        ($init:expr) => {{
            let mut live = $init;
            for &inp in &warmup {
                live.next(inp);
            }
            let mut restored = round_trip(&live);
            for &inp in &continuation {
                assert_eq!(live.next(inp), restored.next(inp));
            }
        }};
    }

    verify_v3_serde!(Stochastic::new(win, bucket, 3, 3).unwrap());
    verify_v3_serde!(CommodityChannelIndex::new(win, bucket, 0.015).unwrap());
    verify_v3_serde!(WilliamsR::new(win, bucket).unwrap());
    verify_v3_serde!(MoneyFlowIndex::new(win, bucket).unwrap());
    verify_v3_serde!(OnBalanceVolume::new(bucket).unwrap());
    verify_v3_serde!(AccumulationDistribution::new(bucket).unwrap());
    verify_v3_serde!(ChaikinMoneyFlow::new(win, bucket).unwrap());
    verify_v3_serde!(DonchianChannel::new(win, bucket).unwrap());
    verify_v3_serde!(KeltnerChannel::new(win, bucket, 2.0).unwrap());
    verify_v3_serde!(Supertrend::new(win, bucket, 3.0).unwrap());
    verify_v3_serde!(IchimokuCloud::new(
        Duration::from_secs(2 * 86_400),
        Duration::from_secs(4 * 86_400),
        Duration::from_secs(6 * 86_400),
        bucket,
    )
    .unwrap());
    verify_v3_serde!(ParabolicSar::new(bucket, 0.02, 0.2).unwrap());
}

#[test]
fn window_expiry_boundary_consistency() {
    use chrono_ta::indicators::{MaxDrawdown, MaxDrawup, Maximum, Minimum, RateOfChange};

    let t = start();
    let d = Duration::from_secs(2);

    // Maximum and Minimum share identical half-open (t - d, t] expiry: t=0 expires at t=2.
    let mut max = Maximum::new(d).unwrap();
    let mut min = Minimum::new(d).unwrap();
    assert_eq!(max.next((t, 100.0)), 100.0);
    assert_eq!(min.next((t, 1.0)), 1.0);
    assert_eq!(max.next((t + ChronoDuration::seconds(1), 50.0)), 100.0);
    assert_eq!(min.next((t + ChronoDuration::seconds(1), 50.0)), 1.0);
    assert_eq!(max.next((t + ChronoDuration::seconds(2), 40.0)), 50.0);
    assert_eq!(min.next((t + ChronoDuration::seconds(2), 60.0)), 50.0);

    // RateOfChange, MaxDrawdown, MaxDrawup use closed [t - d, t] to retain the anchor at t - d.
    let mut roc = RateOfChange::new(d).unwrap();
    let mut mdd = MaxDrawdown::new(d).unwrap();
    let mut mdu = MaxDrawup::new(d).unwrap();
    roc.next((t, 100.0));
    roc.next((t + ChronoDuration::seconds(1), 110.0));
    assert_close(roc.next((t + ChronoDuration::seconds(2), 120.0)), 20.0);

    mdd.next((t, 100.0));
    mdd.next((t + ChronoDuration::seconds(1), 80.0));
    assert_close(mdd.next((t + ChronoDuration::seconds(2), 50.0)), 50.0);

    mdu.next((t, 50.0));
    mdu.next((t + ChronoDuration::seconds(1), 75.0));
    assert_close(mdu.next((t + ChronoDuration::seconds(2), 100.0)), 100.0);
}

#[test]
fn running_sum_outlier_eviction_and_nan_recovery_matrix() {
    use chrono_ta::indicators::{
        ChaikinMoneyFlow, CommodityChannelIndex, MeanAbsoluteDeviation, MoneyFlowIndex,
        SimpleMovingAverage,
    };
    use chrono_ta::{Close, High, Low, Volume};

    #[derive(Clone, Copy)]
    struct RawBar {
        h: f64,
        l: f64,
        c: f64,
        v: f64,
    }
    impl High for RawBar {
        fn high(&self) -> f64 {
            self.h
        }
    }
    impl Low for RawBar {
        fn low(&self) -> f64 {
            self.l
        }
    }
    impl Close for RawBar {
        fn close(&self) -> f64 {
            self.c
        }
    }
    impl Volume for RawBar {
        fn volume(&self) -> f64 {
            self.v
        }
    }

    let t = start();
    let win2s = Duration::from_secs(2);
    let win2m = Duration::from_secs(120);
    let b1m = Duration::from_secs(60);

    // 1. Scalar running-sum indicators: outlier 1e16 eviction + NaN recovery.
    let mut rsum = RollingSum::new(win2s).unwrap();
    let mut sma = SimpleMovingAverage::new(win2s).unwrap();
    let mut mad = MeanAbsoluteDeviation::new(win2s).unwrap();
    for (sec, val) in [
        (0, 1e16),
        (1, 1.0),
        (2, 1.0),
        (3, f64::NAN),
        (4, 2.0),
        (5, 4.0),
    ] {
        let inp = (t + ChronoDuration::seconds(sec), val);
        let rs = rsum.next(inp);
        let sm = sma.next(inp);
        let md = mad.next(inp);
        if sec == 2 {
            assert_eq!(rs, 2.0);
            assert_eq!(sm, 1.0);
            assert_eq!(md, 0.0);
        } else if sec == 3 || sec == 4 {
            assert!(rs.is_nan());
            assert!(sm.is_nan());
            assert!(md.is_nan());
        } else if sec == 5 {
            assert_eq!(rs, 6.0);
            assert_eq!(sm, 3.0);
            assert_eq!(md, 1.0);
        }
    }

    // 2. OHLCV running-sum indicators: outlier eviction + NaN recovery + CMF bounds/neg-vol.
    let mut atr = AverageTrueRange::new(win2m, b1m).unwrap();
    let mut vwap = RollingVwap::new(win2m, b1m).unwrap();
    let mut cci = CommodityChannelIndex::new(win2m, b1m, 0.015).unwrap();
    let mut cmf = ChaikinMoneyFlow::new(win2m, b1m).unwrap();
    let mut mfi = MoneyFlowIndex::new(win2m, b1m).unwrap();

    let seq = [
        RawBar {
            h: 1e16,
            l: 1e16 - 2.0,
            c: 1e16,
            v: 1e15,
        },
        RawBar {
            h: 12.0,
            l: 10.0,
            c: 12.0,
            v: 10.0,
        },
        RawBar {
            h: 12.0,
            l: 10.0,
            c: 12.0,
            v: 10.0,
        },
        RawBar {
            h: f64::NAN,
            l: 10.0,
            c: 12.0,
            v: 10.0,
        },
        RawBar {
            h: 12.0,
            l: 10.0,
            c: 12.0,
            v: 10.0,
        },
        RawBar {
            h: 14.0,
            l: 10.0,
            c: 14.0,
            v: 10.0,
        },
        RawBar {
            h: 14.0,
            l: 10.0,
            c: 12.0,
            v: 10.0,
        },
    ];
    for (m, b) in seq.iter().copied().enumerate() {
        let inp = (t + ChronoDuration::minutes(m as i64), b);
        let a = atr.next(inp);
        let vw = vwap.next(inp);
        let cc = cci.next(inp);
        let cm = cmf.next(inp);
        let mf = mfi.next(inp);
        if m == 2 {
            // Outlier at m=0 expired; m=1,2 are identical finite bars -> exact recovery.
            assert_close(vw.unwrap(), (12.0 + 10.0 + 12.0) / 3.0);
            assert_eq!(cc, 0.0);
            assert_close(cm, 1.0);
            assert_eq!(mf, 100.0);
        } else if m == 3 {
            assert!(a.is_nan());
            assert!(vw.unwrap().is_nan());
            assert!(cc.is_nan());
            assert!(cm.is_nan());
            assert!(mf.is_nan());
        } else if m == 6 {
            // NaN at m=3 expired; m=5,6 are finite -> every indicator recovers cleanly.
            assert!(a.is_finite());
            assert!(vw.unwrap().is_finite());
            assert!(cc.is_finite());
            assert!(cm.is_finite() && (-1.0..=1.0).contains(&cm));
            assert!(mf.is_finite() && (0.0..=100.0).contains(&mf));
        }
    }

    // CMF clamping and negative-volume guard.
    let mut cmf_edge = ChaikinMoneyFlow::new(win2m, b1m).unwrap();
    // Negative volume treated as 0 -> returns 0.0 without corrupting denominator.
    assert_eq!(
        cmf_edge.next((
            t,
            RawBar {
                h: 12.0,
                l: 10.0,
                c: 12.0,
                v: -100.0
            }
        )),
        0.0
    );
    // Out-of-range close > high from a custom bar is clamped to [-1.0, 1.0].
    let clamped = cmf_edge.next((
        t + ChronoDuration::minutes(1),
        RawBar {
            h: 12.0,
            l: 10.0,
            c: 20.0,
            v: 50.0,
        },
    ));
    assert_eq!(clamped, 1.0);
}

#[test]
fn simd_and_batch_nan_inf_and_cancellation_parity_matrix() {
    use chrono_ta::indicators::{ExponentialMovingAverage, RelativeStrengthIndex};
    use chrono_ta::simd;

    let t = start();
    let d = Duration::from_secs(7 * 86_400);

    // RSI next_batch matches streaming next on NaN/Inf without backward contamination.
    for special in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let inputs = [
            (t, 100.0),
            (t + ChronoDuration::days(1), 102.0),
            (t + ChronoDuration::days(2), 101.0),
            (t + ChronoDuration::days(3), 105.0),
            (t + ChronoDuration::days(4), special),
            (t + ChronoDuration::days(5), 103.0),
            (t + ChronoDuration::days(6), 104.0),
        ];

        let mut ema_s = ExponentialMovingAverage::new(d).unwrap();
        let mut ema_b = ExponentialMovingAverage::new(d).unwrap();
        let ema_scalar: Vec<f64> = inputs.iter().map(|&i| ema_s.next(i)).collect();
        let ema_batch = ema_b.next_batch(&inputs);

        let mut rsi_s = RelativeStrengthIndex::new(d).unwrap();
        let mut rsi_b = RelativeStrengthIndex::new(d).unwrap();
        let rsi_scalar: Vec<f64> = inputs.iter().map(|&i| rsi_s.next(i)).collect();
        let rsi_batch = rsi_b.next_batch(&inputs);

        for i in 0..inputs.len() {
            if i < 4 {
                assert!(ema_batch[i].is_finite());
                assert!(rsi_batch[i].is_finite());
            }
            if ema_scalar[i].is_nan() {
                assert!(ema_batch[i].is_nan());
            } else if ema_batch[i] != ema_scalar[i] {
                assert_close(ema_batch[i], ema_scalar[i]);
            }
            if rsi_scalar[i].is_nan() {
                assert!(rsi_batch[i].is_nan());
            } else if rsi_batch[i] != rsi_scalar[i] {
                assert!(
                    (rsi_batch[i] - rsi_scalar[i]).abs() < 1e-9,
                    "RSI mismatch at {i}: {} vs {}",
                    rsi_batch[i],
                    rsi_scalar[i]
                );
            }
        }
    }

    // SIMD reductions & rolling cancellation / NaN recovery.
    let shifted = [1e9 + 1.0, 1e9 + 2.0, 1e9 + 3.0, 1e9 + 4.0];
    assert_close(simd::variance(&shifted), 1.25);
    assert_close(simd::std_dev(&shifted), 1.25_f64.sqrt());
    let rmean = simd::rolling_mean(&[10.0, f64::NAN, 20.0, 30.0], 2);
    assert!(rmean[1].is_nan());
    assert!(rmean[2].is_nan());
    assert_close(rmean[3], 25.0);
    let rstd = simd::rolling_std(&[10.0, f64::NAN, 20.0, 30.0], 2);
    assert!(rstd[1].is_nan());
    assert!(rstd[2].is_nan());
    assert_close(rstd[3], 5.0);
}
