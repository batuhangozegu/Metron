//! Quarantined statistical estimators (section 2.2): Yang-Zhang volatility,
//! plus decimal helpers for percentile ranks, hour-of-day relative volume
//! and BTC-relative strength. Log maths runs in f64, rejects NaN/Inf and is
//! quantized to 6 fractional digits before it leaves this module.
//!
//! LANE A implements this file.
