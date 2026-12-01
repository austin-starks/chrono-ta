# Changelog

## 3.0.4

- Fixed serialization of active fixed-width indicator buckets to BSON. Two signed 64-bit words retain the full timestamp range and the 3.0.3 default bincode representation.

## 3.0.3

- Preserve finite peak-to-trough declines after an infinite observation. Keep variance and rolling standard deviation centered throughout both passes and sliding updates for closely spaced prices with large offsets.

- Fixed backward-in-time `NaN`/`±Inf` leakage in `simd::ema::ema_continuation_into` by falling back to the exact scalar recurrence on any 4-wide chunk touching non-finite values.
- Fixed `NaN` handling in `Maximum` and `Minimum` monotonic deques so `NaN` propagates while inside the active window (matching `StandardDeviation`) and exact finite extrema recover once all `NaN`s expire, without debug panics or stale release results.
- Aligned `Minimum`'s window-expiry predicate (`<= cutoff`, half-open `(t - duration, t]`) with `Maximum` and the other rolling-window indicators, and documented closed `[t - duration, t]` anchor retention on `RateOfChange`, `MaxDrawdown`, and `MaxDrawup`.
- Fixed `KeltnerChannel` so its middle EMA leg uses the same `FixedTimeBucket(bucket_width)` cadence and `length / bucket_width` period count as its ATR leg.
- Fixed `RollingVwap` zero-volume dust blowup and added drift/cancellation/non-finite resync across `RollingVwap`, `RollingSum`, `SimpleMovingAverage`, `AverageTrueRange`, `MeanAbsoluteDeviation`, `CommodityChannelIndex`, `ChaikinMoneyFlow`, and `MoneyFlowIndex`, plus `[-1.0, 1.0]` clamping and non-positive volume guards in `ChaikinMoneyFlow`.
- Switched `simd::reductions::variance` to SIMD shifted two-pass `(x - mean)^2` clamped at `>= 0.0`, and hardened `simd::rolling::{rolling_mean_into, rolling_std_into}` against cancellation and sticky `NaN` after window expiry.
- Guarded non-positive denominators in `MaxDrawdown` and `MaxDrawup` (`DrawdownAgg` / `DrawupAgg`) and documented their positive-price domain.
- Validated `conversion <= base <= span` (and `bucket_width <= conversion`) in `IchimokuCloud::new`, `.is_finite()` in `DataItemBuilder::build` and `BollingerBands::new`, `div_euclid` for pre-1970 timestamps in `AdaptiveTimeDetector`, and `Option<i128>` panic-free bucketing in `FixedTimeBucket`.
- Fixed `ParabolicSar` Wilder reversal clamping against current/prior high/low and replaced per-bar `Vec` allocations with fixed stack `[f64; 2]` storage; fixed `Supertrend` to propagate `NaN` instead of freezing on the last finite band; switched `OnBalanceVolume`, `AccumulationDistribution`, and `AnchoredVwap` to `sealed_value` snapshots.
- Added `RelativeStrengthIndex::with_periods(duration, periods)`, fixed `Display` `"0 days"` formatting for sub-day `RelativeStrengthIndex` and `Minimum`, eliminated redundant detector scans in `EMA::next_batch` and `RSI::next_batch`, gated `chrono/serde` behind the optional `serde` feature, and removed dead `src/helpers.rs`.

## 3.0.2 - 2026-12-01

- Added `ExponentialMovingAverage::with_periods(duration, periods)` so callers with an explicit observation cadence (e.g. 5-minute bars over a 15-minute window or 1-minute bars under 5 minutes) can specify exact smoothing periods directly while preserving `duration`-driven bucket replacement.

## 3.0.1 - 2026-12-01

- Replaced naive sum-of-squares variance in `StandardDeviation` with sliding Welford + drift-guarded shifted two-pass recomputation and finite-only negative-roundoff clamping, eliminating flat-series `NaN` while preserving `NaN` on missing observations.
- Fixed first-bar same-bucket replacement in `ExponentialMovingAverage`, `ParabolicSar`, and `Supertrend` so live stream revisions match final-bar replay.
- Derived `ExponentialMovingAverage` smoothing units from `AdaptiveTimeDetector::bucket_width_secs()` so durations stay stable across all boundaries (`<60s`, `60s..5m`, `5m..1d`, `>=1d`).
- Removed lossy `thin_window` (`MAX_WINDOW_SIZE = 500`) silent subsampling across all windowed indicators and migrated elapsed-time expiration to full `i128` nanoseconds (no 292-year `i64` truncation).
- Added `BollingerBands::next_bands()` returning `BollingerBandsOutput` while delegating to `StandardDeviation`, updated `README.md`, and enforced `cargo clippy --all-targets --all-features -- -D warnings` in CI.

## 3.0.0 - 2026-10-22

Daily-window outputs change for existing consumers, hence the major version.

- Daily windows (one day or longer) now keep one observation per trading
  session instead of splitting a session at a 3h24m gap from its first update.
  The old rule made a daily indicator depend on how often it was fed: a live
  feed, an open/close backtest and a restarted process disagreed at the same
  moment. Sessions roll over at 06:00 UTC; serialized detectors continue from
  their stored timestamp.
