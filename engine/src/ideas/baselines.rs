//! Forecasting baselines compared against `mtf_structural_v1` in
//! walk-forward backtests (docs/INTELLIGENCE.md 4.4): `ridge_arx_v1` and
//! `holt_damped_v1`. Pure Rust, no external ML runtime.
//!
//! Both models read only `ctx.daily` and `ctx.hourly` and ignore every candle
//! closed after `ctx.now`, so a backtest may call them at any historical
//! point. Spot shorts and stablecoins abstain, like the live model.
//!
//! # Deviations from the spec
//!
//! * `ridge_arx_v1` omits the lagged BTC return and the perpetual funding
//!   rate: their history is not part of [`SymbolContext`].
//! * `holt_damped_v1` scales the one-step residual quantiles to 24 hours by
//!   `sqrt(24)` (the random-walk horizon rule) instead of by the Yang-Zhang
//!   sigma. The residuals already measure the model's own hourly error on this
//!   very window, so they are the self-consistent noise scale, and it keeps
//!   the model independent of the daily estimator.
//!
//! # Scores
//!
//! Each model has one reason whose score is `PUBLICATION_THRESHOLD` exactly at
//! the model's own entry threshold and grows linearly with signal strength,
//! clamped at 100, so "threshold met" is equivalent to "publishable".
//!
//! # Decimal boundary
//!
//! All maths is f64 inside this module (the section 2.2 quarantine); every
//! number leaving it is a Decimal quantized to six fractional digits.
//! NaN, infinity or a singular system make the model abstain.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};

use super::{
    AccountMarket, Candidate, CandidateSignal, PUBLICATION_THRESHOLD, Reason, Side, SignalModel,
    SymbolContext, decimal_string,
};
use crate::market::Candle;

/// Ridge penalty on standardized features.
pub const RIDGE_LAMBDA: f64 = 1.0;
/// Minimum |forecast| in daily-ATR units for `ridge_arx_v1` to emit.
pub const THRESHOLD_ATR: f64 = 0.85;
/// Training window: 60 days of hourly samples.
pub const RIDGE_TRAIN_HOURS: usize = 60 * 24;
/// Forecast and label horizon in hourly bars.
pub const HORIZON_HOURS: usize = 24;
/// Fewest usable training samples before the ridge fit is trusted.
pub const RIDGE_MIN_SAMPLES: usize = 500;
const RIDGE_FEATURES: usize = 5;
/// Earliest hourly index with every regressor defined (24h lag).
const RIDGE_WARMUP: usize = 24;
const ER_PERIOD: usize = 14;
const RVOL_PERIOD: usize = 20;
const DAILY_ATR_PERIOD: usize = 14;

/// Holt fit window: 30 days of hourly log closes.
pub const HOLT_WINDOW_HOURS: usize = 30 * 24;
/// Fewest hourly closes needed for the Holt fit.
pub const HOLT_MIN_BARS: usize = 14 * 24;
pub const HOLT_PHI_GRID: [f64; 5] = [0.85, 0.88, 0.91, 0.94, 0.96];
pub const HOLT_ALPHA_GRID: [f64; 3] = [0.2, 0.4, 0.6];
pub const HOLT_BETA_GRID: [f64; 3] = [0.02, 0.05, 0.1];
/// Median forecast must reach this many R in the trade direction.
pub const HOLT_MEDIAN_MIN_R: f64 = 0.5;
/// The adverse quantile (P10 long, P90 short) must stay inside this many R.
pub const HOLT_ADVERSE_MAX_R: f64 = 1.0;
/// Bars used to initialize the trend; residuals start after them.
const HOLT_BURN_IN: usize = 24;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Quantize to six fractional digits; None for NaN or infinity.
fn q6(value: f64) -> Option<Decimal> {
    if !value.is_finite() {
        return None;
    }
    Some(Decimal::from_f64(value)?.round_dp(6))
}

fn q6_string(value: f64) -> Option<String> {
    q6(value).map(decimal_string)
}

