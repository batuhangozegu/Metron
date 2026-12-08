//! Turns a [`SymbolContext`] into [`Features`], and BTC's context into the
//! run-wide [`Backdrop`].

use rust_decimal::Decimal;

use super::indicators::{
    adx, bollinger_bandwidth_series, donchian, efficiency_ratio, ema, macd_histogram, rsi_wilder,
};
use super::volatility::{rvol_hour_of_day, yang_zhang_series};
use super::{Backdrop, Features, SymbolContext};
use crate::market::Candle;
use crate::market::atr::{self, PERCENTILE_WINDOW, percentile_of_latest};

const BB_PERIOD: usize = 20;
const BB_PERCENTILE_WINDOW: usize = 2_160;

/// Indicator snapshot for one pair. None when the pair has no closed daily
/// or hourly candle at all; individual indicators are None when their
/// history is too short. `backdrop` supplies BTC's return for `rs_btc`.
pub fn compute(ctx: &SymbolContext, backdrop: &Backdrop) -> Option<Features> {
    let last_day = ctx.daily.last()?;
    let last_hour = ctx.hourly.last()?;
    let daily_closes = closes(&ctx.daily);
    let hourly_closes = closes(&ctx.hourly);

    let (atr_1d, atr_percentile) = atr_and_percentile(ctx);
    let natr_1d = ratio(atr_1d, Some(last_day.close));
    let return_7d = return_7d(&daily_closes);

    let ema20 = ema(&daily_closes, 20);
    let slope_1d = match (ema20.len().checked_sub(6), atr_1d) {
        (Some(prev), Some(atr)) if !atr.is_zero() => {
            Some((ema20[ema20.len() - 1] - ema20[prev]) / atr)
        }
        _ => None,
    };

    let yz = yang_zhang_series(&ctx.daily, 20);
    let adx_1d = adx(&ctx.daily, 14);
    let adx_1h = adx(&ctx.hourly, 14);
    let donchian_1h = donchian(&ctx.hourly, 20);
    let bandwidth = bollinger_bandwidth_series(&hourly_closes, BB_PERIOD, Decimal::TWO);
    let ema21_1h = ema(&hourly_closes, 21);
    let macd = macd_histogram(&hourly_closes, 12, 26, 9);
    let previous_hour = ctx.hourly.len().checked_sub(2).map(|i| &ctx.hourly[i]);
    let range_1h = last_hour.high - last_hour.low;

    let rs_btc = if ctx.symbol == "BTCUSDT" {
        None
    } else {
        match (
            return_7d,
            natr_1d,
            backdrop.btc_return_7d,
            backdrop.btc_natr_1d,
        ) {
            (Some(r), Some(n), Some(br), Some(bn)) if !n.is_zero() && !bn.is_zero() => {
                Some(r / n - br / bn)
            }
            _ => None,
        }
    };

    Some(Features {
        daily_bars: ctx.daily.len(),
        hourly_bars: ctx.hourly.len(),
        last_hour_close_time: Some(last_hour.close_time),

        close_1d: last_day.close,
        ema20_1d: ema20.last().copied(),
        ema50_1d: ema(&daily_closes, 50).last().copied(),
        ema200_1d: ema(&daily_closes, 200).last().copied(),
        slope_1d,
        atr_1d,
        atr_percentile,
        yz_vol_1d: yz.last().copied(),
        yz_percentile: percentile_of_latest(&yz, PERCENTILE_WINDOW),
        adx_1d: adx_1d.map(|a| a.0),
        di_plus_1d: adx_1d.map(|a| a.1),
        di_minus_1d: adx_1d.map(|a| a.2),
        er14_1d: efficiency_ratio(&daily_closes, 14),
        return_7d,
        natr_1d,

        open_1h: last_hour.open,
        high_1h: last_hour.high,
        low_1h: last_hour.low,
        close_1h: last_hour.close,
        prev_high_1h: previous_hour.map(|c| c.high),
        prev_low_1h: previous_hour.map(|c| c.low),
        close_24h_ago: ctx
            .hourly
            .len()
            .checked_sub(25)
            .map(|i| ctx.hourly[i].close),
        ema21_1h: ema21_1h.last().copied(),
        ema21_1h_prev: ema21_1h.len().checked_sub(2).map(|i| ema21_1h[i]),
        ema50_1h: ema(&hourly_closes, 50).last().copied(),
        atr_1h: atr::wilder(&ctx.hourly, atr::PERIOD),
        rsi14_1h: rsi_wilder(&hourly_closes, 14),
        macd_hist_1h: macd.last().copied(),
        macd_hist_1h_prev: macd.len().checked_sub(2).map(|i| macd[i]),
        adx_1h: adx_1h.map(|a| a.0),
        er14_1h: efficiency_ratio(&hourly_closes, 14),
        donchian_high_20_1h: donchian_1h.map(|d| d.0),
        donchian_low_20_1h: donchian_1h.map(|d| d.1),
        bb_width_1h: bandwidth.last().copied(),
        bb_width_percentile_90d: percentile_of_latest(&bandwidth, BB_PERCENTILE_WINDOW),
        body_ratio_1h: if range_1h.is_zero() {
            None
        } else {
            Some((last_hour.close - last_hour.open).abs() / range_1h)
        },
        rvol_1h: rvol_hour_of_day(&ctx.hourly, 20),

        rs_btc,
    })
}