- RSI measures every revision of a bucket from the previous bucket's final
  value. It previously measured from the current bucket's first update, so
  revisions and the next bucket compared against an intrabucket price.
- Added a cadence-invariance test covering every duration-based indicator.
- Added twelve indicators: Stochastic, CCI, Williams %R, MFI, OBV,
  Accumulation/Distribution, Chaikin Money Flow, Donchian, Keltner, Supertrend,
  Ichimoku and Parabolic SAR, all with revise-instead-of-append bar semantics.
- Amortized O(1) window maintenance for Stochastic, Williams %R, Donchian,
  Ichimoku, MFI, CMF and CCI, with guards for running-sum dust in MFI and CCI.
- Parabolic SAR clamps against the last two sealed highs/lows (Wilder).

## 2.2.2 - 2026-09-20

- Replaced the Alpaca walkthrough with Public's documented one-minute bars,
  access-token flow, and regular-session response shape.
- Added a guarded Public order-submission example, operational safety checklist,
  and NexusTrade's Public referral link.

## 2.2.1 - 2026-09-20

- Added a prominent explanation of how NexusTrade drives the crate's
  timestamp, irregular-data, and live-bar replacement semantics.
- Added a concrete, paginated market-data query walkthrough and a
  replacement-aware EMA crossover strategy workflow.
- Added a compiled `ema_crossover` example for provider-neutral automated
  strategy integration.

## 2.2.0 - 2026-09-20

- Added exact elapsed-time `RollingSum` and `Lag` / `ValueAgo` indicators.
- Added replacement-aware `CrossAbove` and `CrossBelow` pair-stream indicators.
- Added generic OHLCV accessor traits and public `DataItem` getters.
- Added replacement-aware `TrueRange` and duration-windowed
  `AverageTrueRange`.
- Added elapsed-time `RollingVwap` and explicitly resettable `AnchoredVwap`.
- Added fixed golden vectors, scalar/batch parity, exact-boundary, live-bar
  replacement, reset, and serde-continuation regression coverage.

## 2.1.0 - 2026-09-20

- Renamed the project and Cargo package from `ta-rs-improved`/`ta` to
  `chrono-ta`/`chrono_ta` so the package has a distinct identity and can be
  published without colliding with upstream `ta`.
- Added `NextBatch`, SIMD-backed EMA and RSI batches, and public slice-oriented
  SIMD primitives.
- Made rolling extrema, maximum drawdown, and maximum drawup amortized O(1) per
  update while preserving scalar reference tests.
- Documented elapsed-time windows, same-bucket replacement, upstream
  differences, migration, and crates.io release status.
- Added a source-controlled animation that demonstrates the semantic difference
  between observation-count and elapsed-time windows.
- Added public contribution, security, conduct, CI, and release guidance.

## Earlier upstream history

* Add Weighted Moving Average (WMA)


#### v0.5.0 - 2021-06-27

* [breaking] - get rid of error-chain. ta::Error -> ta::TaError
* Implement Mean Absolute Deviation (MAD)
* Implement Commodity Channel Index (CCI)
* More efficient MoneyFlowIndex
* Fix identical TypicalPrice bug in MoneyFlowIndex

#### v0.4.0 - 2020-11-03

* [breaking] Unify parameters for the indicators
* Implement Chandelier Exit (CE)

#### v0.3.1 - 2020-10-20

* Fix NaN bug in StandardDeviation

#### v0.3.0 - 2020-10-06

* Implement Percentage Price Oscillator (PPO)
* More efficient BollingerBands
* More efficient FastStochastic
* More efficient SlowStochastic
* More efficient StandardDeviation
* More efficient Minimum
* More efficient Maximum
* More efficient SimpleMovingAverage
* Serde support

#### v0.2.0 - 2020-08-31

* Breaking: MovingAverageConvergenceDivergence now returns MovingAverageConvergenceDivergenceOutput instead of tuple
* Implement Keltner Channel (KC)
* Update error-chain dependency: 0.11 -> 0.12

#### v0.1.5 - 2019-12-16

* StandardDeviation Implementation
* More Efficient BollingerBands

#### v0.1.4 - 2019-04-09

* Implement On Balance Volume (OBV)

#### v0.1.3 - 2019-03-28

* Implement Money Flow Index (MFI)
* Add benchmarks

#### v0.1.2 - 2019-03-17

* Implement Bollinger Bands (BB)

#### v0.1.1 - 2019-02-26

* Implement Kaufman's Efficiency Ratio (ER)
* Implement Rate of Change (ROC)
* Migrate to Rust 2018 edition

#### v0.1.0 - 2017-12-05

* Initial release
* Implemented indicators
  * Trend
    * Exponential Moving Average (EMA)
    * Simple Moving Average (SMA)
  * Oscillators
    * Relative Strength Index (RSI)
    * Fast Stochastic
    * Slow Stochastic
    * Moving Average Convergence Divergence (MACD)
  * Other
    * Minimum
    * Maximum
    * True Range
    * Average True Range (AR)
    * Rate of Change (ROC)