/// Candles closed at or before `now` (candles are oldest first).
fn closed_until(candles: &[Candle], now: chrono::DateTime<chrono::Utc>) -> &[Candle] {
    &candles[..candles.partition_point(|c| c.close_time <= now)]
}

/// Wilder ATR(14) per daily candle; `None` before the first full window.
fn daily_atr_series(daily: &[Candle]) -> Option<Vec<Option<f64>>> {
    let n = DAILY_ATR_PERIOD;
    if daily.len() <= n {
        return None;
    }
    let mut tr = Vec::with_capacity(daily.len());
    tr.push(0.0);
    for pair in daily.windows(2) {
        let (high, low, prev) = (
            pair[1].high.to_f64()?,
            pair[1].low.to_f64()?,
            pair[0].close.to_f64()?,
        );
        tr.push(
            (high - low)
                .max((high - prev).abs())
                .max((low - prev).abs()),
        );
    }
    let mut out = vec![None; daily.len()];
    let mut atr = tr[1..=n].iter().sum::<f64>() / n as f64;
    out[n] = Some(atr);
    for i in n + 1..daily.len() {
        atr = (atr * (n as f64 - 1.0) + tr[i]) / n as f64;
        out[i] = Some(atr);
    }
    Some(out)
}

/// Linear score: exactly the publication threshold at `strength == 1`
/// (the model's own entry threshold), 100 at the clamp.
fn score_from_strength(strength: f64) -> Option<u32> {
    if !strength.is_finite() || strength < 1.0 {
        return None;
    }
    let raw = (f64::from(PUBLICATION_THRESHOLD) * strength).round();
    Some(raw.clamp(f64::from(PUBLICATION_THRESHOLD), 100.0) as u32)
}

fn single_reason_signal(
    id: &'static str,
    factor_id: &'static str,
    score: u32,
    metrics: BTreeMap<String, String>,
    message_en: String,
    message_tr: String,
) -> CandidateSignal {
    CandidateSignal {
        strategy_id: id,
        raw_score: score,
        setup: "none",
        reasons: vec![Reason {
            factor_id,
            score,
            max_score: 100,
            metrics,
            message_en,
            message_tr,
        }],
    }
}

fn allowed(candidate: &Candidate<'_>) -> bool {
    !(candidate.market == AccountMarket::Spot && candidate.side == Side::Short)
}

// ---------------------------------------------------------------------------
// ridge_arx_v1
// ---------------------------------------------------------------------------

/// Ridge autoregression on ATR-standardized lagged returns, Kaufman ER and
/// ln(RVOL), refit at every evaluation on the last 60 days of labelled hours.
pub struct RidgeArxV1;

impl SignalModel for RidgeArxV1 {
    fn id(&self) -> &'static str {
        "ridge_arx_v1"
    }

    fn evaluate(&self, candidate: &Candidate<'_>) -> Option<CandidateSignal> {
        if !allowed(candidate) {
            return None;
        }
        let forecast = ridge_forecast(candidate.ctx)?;
        let long = candidate.side == Side::Long;
        let signed = if long {
            forecast.y_hat
        } else {
            -forecast.y_hat
        };
        let score = score_from_strength(signed / THRESHOLD_ATR)?;
        let forecast_text = q6_string(forecast.y_hat)?;
        let threshold_text = q6_string(THRESHOLD_ATR)?;
        let mut metrics = BTreeMap::new();
        metrics.insert("forecast_atr".into(), forecast_text.clone());
        metrics.insert("threshold_atr".into(), threshold_text.clone());
        metrics.insert("lambda".into(), q6_string(RIDGE_LAMBDA)?);
        metrics.insert("training_samples".into(), forecast.samples.to_string());
        let (dir_en, dir_tr) = if long {
            ("up", "yukarı")
        } else {
            ("down", "aşağı")
        };
        let message_en = format!(
            "Ridge regression forecasts a 24h move {dir_en} of {forecast_text} daily ATR, beyond the {threshold_text} ATR threshold."
        );
        let message_tr = format!(
            "Ridge regresyonu 24 saatlik hareketi {dir_tr} yönde {forecast_text} günlük ATR olarak öngörüyor; eşik {threshold_text} ATR."
        );
        Some(single_reason_signal(
            self.id(),
            "ridge_forecast",
            score,
            metrics,
            message_en,
            message_tr,
        ))
    }
}

