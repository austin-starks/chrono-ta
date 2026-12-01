//! SIMD-accelerated batch operations over `&[f64]` slices.
//!
//! These functions complement the streaming `Next`-trait indicators with
//! vectorized paths for bulk array workloads (backtests, historical
//! analysis, vectorized recomputation). They use [`wide`] under the hood,
//! which compiles to AVX2 on modern x86_64, paired NEON on aarch64, and
//! a scalar fallback otherwise — correct on every target, fast where the
//! hardware supports it.
//!
//! Every SIMD function in this module has a `_scalar` reference
//! implementation used for parity testing. The two must agree to within
//! a small floating-point epsilon for all inputs; any divergence is a bug.
//!
//! # Example
//!
//! ```
//! use chrono_ta::simd::{ema, rolling_mean, std_dev, variance};
//!
//! let prices = [100.0, 102.0, 101.0, 105.0];
//! let smoothed = ema(&prices, 0.5);
//! assert_eq!(smoothed[0], 100.0);
//! assert_eq!(smoothed[1], 101.0);
//!
//! let means = rolling_mean(&prices, 2);
//! assert_eq!(means, vec![100.0, 101.0, 101.5, 103.0]);
//!
//! assert!((variance(&[1.0, 2.0, 3.0, 4.0]) - 1.25).abs() < 1e-12);
//! assert_eq!(std_dev(&[100.10; 5]), 0.0);
//! ```

pub mod ema;
pub mod rate_of_change;
pub mod reductions;
pub mod rolling;

pub use ema::{ema, ema_continuation_into, ema_into};
pub use rate_of_change::{rate_of_change, rate_of_change_into};
pub use reductions::{mean, std_dev, sum, sum_squares, variance};
pub use rolling::{rolling_mean, rolling_mean_into, rolling_std, rolling_std_into};