/// BTC regime for gate 2 and relative strength, from BTCUSDT's context.
pub fn backdrop(btc: &SymbolContext) -> Backdrop {
    let closes = closes(&btc.daily);
    let (atr_1d, btc_atr_percentile) = atr_and_percentile(btc);
    let btc_close = closes.last().copied();
    let ema50 = ema(&closes, 50);
    let btc_ema50 = ema50.last().copied();
    let btc_ema50_falling = ema50
        .len()
        .checked_sub(6)
        .is_some_and(|prev| ema50[ema50.len() - 1] < ema50[prev]);
    let spot_longs_halted = match (btc_atr_percentile, btc_close, btc_ema50) {
        (Some(p), Some(close), Some(ema)) => {
            p > Decimal::from(92) && close < ema && btc_ema50_falling
        }
        _ => false,
    };
    Backdrop {
        btc_atr_percentile,
        btc_close,
        btc_ema50,
        btc_ema50_falling,
        spot_longs_halted,
        btc_return_7d: return_7d(&closes),
        btc_natr_1d: ratio(atr_1d, btc_close),
    }
}

fn closes(candles: &[Candle]) -> Vec<Decimal> {
    candles.iter().map(|c| c.close).collect()
}

fn ratio(numerator: Option<Decimal>, denominator: Option<Decimal>) -> Option<Decimal> {
    match (numerator, denominator) {
        (Some(n), Some(d)) if !d.is_zero() => Some(n / d),
        _ => None,
    }
}

/// `close[t] / close[t-7] - 1` on daily closes.
fn return_7d(daily_closes: &[Decimal]) -> Option<Decimal> {
    let latest = *daily_closes.last()?;
    let past = *daily_closes.get(daily_closes.len().checked_sub(8)?)?;
    if past.is_zero() {
        return None;
    }
    Some(latest / past - Decimal::ONE)
}