struct RidgeForecast {
    y_hat: f64,
    samples: usize,
}

#[allow(clippy::needless_range_loop)]
fn ridge_forecast(ctx: &SymbolContext) -> Option<RidgeForecast> {
    let daily = closed_until(&ctx.daily, ctx.now);
    let hourly = closed_until(&ctx.hourly, ctx.now);
    let atr_daily = daily_atr_series(daily)?;
    let n = hourly.len();
    if n < RIDGE_WARMUP + HORIZON_HOURS + 1 {
        return None;
    }
    // Only the slice that can matter is converted: the training samples, the
    // 24h label lookahead and the warm-up before the first sample.
    let span = RIDGE_TRAIN_HOURS + HORIZON_HOURS + RIDGE_WARMUP + 1;
    let slice = &hourly[n.saturating_sub(span)..];
    let m = slice.len();
    let close: Vec<f64> = slice
        .iter()
        .map(|c| c.close.to_f64())
        .collect::<Option<_>>()?;
    let quote: Vec<f64> = slice
        .iter()
        .map(|c| c.quote_volume.to_f64())
        .collect::<Option<_>>()?;

    // Features at slice index i (needs i >= RIDGE_WARMUP).
    let features_at = |i: usize| -> Option<(f64, [f64; RIDGE_FEATURES])> {
        let atr_idx = daily.partition_point(|d| d.close_time <= slice[i].close_time);
        let atr = atr_daily.get(atr_idx.checked_sub(1)?).copied().flatten()?;
        if atr <= 0.0 || !atr.is_finite() {
            return None;
        }
        let c = close[i];
        let ret = |lag: usize| (c - close[i - lag]) / atr;
        let path: f64 = (i - ER_PERIOD + 1..=i)
            .map(|k| (close[k] - close[k - 1]).abs())
            .sum();
        let er = if path > 0.0 {
            (c - close[i - ER_PERIOD]).abs() / path
        } else {
            0.0
        };
        let mut prev = [0.0_f64; RVOL_PERIOD];
        prev.copy_from_slice(&quote[i - RVOL_PERIOD..i]);
        let (_, median, _) = prev.select_nth_unstable_by(RVOL_PERIOD / 2, f64::total_cmp);
        let median = *median;
        if quote[i] <= 0.0 || median <= 0.0 {
            return None;
        }
        let x = [ret(1), ret(4), ret(24), er, (quote[i] / median).ln()];
        if x.iter().any(|v| !v.is_finite()) {
            return None;
        }
        Some((atr, x))
    };

    let last = m - 1;
    let mut xs: Vec<[f64; RIDGE_FEATURES]> = Vec::new();
    let mut ys: Vec<f64> = Vec::new();
    // Label window [i, i + 24] must end at or before the last closed candle.
    if last >= RIDGE_WARMUP + HORIZON_HOURS {
        let lo = RIDGE_WARMUP.max((last - HORIZON_HOURS + 1).saturating_sub(RIDGE_TRAIN_HOURS));
        for i in lo..=last - HORIZON_HOURS {
            if let Some((atr, x)) = features_at(i) {
                let y = (close[i + HORIZON_HOURS] - close[i]) / atr;
                if y.is_finite() {
                    xs.push(x);
                    ys.push(y);
                }
            }
        }
    }
    if xs.len() < RIDGE_MIN_SAMPLES {
        return None;
    }
    let (_, x_now) = features_at(last)?;

    let count = xs.len() as f64;
    let mut mean = [0.0; RIDGE_FEATURES];
    for x in &xs {
        for j in 0..RIDGE_FEATURES {
            mean[j] += x[j] / count;
        }
    }
    let mut std = [0.0; RIDGE_FEATURES];
    for x in &xs {
        for j in 0..RIDGE_FEATURES {
            std[j] += (x[j] - mean[j]).powi(2) / count;
        }
    }
    for s in &mut std {
        *s = s.sqrt();
    }
    let y_mean = ys.iter().sum::<f64>() / count;
    let standardize = |x: &[f64; RIDGE_FEATURES]| -> [f64; RIDGE_FEATURES] {
        let mut z = [0.0; RIDGE_FEATURES];
        for j in 0..RIDGE_FEATURES {
            // A constant column carries no information: leave it at zero.
            if std[j] > 1e-12 {
                z[j] = (x[j] - mean[j]) / std[j];
            }
        }
        z
    };
    let mut xtx = [[0.0; RIDGE_FEATURES]; RIDGE_FEATURES];
    let mut xty = [0.0; RIDGE_FEATURES];
    for (x, y) in xs.iter().zip(&ys) {
        let z = standardize(x);
        let yc = y - y_mean;
        for a in 0..RIDGE_FEATURES {
            xty[a] += z[a] * yc;
            for b in 0..=a {
                xtx[a][b] += z[a] * z[b];
            }
        }
    }
    for a in 0..RIDGE_FEATURES {
        for b in 0..a {
            xtx[b][a] = xtx[a][b];
        }
    }
    let w = solve_ridge(&xtx, &xty, RIDGE_LAMBDA)?;
    let z_now = standardize(&x_now);
    let y_hat = y_mean + w.iter().zip(&z_now).map(|(a, b)| a * b).sum::<f64>();
    y_hat.is_finite().then_some(RidgeForecast {
        y_hat,
        samples: xs.len(),
    })
}

