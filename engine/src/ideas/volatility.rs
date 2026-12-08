//! Quarantined statistical estimators (section 2.2): Yang-Zhang volatility,
//! plus decimal helpers for hour-of-day relative volume. Log maths runs in
//! f64, rejects NaN/Inf and is quantized to 6 fractional digits before it
//! leaves this module.

use chrono::Timelike;
use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};

use crate::market::Candle;

/// Yang-Zhang volatility (per-day sigma) over every window of `n` daily bars,
/// oldest first. Each window needs the close before it for the overnight
/// term, so entry `i` uses candles `i..=i + n`. Windows with non-positive
/// prices or non-finite results are skipped.
pub fn yang_zhang_series(daily: &[Candle], n: usize) -> Vec<Decimal> {
    if n < 2 || daily.len() < n + 1 {
        return Vec::new();
    }
    let k = 0.34 / (1.34 + (n as f64 + 1.0) / (n as f64 - 1.0));
    daily
        .windows(n + 1)
        .filter_map(|w| yang_zhang_window(w, n, k))
        .collect()
}

fn yang_zhang_window(window: &[Candle], n: usize, k: f64) -> Option<Decimal> {
    let mut overnight = Vec::with_capacity(n);
    let mut open_close = Vec::with_capacity(n);
    let mut rogers_satchell = 0.0_f64;
    for pair in window.windows(2) {
        let prev_close = pair[0].close.to_f64()?;
        let c = &pair[1];
        let (o, h, l, cl) = (
            c.open.to_f64()?,
            c.high.to_f64()?,
            c.low.to_f64()?,
            c.close.to_f64()?,
        );
        if prev_close <= 0.0 || o <= 0.0 || h <= 0.0 || l <= 0.0 || cl <= 0.0 {
            return None;
        }
        overnight.push((o / prev_close).ln());
        open_close.push((cl / o).ln());
        rogers_satchell += (h / cl).ln() * (h / o).ln() + (l / cl).ln() * (l / o).ln();
    }
    let count = n as f64;
    let variance = overnight_sample_variance(&overnight)
        + k * overnight_sample_variance(&open_close)
        + (1.0 - k) * rogers_satchell / count;
    let sigma = variance.sqrt();
    if !sigma.is_finite() {
        return None;
    }
    Some(Decimal::from_f64(sigma)?.round_dp(6))
}

fn overnight_sample_variance(values: &[f64]) -> f64 {
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0)
}

/// Latest hourly bar's quote volume over the median quote volume of the
/// previous `samples` bars that opened in the same UTC hour. None with fewer
/// than 10 samples or a zero median.
pub fn rvol_hour_of_day(hourly: &[Candle], samples: usize) -> Option<Decimal> {
    let (latest, history) = hourly.split_last()?;
    let hour = latest.open_time.hour();
    let mut volumes: Vec<Decimal> = history
        .iter()
        .rev()
        .filter(|c| c.open_time.hour() == hour)
        .take(samples)
        .map(|c| c.quote_volume)
        .collect();
    if volumes.len() < 10 {
        return None;
    }
    volumes.sort();
    let mid = volumes.len() / 2;
    let median = if volumes.len() % 2 == 1 {
        volumes[mid]
    } else {
        (volumes[mid - 1] + volumes[mid]) / Decimal::TWO
    };
    if median.is_zero() {
        return None;
    }
    Some(latest.quote_volume / median)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone, Utc};
    use rust_decimal::dec;

    fn bar(hours: i64, price: Decimal, quote_volume: Decimal) -> Candle {
        let open_time = Utc.timestamp_opt(0, 0).unwrap() + Duration::hours(hours);
        Candle {
            open_time,
            close_time: open_time + Duration::minutes(59),
            open: price,
            high: price,
            low: price,
            close: price,
            volume: Decimal::ZERO,
            quote_volume,
            trades: 0,
        }
    }

    #[test]
    fn yang_zhang_of_constant_prices_is_zero() {
        let candles: Vec<Candle> = (0..30).map(|i| bar(i * 24, dec!(100), dec!(1))).collect();
        let series = yang_zhang_series(&candles, 20);
        assert_eq!(series.len(), 10);
        assert!(series.iter().all(|v| v.is_zero()));
        assert!(yang_zhang_series(&candles[..20], 20).is_empty());
    }

    #[test]
    fn yang_zhang_is_positive_for_moving_prices_and_skips_bad_prices() {
        let mut candles: Vec<Candle> = (0..25)
            .map(|i| {
                let p = Decimal::from(100 + (i % 4) * 2);
                let mut c = bar(i * 24, p, dec!(1));
                c.high = p + dec!(1);
                c.low = p - dec!(1);
                c
            })
            .collect();
        let series = yang_zhang_series(&candles, 20);
        assert_eq!(series.len(), 5);
        assert!(series.iter().all(|v| *v > Decimal::ZERO));
        assert!(series.iter().all(|v| v.scale() <= 6));
        candles[24].close = dec!(0);
        assert_eq!(yang_zhang_series(&candles, 20).len(), 4);
    }

    #[test]
    fn rvol_uses_median_of_the_same_utc_hour() {
        // 12 days of hourly bars; the same-hour bars have volume 10, others 1000.
        let mut hourly: Vec<Candle> = (0..24 * 12).map(|h| bar(h, dec!(1), dec!(1000))).collect();
        let latest = hourly.len() as i64;
        hourly.push(bar(latest, dec!(1), dec!(30)));
        let hour = hourly[hourly.len() - 1].open_time.hour();
        for c in hourly.iter_mut().take(24 * 12) {
            if c.open_time.hour() == hour {
                c.quote_volume = dec!(10);
            }
        }
        assert_eq!(rvol_hour_of_day(&hourly, 20), Some(dec!(3)));
    }

    #[test]
    fn rvol_needs_ten_samples_and_a_nonzero_median() {
        let mut hourly: Vec<Candle> = (0..24 * 9 + 1).map(|h| bar(h, dec!(1), dec!(5))).collect();
        assert_eq!(rvol_hour_of_day(&hourly, 20), None);
        let mut hourly2: Vec<Candle> = (0..24 * 11 + 1).map(|h| bar(h, dec!(1), dec!(0))).collect();
        assert_eq!(rvol_hour_of_day(&hourly2, 20), None);
        hourly2.last_mut().unwrap().quote_volume = dec!(1);
        assert_eq!(rvol_hour_of_day(&hourly2, 20), None);
        hourly.clear();
        assert_eq!(rvol_hour_of_day(&hourly, 20), None);
    }
}
