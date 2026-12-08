//! Pure `rust_decimal` indicators over closed candles (section 2.2):
//! EMA, Wilder RSI, MACD, ADX/DI, Kaufman efficiency ratio, Donchian
//! channels and Bollinger bandwidth.

use rust_decimal::Decimal;

use crate::market::Candle;
use crate::market::atr::true_range;

const HUNDRED: Decimal = Decimal::ONE_HUNDRED;

/// Square root by Newton's iteration; zero for non-positive input.
pub fn sqrt(x: Decimal) -> Decimal {
    if x <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let tolerance = Decimal::new(1, 27);
    let mut guess = x.max(Decimal::ONE);
    for _ in 0..200 {
        let next = (guess + x / guess) / Decimal::TWO;
        if (next - guess).abs() <= tolerance {
            return next;
        }
        guess = next;
    }
    guess
}

/// Exponential moving average seeded with the SMA of the first `period`
/// values, `alpha = 2 / (period + 1)`. The result is aligned to the end of
/// `values`: its length is `values.len() - period + 1`, empty when too short.
pub fn ema(values: &[Decimal], period: usize) -> Vec<Decimal> {
    if period == 0 || values.len() < period {
        return Vec::new();
    }
    let alpha = Decimal::TWO / Decimal::from(period + 1);
    let mut current = values[..period].iter().sum::<Decimal>() / Decimal::from(period);
    let mut out = Vec::with_capacity(values.len() - period + 1);
    out.push(current);
    for value in &values[period..] {
        current += alpha * (*value - current);
        out.push(current);
    }
    out
}

/// Latest Wilder RSI; 100 when there are no losses. Needs `period + 1` closes.
pub fn rsi_wilder(closes: &[Decimal], period: usize) -> Option<Decimal> {
    if period == 0 || closes.len() < period + 1 {
        return None;
    }
    let n = Decimal::from(period);
    let mut changes = closes.windows(2).map(|w| w[1] - w[0]);
    let (mut gain, mut loss) = (Decimal::ZERO, Decimal::ZERO);
    for change in changes.by_ref().take(period) {
        gain += change.max(Decimal::ZERO);
        loss += (-change).max(Decimal::ZERO);
    }
    gain /= n;
    loss /= n;
    for change in changes {
        gain = (gain * (n - Decimal::ONE) + change.max(Decimal::ZERO)) / n;
        loss = (loss * (n - Decimal::ONE) + (-change).max(Decimal::ZERO)) / n;
    }
    if loss.is_zero() {
        return Some(HUNDRED);
    }
    Some(HUNDRED - HUNDRED / (Decimal::ONE + gain / loss))
}

/// MACD histogram series: `(EMA(fast) - EMA(slow))` minus its `EMA(signal)`,
/// aligned to the end of `closes`. Length `closes.len() - slow - signal + 2`.
pub fn macd_histogram(closes: &[Decimal], fast: usize, slow: usize, signal: usize) -> Vec<Decimal> {
    if fast == 0 || fast >= slow {
        return Vec::new();
    }
    let fast_ema = ema(closes, fast);
    let slow_ema = ema(closes, slow);
    if slow_ema.is_empty() {
        return Vec::new();
    }
    let offset = fast_ema.len() - slow_ema.len();
    let line: Vec<Decimal> = slow_ema
        .iter()
        .enumerate()
        .map(|(i, s)| fast_ema[i + offset] - *s)
        .collect();
    let signal_ema = ema(&line, signal);
    if signal_ema.is_empty() {
        return Vec::new();
    }
    let skip = line.len() - signal_ema.len();
    signal_ema
        .iter()
        .enumerate()
        .map(|(i, s)| line[i + skip] - *s)
        .collect()
}