/// Solve `(xtx + lambda I) w = xty` by Cholesky. None when the matrix is not
/// positive definite or the result is not finite.
#[allow(clippy::needless_range_loop)]
fn solve_ridge<const N: usize>(
    xtx: &[[f64; N]; N],
    xty: &[f64; N],
    lambda: f64,
) -> Option<[f64; N]> {
    let mut l = [[0.0_f64; N]; N];
    for i in 0..N {
        for j in 0..=i {
            let mut sum = xtx[i][j] + if i == j { lambda } else { 0.0 };
            for k in 0..j {
                sum -= l[i][k] * l[j][k];
            }
            if i == j {
                if sum <= 1e-12 || !sum.is_finite() {
                    return None;
                }
                l[i][i] = sum.sqrt();
            } else {
                l[i][j] = sum / l[j][j];
            }
        }
    }
    let mut forward = [0.0_f64; N];
    for i in 0..N {
        let mut sum = xty[i];
        for k in 0..i {
            sum -= l[i][k] * forward[k];
        }
        forward[i] = sum / l[i][i];
    }
    let mut w = [0.0_f64; N];
    for i in (0..N).rev() {
        let mut sum = forward[i];
        for k in i + 1..N {
            sum -= l[k][i] * w[k];
        }
        w[i] = sum / l[i][i];
    }
    w.iter().all(|v| v.is_finite()).then_some(w)
}

// ---------------------------------------------------------------------------
// holt_damped_v1
// ---------------------------------------------------------------------------

/// Gardner-McKenzie damped-trend smoothing on 30 days of hourly log closes
/// with an empirical 24h quantile cone in R units.
pub struct HoltDampedV1;

