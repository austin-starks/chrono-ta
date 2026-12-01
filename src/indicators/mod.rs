use std::time::Duration;

use chrono::{DateTime, Utc};

/// Exact signed nanoseconds since the Unix epoch for any [`DateTime<Utc>`].
///
/// Unlike [`DateTime::timestamp_nanos_opt`], which overflows `i64` outside
/// ~1677..2262, `i128` covers chrono's full date range and every
/// [`std::time::Duration`] without truncation.
#[inline]
pub(crate) fn timestamp_nanos(ts: DateTime<Utc>) -> i128 {
    i128::from(ts.timestamp()) * 1_000_000_000 + i128::from(ts.timestamp_subsec_nanos())
}

/// Exact duration length in nanoseconds as `i128` (every `std::time::Duration`
/// fits in `i128` without truncation, unlike `i64` which caps at ~292 years).
#[inline]
pub(crate) fn duration_nanos(duration: Duration) -> i128 {
    i128::try_from(duration.as_nanos()).unwrap_or(i128::MAX)
}

/// Exact window-expiry cutoff timestamp in `i128` nanoseconds.
#[inline]
pub(crate) fn cutoff_nanos(current_time: DateTime<Utc>, duration: Duration) -> i128 {
    timestamp_nanos(current_time).saturating_sub(duration_nanos(duration))
}

mod exponential_moving_average;
pub use self::exponential_moving_average::ExponentialMovingAverage;

mod simple_moving_average;
pub use self::simple_moving_average::SimpleMovingAverage;

mod standard_deviation;
pub use self::standard_deviation::StandardDeviation;

mod mean_absolute_deviation;
pub use self::mean_absolute_deviation::MeanAbsoluteDeviation;

mod relative_strength_index;
pub use self::relative_strength_index::RelativeStrengthIndex;

mod minimum;
pub use self::minimum::Minimum;

mod maximum;
pub use self::maximum::Maximum;

mod window_aggregate;

mod max_drawdown;
pub use self::max_drawdown::MaxDrawdown;

mod max_drawup;
pub use self::max_drawup::MaxDrawup;

mod bollinger_bands;
pub use self::bollinger_bands::{BollingerBands, BollingerBandsOutput};

mod rate_of_change;
pub use self::rate_of_change::RateOfChange;

mod adaptive;
pub use self::adaptive::{AdaptiveTimeDetector, DetectedFrequency};

mod fixed_time_bucket;

mod rolling_sum;
pub use self::rolling_sum::RollingSum;

mod lag;
pub use self::lag::{Lag, ValueAgo};

mod crossover;
pub use self::crossover::{CrossAbove, CrossBelow};

mod true_range;
pub use self::true_range::TrueRange;

mod average_true_range;
pub use self::average_true_range::AverageTrueRange;

mod vwap;
pub use self::vwap::{AnchoredVwap, RollingVwap};

mod stochastic;
pub use self::stochastic::{Stochastic, StochasticOutput};

mod commodity_channel_index;
pub use self::commodity_channel_index::CommodityChannelIndex;

mod williams_r;
pub use self::williams_r::WilliamsR;

mod money_flow_index;
pub use self::money_flow_index::MoneyFlowIndex;

mod on_balance_volume;
pub use self::on_balance_volume::OnBalanceVolume;

mod accumulation_distribution;
pub use self::accumulation_distribution::AccumulationDistribution;

mod chaikin_money_flow;
pub use self::chaikin_money_flow::ChaikinMoneyFlow;

mod donchian_channel;
pub use self::donchian_channel::{DonchianChannel, DonchianOutput};

mod keltner_channel;
pub use self::keltner_channel::{KeltnerChannel, KeltnerOutput};

mod supertrend;
pub use self::supertrend::{Supertrend, SupertrendOutput, TrendDirection};

mod ichimoku_cloud;
pub use self::ichimoku_cloud::{IchimokuCloud, IchimokuOutput};

mod parabolic_sar;
pub use self::parabolic_sar::ParabolicSar;