/// Stored daily ATR and percentile, falling back to computing them.
fn atr_and_percentile(ctx: &SymbolContext) -> (Option<Decimal>, Option<Decimal>) {
    let atr_1d = ctx.atr_1d.or_else(|| atr::wilder(&ctx.daily, atr::PERIOD));
    let percentile = ctx.atr_1d_percentile.or_else(|| {
        percentile_of_latest(
            &atr::percent_series(&ctx.daily, atr::PERIOD),
            PERCENTILE_WINDOW,
        )
    });
    (atr_1d, percentile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::classify::CoinClass;
    use chrono::{Duration, TimeZone, Utc};
    use rust_decimal::dec;

    fn candle(open_time: chrono::DateTime<Utc>, span: Duration, close: Decimal) -> Candle {
        Candle {
            open_time,
            close_time: open_time + span - Duration::milliseconds(1),
            open: close - dec!(0.2),
            high: close + dec!(1),
            low: close - dec!(1),
            close,
            volume: dec!(10),
            quote_volume: dec!(1000) + close,
            trades: 5,
        }
    }

    /// Gently rising prices with a deterministic wobble.
    fn series(count: i64, span: Duration, step: Decimal) -> Vec<Candle> {
        let base = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        (0..count)
            .map(|i| {
                let wobble = Decimal::from((i * 7) % 5);
                candle(
                    base + span * i as i32,
                    span,
                    dec!(100) + step * Decimal::from(i) + wobble,
                )
            })
            .collect()
    }

    fn context(symbol: &str, daily: Vec<Candle>, hourly: Vec<Candle>) -> SymbolContext {
        SymbolContext {
            symbol: symbol.to_string(),
            coin_class: CoinClass::Core,
            now: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            daily,
            hourly,
            listing_complete: true,
            atr_1d: None,
            atr_1d_percent: None,
            atr_1d_percentile: None,
            spot_book: Default::default(),
            futures: None,
        }
    }

    fn full_context(symbol: &str) -> SymbolContext {
        context(
            symbol,
            series(420, Duration::days(1), dec!(0.5)),
            series(2250, Duration::hours(1), dec!(0.05)),
        )
    }

    #[test]
    fn compute_fills_every_field_with_enough_history() {
        let backdrop = Backdrop {
            btc_return_7d: Some(dec!(0.01)),
            btc_natr_1d: Some(dec!(0.02)),
            ..Backdrop::default()
        };
        let ctx = full_context("ETHUSDT");
        let f = compute(&ctx, &backdrop).unwrap();
        assert_eq!(f.daily_bars, 420);
        assert_eq!(f.hourly_bars, 2250);
        assert_eq!(
            f.last_hour_close_time,
            ctx.hourly.last().map(|c| c.close_time)
        );
        assert_eq!(f.close_1d, ctx.daily[419].close);
        for (name, value) in [
            ("ema20", f.ema20_1d),
            ("ema50", f.ema50_1d),
            ("ema200", f.ema200_1d),
            ("slope", f.slope_1d),
            ("atr", f.atr_1d),
            ("atr_p", f.atr_percentile),
            ("yz", f.yz_vol_1d),
            ("yz_p", f.yz_percentile),
            ("adx", f.adx_1d),
            ("di+", f.di_plus_1d),
            ("di-", f.di_minus_1d),
            ("er", f.er14_1d),
            ("ret7", f.return_7d),
            ("natr", f.natr_1d),
            ("prev_high", f.prev_high_1h),
            ("prev_low", f.prev_low_1h),
            ("c24", f.close_24h_ago),
            ("ema21", f.ema21_1h),
            ("ema21p", f.ema21_1h_prev),
            ("ema50h", f.ema50_1h),
            ("atr1h", f.atr_1h),
            ("rsi", f.rsi14_1h),
            ("macd", f.macd_hist_1h),
            ("macdp", f.macd_hist_1h_prev),
            ("adx1h", f.adx_1h),
            ("er1h", f.er14_1h),
            ("dh", f.donchian_high_20_1h),
            ("dl", f.donchian_low_20_1h),
            ("bb", f.bb_width_1h),
            ("bbp", f.bb_width_percentile_90d),
            ("body", f.body_ratio_1h),
            ("rvol", f.rvol_1h),
            ("rs", f.rs_btc),
        ] {
            assert!(value.is_some(), "{name} missing");
        }
        // Rising market: EMAs stack, slope and return positive.
        assert!(f.ema20_1d > f.ema50_1d && f.ema50_1d > f.ema200_1d);
        assert!(f.slope_1d.unwrap() > Decimal::ZERO);
        assert!(f.return_7d.unwrap() > Decimal::ZERO);
        let p = f.atr_percentile.unwrap();
        assert!(p >= Decimal::ZERO && p <= Decimal::ONE_HUNDRED);
        let rsi = f.rsi14_1h.unwrap();
        assert!(rsi > Decimal::ZERO && rsi <= Decimal::ONE_HUNDRED);
        assert!(f.donchian_high_20_1h >= f.donchian_low_20_1h);
        assert_eq!(f.close_24h_ago, Some(ctx.hourly[2250 - 25].close));
        assert_eq!(f.prev_high_1h, Some(ctx.hourly[2248].high));
        assert_eq!(f.body_ratio_1h, Some(dec!(0.1)));
    }

    #[test]
    fn compute_handles_short_history_and_btc() {
        assert!(compute(&context("X", vec![], vec![]), &Backdrop::default()).is_none());
        let ctx = context(
            "BTCUSDT",
            series(10, Duration::days(1), dec!(1)),
            series(5, Duration::hours(1), dec!(1)),
        );
        let f = compute(&ctx, &Backdrop::default()).unwrap();
        assert!(f.ema200_1d.is_none() && f.atr_percentile.is_none());
        assert!(f.rs_btc.is_none() && f.rsi14_1h.is_none() && f.close_24h_ago.is_none());
        assert!(f.return_7d.is_some());
        // BTC never gets a relative strength against itself.
        let btc = full_context("BTCUSDT");
        let bd = backdrop(&btc);
        assert!(compute(&btc, &bd).unwrap().rs_btc.is_none());
    }

    #[test]
    fn stored_atr_values_take_precedence() {
        let mut ctx = full_context("ETHUSDT");
        ctx.atr_1d = Some(dec!(4));
        ctx.atr_1d_percentile = Some(dec!(42));
        let f = compute(&ctx, &Backdrop::default()).unwrap();
        assert_eq!(f.atr_1d, Some(dec!(4)));
        assert_eq!(f.atr_percentile, Some(dec!(42)));
    }

    #[test]
    fn backdrop_halts_longs_only_in_a_stressed_downtrend() {
        // Falling market: close under a falling EMA50.
        let mut falling = full_context("BTCUSDT");
        let base = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        falling.daily = (0..420)
            .map(|i| {
                candle(
                    base + Duration::days(i),
                    Duration::days(1),
                    dec!(500) - Decimal::from(i),
                )
            })
            .collect();
        falling.atr_1d_percentile = Some(dec!(95));
        let b = backdrop(&falling);
        assert_eq!(b.btc_close, Some(dec!(81)));
        assert!(b.btc_ema50_falling);
        assert!(b.btc_ema50.unwrap() > b.btc_close.unwrap());
        assert!(b.spot_longs_halted);
        assert!(b.btc_return_7d.unwrap() < Decimal::ZERO);
        assert!(b.btc_natr_1d.is_some());

        // Calm: percentile at the threshold does not halt.
        falling.atr_1d_percentile = Some(dec!(92));
        assert!(!backdrop(&falling).spot_longs_halted);

        // Stressed but rising: no halt.
        let mut rising = full_context("BTCUSDT");
        rising.atr_1d_percentile = Some(dec!(99));
        let b = backdrop(&rising);
        assert!(!b.btc_ema50_falling);
        assert!(!b.spot_longs_halted);

        // No data at all.
        let empty = backdrop(&context("BTCUSDT", vec![], vec![]));
        assert_eq!(empty, Backdrop::default());
    }
}