impl SignalModel for HoltDampedV1 {
    fn id(&self) -> &'static str {
        "holt_damped_v1"
    }

    fn evaluate(&self, candidate: &Candidate<'_>) -> Option<CandidateSignal> {
        if !allowed(candidate) {
            return None;
        }
        let ctx = candidate.ctx;
        let multiplier = crate::risk::class_rules(ctx.coin_class)
            .ok()?
            .atr_multiplier
            .to_f64()?;
        let daily = closed_until(&ctx.daily, ctx.now);
        let hourly = closed_until(&ctx.hourly, ctx.now);
        let atr = daily_atr_series(daily)?.last().copied().flatten()?;
        let last_close = hourly.last()?.close.to_f64()?;
        if atr <= 0.0 || last_close <= 0.0 {
            return None;
        }
        let r_unit = (1.0 + atr * multiplier / last_close).ln();
        if !(r_unit.is_finite() && r_unit > 0.0) {
            return None;
        }
        let fit = holt_fit(hourly)?;
        let (p10, p50, p90) = (fit.p10 / r_unit, fit.p50 / r_unit, fit.p90 / r_unit);
        let long = candidate.side == Side::Long;
        let (median_signed, adverse_ok) = if long {
            (p50, p10 > -HOLT_ADVERSE_MAX_R)
        } else {
            (-p50, p90 < HOLT_ADVERSE_MAX_R)
        };
        if !adverse_ok {
            return None;
        }
        let score = score_from_strength(median_signed / HOLT_MEDIAN_MIN_R)?;

        let mut metrics = BTreeMap::new();
        metrics.insert("forecast_log_move".into(), q6_string(fit.forecast)?);
        metrics.insert("r_unit".into(), q6_string(r_unit)?);
        metrics.insert("p10_r".into(), q6_string(p10)?);
        metrics.insert("p50_r".into(), q6_string(p50)?);
        metrics.insert("p90_r".into(), q6_string(p90)?);
        metrics.insert("median_threshold_r".into(), q6_string(HOLT_MEDIAN_MIN_R)?);
        metrics.insert("adverse_limit_r".into(), q6_string(HOLT_ADVERSE_MAX_R)?);
        metrics.insert("phi".into(), q6_string(fit.phi)?);
        metrics.insert("alpha".into(), q6_string(fit.alpha)?);
        metrics.insert("beta".into(), q6_string(fit.beta)?);
        metrics.insert("training_samples".into(), fit.samples.to_string());
        let p50_text = q6_string(p50)?;
        let adverse_text = q6_string(if long { p10 } else { p90 })?;
        let phi_text = q6_string(fit.phi)?;
        let (dir_en, dir_tr, tail) = if long {
            ("up", "yukarı", "P10")
        } else {
            ("down", "aşağı", "P90")
        };
        let message_en = format!(
            "Damped-trend smoothing (phi {phi_text}) puts the median 24h move {dir_en} at {p50_text} R; {tail} is {adverse_text} R, inside the 1R stop."
        );
        let message_tr = format!(
            "Sönümlü trend düzeltmesi (phi {phi_text}) 24 saatlik medyan hareketi {dir_tr} yönde {p50_text} R görüyor; {tail} {adverse_text} R ile 1R stop içinde."
        );
        Some(single_reason_signal(
            self.id(),
            "holt_forecast",
            score,
            metrics,
            message_en,
            message_tr,
        ))
    }
}

struct HoltFit {
    phi: f64,
    alpha: f64,
    beta: f64,
    /// Forecast cumulative 24h log move from the last close.
    forecast: f64,
    /// 24h quantiles in log units, around the forecast.
    p10: f64,
    p50: f64,
    p90: f64,
    samples: usize,
}

/// One-step SSE and final state of a damped-trend filter.
struct HoltRun {
    sse: f64,
    level: f64,
    trend: f64,
}

fn holt_run(
    y: &[f64],
    alpha: f64,
    beta: f64,
    phi: f64,
    mut residuals: Option<&mut Vec<f64>>,
) -> HoltRun {
    let k = HOLT_BURN_IN - 1;
    let mut level = y[k];
    let mut trend = (y[k] - y[0]) / k as f64;
    let mut sse = 0.0;
    for &obs in &y[HOLT_BURN_IN..] {
        let predicted = level + phi * trend;
        let err = obs - predicted;
        sse += err * err;
        if let Some(out) = residuals.as_deref_mut() {
            out.push(err);
        }
        let new_level = predicted + alpha * err;
        trend = phi * trend + beta * (new_level - level - phi * trend);
        level = new_level;
    }
    HoltRun { sse, level, trend }
}

