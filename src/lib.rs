//! Timestamp-aware, duration-windowed technical indicators.
//!
//! Unlike observation-count libraries, `chrono-ta` accepts
//! `(chrono::DateTime<chrono::Utc>, value)` inputs and expires observations by
//! elapsed time. Start with [`indicators`] and the [`Next`] trait for streaming
//! updates, or [`NextBatch`] for an equivalent batched state transition.
//!
//! # Streaming example
//!
//! ```
//! use std::time::Duration;
//! use chrono::{Duration as ChronoDuration, TimeZone, Utc};
//! use chrono_ta::indicators::ExponentialMovingAverage;
//! use chrono_ta::Next;
//!
//! let mut ema = ExponentialMovingAverage::new(Duration::from_secs(3 * 86_400)).unwrap();
//! let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
//!
//! assert_eq!(ema.next((start, 2.0)), 2.0);
//! assert_eq!(ema.next((start + ChronoDuration::days(1), 5.0)), 3.5);
//! assert_eq!(ema.next((start + ChronoDuration::days(2), 1.0)), 2.25);
//! ```
//!
//! # Batched and OHLCV example
//!
//! ```
//! use std::time::Duration;
//! use chrono::{Duration as ChronoDuration, TimeZone, Utc};
//! use chrono_ta::indicators::{KeltnerChannel, RelativeStrengthIndex};
//! use chrono_ta::{DataItem, Next, NextBatch};
//!
//! let start = Utc.with_ymd_and_hms(2026, 1, 5, 14, 30, 0).unwrap();
//! let mut rsi = RelativeStrengthIndex::with_periods(Duration::from_secs(900), 3.0).unwrap();
//! let values = rsi.next_batch(&[
//!     (start, 100.0),
//!     (start + ChronoDuration::minutes(5), 102.0),
//!     (start + ChronoDuration::minutes(10), 101.0),
//! ]);
//! assert_eq!(values.len(), 3);
//!
//! let bar = DataItem::builder()
//!     .open(100.0)
//!     .high(105.0)
//!     .low(99.0)
//!     .close(104.0)
//!     .volume(500.0)
//!     .build()
//!     .unwrap();
//! let mut kc = KeltnerChannel::new(
//!     Duration::from_secs(15 * 60),
//!     Duration::from_secs(5 * 60),
//!     2.0,
//! ).unwrap();
//! let out = kc.next((start, bar));
//! assert_eq!(out.middle, 104.0);
//! assert_eq!(out.upper, 116.0);
//! assert_eq!(out.lower, 92.0);
//! ```

#[cfg(test)]
#[macro_use]
mod test_helper;

pub mod errors;
pub mod indicators;
pub mod simd;

mod traits;
pub use crate::traits::*;

mod data_item;
pub use crate::data_item::{Close, DataItem, High, Low, Open, Volume};