/// Wilder's ADX with the directional indicators: `(adx, di_plus, di_minus)`,
/// all 0-100. Needs `2 * period + 1` candles.
pub fn adx(candles: &[Candle], period: usize) -> Option<(Decimal, Decimal, Decimal)> {
    if period == 0 || candles.len() < 2 * period + 1 {
        return None;
    }
    let n = Decimal::from(period);
    let mut tr = Vec::with_capacity(candles.len() - 1);
    let mut plus = Vec::with_capacity(candles.len() - 1);
    let mut minus = Vec::with_capacity(candles.len() - 1);
    for w in candles.windows(2) {
        let up = w[1].high - w[0].high;
        let down = w[0].low - w[1].low;
        tr.push(true_range(&w[1], w[0].close));
        plus.push(if up > down && up > Decimal::ZERO {
            up
        } else {
            Decimal::ZERO
        });
        minus.push(if down > up && down > Decimal::ZERO {
            down
        } else {
            Decimal::ZERO
        });
    }
    let mut s_tr: Decimal = tr[..period].iter().sum();
    let mut s_plus: Decimal = plus[..period].iter().sum();
    let mut s_minus: Decimal = minus[..period].iter().sum();

    let directional = |s_tr: Decimal, s_plus: Decimal, s_minus: Decimal| {
        if s_tr.is_zero() {
            return (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        }
        let di_plus = HUNDRED * s_plus / s_tr;
        let di_minus = HUNDRED * s_minus / s_tr;
        let sum = di_plus + di_minus;
        let dx = if sum.is_zero() {
            Decimal::ZERO
        } else {
            HUNDRED * (di_plus - di_minus).abs() / sum
        };
        (dx, di_plus, di_minus)
    };

    let (first_dx, mut di_plus, mut di_minus) = directional(s_tr, s_plus, s_minus);
    let mut dxs = vec![first_dx];
    for i in period..tr.len() {
        s_tr = s_tr - s_tr / n + tr[i];
        s_plus = s_plus - s_plus / n + plus[i];
        s_minus = s_minus - s_minus / n + minus[i];
        let (dx, p, m) = directional(s_tr, s_plus, s_minus);
        dxs.push(dx);
        di_plus = p;
        di_minus = m;
    }
    let mut adx = dxs[..period].iter().sum::<Decimal>() / n;
    for dx in &dxs[period..] {
        adx = (adx * (n - Decimal::ONE) + *dx) / n;
    }
    Some((adx, di_plus, di_minus))
}

/// Kaufman efficiency ratio over the last `n` changes: net move over the
/// sum of absolute moves, 0 when flat. Needs `n + 1` closes.
pub fn efficiency_ratio(closes: &[Decimal], n: usize) -> Option<Decimal> {
    if n == 0 || closes.len() < n + 1 {
        return None;
    }
    let window = &closes[closes.len() - n - 1..];
    let path: Decimal = window.windows(2).map(|w| (w[1] - w[0]).abs()).sum();
    if path.is_zero() {
        return Some(Decimal::ZERO);
    }
    Some((window[n] - window[0]).abs() / path)
}

/// Highest high and lowest low of the `n` bars before the latest bar.
pub fn donchian(candles: &[Candle], n: usize) -> Option<(Decimal, Decimal)> {
    if n == 0 || candles.len() < n + 1 {
        return None;
    }
    let window = &candles[candles.len() - 1 - n..candles.len() - 1];
    let high = window.iter().map(|c| c.high).max()?;
    let low = window.iter().map(|c| c.low).min()?;
    Some((high, low))
}

/// Bollinger bandwidth `(upper - lower) / middle = 2k * stdev / sma` for
/// every full `period` window, population standard deviation. Windows with
/// a zero mean yield zero.
pub fn bollinger_bandwidth_series(closes: &[Decimal], period: usize, k: Decimal) -> Vec<Decimal> {
    if period == 0 || closes.len() < period {
        return Vec::new();
    }
    let n = Decimal::from(period);
    closes
        .windows(period)
        .map(|w| {
            let mean = w.iter().sum::<Decimal>() / n;
            if mean.is_zero() {
                return Decimal::ZERO;
            }
            let variance = w.iter().map(|v| (*v - mean) * (*v - mean)).sum::<Decimal>() / n;
            Decimal::TWO * k * sqrt(variance) / mean
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use rust_decimal::dec;

    fn candle(high: Decimal, low: Decimal, close: Decimal) -> Candle {
        let t = Utc.timestamp_opt(0, 0).unwrap();
        Candle {
            open_time: t,
            close_time: t,
            open: close,
            high,
            low,
            close,
            volume: Decimal::ZERO,
            quote_volume: Decimal::ZERO,
            trades: 0,
        }
    }

    fn close_to(a: Decimal, b: Decimal) {
        assert!((a - b).abs() < dec!(0.000000001), "{a} != {b}");
    }

    #[test]
    fn sqrt_values() {
        close_to(sqrt(dec!(2)), dec!(1.41421356237));
        close_to(sqrt(dec!(0.0000000001)), dec!(0.00001));
        assert_eq!(sqrt(dec!(0)), dec!(0));
        assert_eq!(sqrt(dec!(-4)), dec!(0));
    }

    #[test]
    fn ema_seed_and_recursion() {
        // Seed (1+2+3)/3 = 2, alpha 0.5: 0.5*4+0.5*2 = 3, 0.5*5+0.5*3 = 4.
        let values = [dec!(1), dec!(2), dec!(3), dec!(4), dec!(5)];
        assert_eq!(ema(&values, 3), vec![dec!(2), dec!(3), dec!(4)]);
        assert!(ema(&values[..2], 3).is_empty());
        assert!(ema(&values, 0).is_empty());
    }

    #[test]
    fn rsi_extremes_and_hand_value() {
        let up: Vec<Decimal> = (1..=20).map(Decimal::from).collect();
        assert_eq!(rsi_wilder(&up, 14), Some(dec!(100)));
        // Changes +1, -1: average gain 0.5, loss 0.5, RS 1, RSI 50.
        assert_eq!(
            rsi_wilder(&[dec!(10), dec!(11), dec!(10)], 2),
            Some(dec!(50))
        );
        assert_eq!(rsi_wilder(&up[..14], 14), None);
        let down: Vec<Decimal> = (1..=20).rev().map(Decimal::from).collect();
        assert_eq!(rsi_wilder(&down, 14), Some(dec!(0)));
    }

    #[test]
    fn macd_histogram_shape() {
        let flat = vec![dec!(100); 40];
        let hist = macd_histogram(&flat, 12, 26, 9);
        assert_eq!(hist.len(), 40 - 26 - 9 + 2);
        assert!(hist.iter().all(|h| h.is_zero()));
        assert!(macd_histogram(&flat[..33], 12, 26, 9).is_empty());
        // Accelerating prices give a positive latest histogram.
        let curve: Vec<Decimal> = (0..60).map(|i| Decimal::from(i * i)).collect();
        let hist = macd_histogram(&curve, 12, 26, 9);
        assert!(hist.last().is_some_and(|h| *h > Decimal::ZERO));
    }

    #[test]
    fn adx_on_a_clean_uptrend() {
        // high = c+1, low = c-1: +DM 1, -DM 0, TR 2, so DI+ = 50, DI- = 0, ADX = 100.
        let candles: Vec<Candle> = (0..40)
            .map(|i| {
                let c = Decimal::from(100 + i);
                candle(c + dec!(1), c - dec!(1), c)
            })
            .collect();
        let (value, plus, minus) = adx(&candles, 14).unwrap();
        close_to(value, dec!(100));
        close_to(plus, dec!(50));
        assert_eq!(minus, dec!(0));
        assert!(adx(&candles[..28], 14).is_none());
    }

    #[test]
    fn adx_of_flat_market_is_zero() {
        let candles = vec![candle(dec!(10), dec!(10), dec!(10)); 40];
        assert_eq!(adx(&candles, 14), Some((dec!(0), dec!(0), dec!(0))));
    }

    #[test]
    fn efficiency_ratio_cases() {
        let line: Vec<Decimal> = (1..=20).map(Decimal::from).collect();
        assert_eq!(efficiency_ratio(&line, 14), Some(dec!(1)));
        // Net 3, path 2 + 2 + 1 = 5.
        let bent = [dec!(10), dec!(12), dec!(14), dec!(13)];
        assert_eq!(efficiency_ratio(&bent, 3), Some(dec!(0.6)));
        assert_eq!(efficiency_ratio(&[dec!(5); 20], 14), Some(dec!(0)));
        assert_eq!(efficiency_ratio(&line[..14], 14), None);
    }

    #[test]
    fn donchian_excludes_latest_bar() {
        let candles = [
            candle(dec!(5), dec!(2), dec!(3)),
            candle(dec!(6), dec!(1), dec!(3)),
            candle(dec!(7), dec!(3), dec!(3)),
            candle(dec!(100), dec!(0), dec!(3)),
        ];
        assert_eq!(donchian(&candles, 3), Some((dec!(7), dec!(1))));
        assert_eq!(donchian(&candles, 4), None);
    }

    #[test]
    fn bollinger_bandwidth_cases() {
        let flat = bollinger_bandwidth_series(&[dec!(7); 25], 20, dec!(2));
        assert_eq!(flat.len(), 6);
        assert!(flat.iter().all(|b| b.is_zero()));
        // [1, 3]: mean 2, population stdev 1, width 2*2*1/2 = 2.
        let series = bollinger_bandwidth_series(&[dec!(1), dec!(3)], 2, dec!(2));
        assert_eq!(series.len(), 1);
        close_to(series[0], dec!(2));
    }
}