fn holt_fit(hourly: &[Candle]) -> Option<HoltFit> {
    if hourly.len() < HOLT_MIN_BARS {
        return None;
    }
    let tail = &hourly[hourly.len().saturating_sub(HOLT_WINDOW_HOURS)..];
    let mut y = Vec::with_capacity(tail.len());
    for c in tail {
        let close = c.close.to_f64()?;
        if close <= 0.0 {
            return None;
        }
        y.push(close.ln());
    }
    let mut best: Option<(f64, f64, f64, f64)> = None;
    for &phi in &HOLT_PHI_GRID {
        for &alpha in &HOLT_ALPHA_GRID {
            for &beta in &HOLT_BETA_GRID {
                let run = holt_run(&y, alpha, beta, phi, None);
                if run.sse.is_finite() && best.is_none_or(|b| run.sse < b.0) {
                    best = Some((run.sse, phi, alpha, beta));
                }
            }
        }
    }
    let (_, phi, alpha, beta) = best?;
    let mut residuals = Vec::with_capacity(y.len());
    let run = holt_run(&y, alpha, beta, phi, Some(&mut residuals));
    // Damped trend sum over the horizon: phi + phi^2 + ... + phi^24.
    let mut damp = 0.0;
    let mut power = 1.0;
    for _ in 0..HORIZON_HOURS {
        power *= phi;
        damp += power;
    }
    let last_obs = *y.last()?;
    let forecast = run.level + damp * run.trend - last_obs;
    residuals.sort_unstable_by(f64::total_cmp);
    let quantile = |p: f64| -> f64 {
        let pos = p * (residuals.len() - 1) as f64;
        let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
        residuals[lo] + (residuals[hi] - residuals[lo]) * (pos - lo as f64)
    };
    let scale = (HORIZON_HOURS as f64).sqrt();
    let fit = HoltFit {
        phi,
        alpha,
        beta,
        forecast,
        p10: forecast + scale * quantile(0.10),
        p50: forecast + scale * quantile(0.50),
        p90: forecast + scale * quantile(0.90),
        samples: residuals.len(),
    };
    [fit.forecast, fit.p10, fit.p50, fit.p90]
        .iter()
        .all(|v| v.is_finite())
        .then_some(fit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ideas::{Backdrop, Features, Regime};
    use crate::market::classify::CoinClass;
    use chrono::{DateTime, Duration, TimeZone, Utc};

    fn start() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
    }

    /// Deterministic noise in [-1, 1].
    fn noise(state: &mut u64) -> f64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*state >> 33) as f64 / (1u64 << 31) as f64) * 2.0 - 1.0
    }

    /// `hours` hourly bars from `start()`; `log_step(i)` is the drift of bar i
    /// and `sigma` the hourly noise; daily candles aggregate whole days.
    #[allow(clippy::chunks_exact_to_as_chunks)]
    fn series(
        hours: usize,
        sigma: f64,
        wick: f64,
        log_step: impl Fn(usize) -> f64,
    ) -> (Vec<Candle>, Vec<Candle>) {
        let mut state = 7_u64;
        let mut price = 100.0_f64;
        let mut hourly = Vec::new();
        for i in 0..hours {
            let open = price;
            price *= (log_step(i) + sigma * noise(&mut state)).exp();
            let open_time = start() + Duration::hours(i as i64);
            let hi = open.max(price) * (1.0 + wick);
            let lo = open.min(price) * (1.0 - wick);
            hourly.push(candle(
                open_time,
                Duration::hours(1),
                [open, hi, lo, price],
                1000.0 * (1.0 + 0.3 * noise(&mut state)),
            ));
        }
        let mut daily = Vec::new();
        for chunk in hourly.chunks_exact(24) {
            let hi = chunk
                .iter()
                .map(|c| c.high.to_f64().unwrap())
                .fold(f64::MIN, f64::max);
            let lo = chunk
                .iter()
                .map(|c| c.low.to_f64().unwrap())
                .fold(f64::MAX, f64::min);
            daily.push(candle(
                chunk[0].open_time,
                Duration::days(1),
                [
                    chunk[0].open.to_f64().unwrap(),
                    hi,
                    lo,
                    chunk[23].close.to_f64().unwrap(),
                ],
                24_000.0,
            ));
        }
        (hourly, daily)
    }

    /// `ohlc` is [open, high, low, close].
    fn candle(open_time: DateTime<Utc>, len: Duration, ohlc: [f64; 4], quote: f64) -> Candle {
        let d = |v: f64| Decimal::from_f64(v).unwrap();
        Candle {
            open_time,
            close_time: open_time + len - Duration::milliseconds(1),
            open: d(ohlc[0]),
            high: d(ohlc[1]),
            low: d(ohlc[2]),
            close: d(ohlc[3]),
            volume: d(quote / ohlc[3]),
            quote_volume: d(quote),
            trades: 10,
        }
    }

    fn context(hourly: Vec<Candle>, daily: Vec<Candle>) -> SymbolContext {
        SymbolContext {
            symbol: "TESTUSDT".into(),
            coin_class: CoinClass::Large,
            now: hourly.last().map(|c| c.close_time).unwrap_or_else(start),
            daily,
            hourly,
            listing_complete: true,
            atr_1d: None,
            atr_1d_percentile: None,
            spot_book: Default::default(),
            futures: None,
        }
    }

    fn eval(
        model: &dyn SignalModel,
        ctx: &SymbolContext,
        side: Side,
        market: AccountMarket,
    ) -> Option<CandidateSignal> {
        let features = Features::default();
        let backdrop = Backdrop::default();
        model.evaluate(&Candidate {
            ctx,
            features: &features,
            backdrop: &backdrop,
            regime: Regime::Unknown,
            market,
            side,
        })
    }

    const FUT: AccountMarket = AccountMarket::Futures;

    fn steady(sign: f64) -> SymbolContext {
        let (h, d) = series(75 * 24, 0.0001, 0.00005, |_| sign * 0.0003);
        context(h, d)
    }

    /// Quiet for 27 days, then a three-day run.
    fn breakout(sign: f64) -> SymbolContext {
        let total = 30 * 24;
        let (h, d) = series(total, 0.001, 0.0005, |i| {
            if i >= total - 72 { sign * 0.0015 } else { 0.0 }
        });
        context(h, d)
    }

    fn flat() -> SymbolContext {
        let (h, d) = series(90 * 24, 0.004, 0.001, |_| 0.0);
        context(h, d)
    }

    fn sum_matches(s: &CandidateSignal) {
        assert_eq!(s.raw_score, s.reasons.iter().map(|r| r.score).sum::<u32>());
        assert!(s.raw_score >= PUBLICATION_THRESHOLD && s.raw_score <= 100);
        assert_eq!(s.setup, "none");
        for r in &s.reasons {
            assert!(!r.message_en.is_empty() && !r.message_tr.is_empty());
            assert!(!r.message_tr.contains('?'));
            assert!(r.score <= r.max_score);
        }
    }

    #[test]
    fn ridge_solver_known_system() {
        // (A + 1*I) w = b with A = [[3,1],[1,2]] -> [[4,1],[1,3]].
        let w = solve_ridge(&[[3.0, 1.0], [1.0, 2.0]], &[1.0, 2.0], 1.0).unwrap();
        // det = 11; inverse = [[3,-1],[-1,4]]/11.
        assert!((w[0] - 1.0 / 11.0).abs() < 1e-12);
        assert!((w[1] - 7.0 / 11.0).abs() < 1e-12);
        // Singular without ridge.
        assert!(solve_ridge(&[[1.0, 1.0], [1.0, 1.0]], &[1.0, 1.0], 0.0).is_none());
        assert!(solve_ridge(&[[f64::NAN]], &[1.0], 1.0).is_none());
    }

    #[test]
    fn score_maps_threshold_to_68() {
        assert_eq!(score_from_strength(1.0), Some(PUBLICATION_THRESHOLD));
        assert_eq!(score_from_strength(0.999), None);
        assert_eq!(score_from_strength(1.2), Some(82));
        assert_eq!(score_from_strength(5.0), Some(100));
        assert_eq!(score_from_strength(f64::NAN), None);
    }

    #[test]
    fn ridge_long_on_uptrend_short_on_downtrend() {
        let up = steady(1.0);
        let s = eval(&RidgeArxV1, &up, Side::Long, FUT).expect("long");
        sum_matches(&s);
        assert_eq!(s.strategy_id, "ridge_arx_v1");
        assert_eq!(s.reasons[0].factor_id, "ridge_forecast");
        assert!(s.reasons[0].metrics.contains_key("training_samples"));
        assert!(eval(&RidgeArxV1, &up, Side::Short, FUT).is_none());

        let down = steady(-1.0);
        let s = eval(&RidgeArxV1, &down, Side::Short, FUT).expect("short");
        sum_matches(&s);
        assert!(eval(&RidgeArxV1, &down, Side::Long, FUT).is_none());
        // Spot cannot short.
        assert!(eval(&RidgeArxV1, &down, Side::Short, AccountMarket::Spot).is_none());
    }

    #[test]
    fn holt_long_on_uptrend_short_on_downtrend() {
        let up = breakout(1.0);
        let s = eval(&HoltDampedV1, &up, Side::Long, FUT).expect("long");
        sum_matches(&s);
        assert_eq!(s.strategy_id, "holt_damped_v1");
        assert_eq!(s.reasons[0].factor_id, "holt_forecast");
        for key in ["phi", "p10_r", "p50_r", "p90_r", "forecast_log_move"] {
            assert!(s.reasons[0].metrics.contains_key(key), "{key}");
        }
        assert!(eval(&HoltDampedV1, &up, Side::Short, FUT).is_none());

        let down = breakout(-1.0);
        let s = eval(&HoltDampedV1, &down, Side::Short, FUT).expect("short");
        sum_matches(&s);
        assert!(eval(&HoltDampedV1, &down, Side::Long, FUT).is_none());
    }

    #[test]
    fn flat_noise_abstains() {
        let ctx = flat();
        for side in [Side::Long, Side::Short] {
            assert!(eval(&RidgeArxV1, &ctx, side, FUT).is_none());
            assert!(eval(&HoltDampedV1, &ctx, side, FUT).is_none());
        }
    }

    #[test]
    fn short_history_abstains() {
        let (h, d) = series(10 * 24, 0.0002, 0.0001, |_| 0.0005);
        let ctx = context(h, d);
        assert!(eval(&RidgeArxV1, &ctx, Side::Long, FUT).is_none());
        assert!(eval(&HoltDampedV1, &ctx, Side::Long, FUT).is_none());
        let empty = context(Vec::new(), Vec::new());
        assert!(eval(&RidgeArxV1, &empty, Side::Long, FUT).is_none());
        assert!(eval(&HoltDampedV1, &empty, Side::Long, FUT).is_none());
    }

    #[test]
    fn stablecoin_abstains() {
        let mut ctx = breakout(1.0);
        ctx.coin_class = CoinClass::Stable;
        assert!(eval(&HoltDampedV1, &ctx, Side::Long, FUT).is_none());
    }

    #[test]
    fn never_reads_candles_after_now() {
        let cases: [(SymbolContext, &dyn SignalModel); 2] =
            [(steady(1.0), &RidgeArxV1), (breakout(1.0), &HoltDampedV1)];
        for (full, model) in cases {
            // A context that ends 40 hours earlier with the later candles
            // physically absent, versus the full series with `now` rewound.
            let cut = full.hourly.len() - 40;
            let now = full.hourly[cut - 1].close_time;
            let truncated = SymbolContext {
                now,
                hourly: full.hourly[..cut].to_vec(),
                daily: full
                    .daily
                    .iter()
                    .filter(|d| d.close_time <= now)
                    .cloned()
                    .collect(),
                ..full.clone()
            };
            let rewound = SymbolContext {
                now,
                ..full.clone()
            };
            for side in [Side::Long, Side::Short] {
                assert_eq!(
                    eval(model, &truncated, side, FUT),
                    eval(model, &rewound, side, FUT)
                );
            }
        }
    }

    #[test]
    fn turkish_messages_are_utf8() {
        let s = eval(&RidgeArxV1, &steady(1.0), Side::Long, FUT).unwrap();
        assert!(s.reasons[0].message_tr.contains("yukarı"));
        let s = eval(&HoltDampedV1, &breakout(-1.0), Side::Short, FUT).unwrap();
        assert!(s.reasons[0].message_tr.contains("aşağı"));
    }
}
