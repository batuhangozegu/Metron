//! The scoring loop: after each market sync, score every watched pair for
//! spot longs and futures longs/shorts, apply the vetoes, and publish ideas
//! at or above [`PUBLICATION_THRESHOLD`].

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use super::store::{self, NewIdea};
use super::{
    AccountMarket, Backdrop, Candidate, CandidateSignal, Features, IDEA_LIFETIME_HOURS,
    PUBLICATION_THRESHOLD, Reason, Regime, Side, SymbolContext, TARGET_R, decimal_string,
};
use crate::market::Config;
use crate::market::classify::CoinClass;

/// Telemetry (order books, futures metrics) runs right after the candle sync;
/// give it time to finish so the scorer sees fresh liquidity data.
const TELEMETRY_GRACE: Duration = Duration::from_secs(90);

const BACKDROP_SYMBOL: &str = "BTCUSDT";

/// Runs forever: waits for the first completed sync cycle, then scores once
/// per later cycle. Never panics; failures are logged and the next cycle
/// tries again.
pub async fn run(config: Config, pool: PgPool, mut sync_cycles: watch::Receiver<u64>) {
    if sync_cycles.wait_for(|n| *n > 0).await.is_err() {
        return;
    }
    loop {
        tokio::time::sleep(TELEMETRY_GRACE).await;
        // A separate task so a bug inside a model cannot kill the loop.
        let task = tokio::spawn(cycle(config.symbols(), pool.clone()));
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => warn!(error = format!("{e:#}"), "idea scoring cycle failed"),
            Err(e) => warn!(error = %e, "idea scoring cycle aborted"),
        }
        if sync_cycles.changed().await.is_err() {
            return;
        }
    }
}

/// Per-market tallies for one run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MarketSummary {
    pub evaluated: u32,
    pub published: u32,
    pub refreshed: u32,
    pub below_threshold: u32,
    /// The model abstained (a suppressed regime or no setup).
    pub suppressed_by_regime: u32,
    pub vetoed: BTreeMap<String, u32>,
}

impl MarketSummary {
    pub fn to_json(&self) -> Value {
        json!({
            "evaluated": self.evaluated,
            "published": self.published,
            "refreshed": self.refreshed,
            "below_threshold": self.below_threshold,
            "suppressed_by_regime": self.suppressed_by_regime,
            "vetoed": self.vetoed,
        })
    }
}

fn opt_string(value: Option<Decimal>) -> Value {
    value.map_or(Value::Null, |v| Value::String(decimal_string(v)))
}

pub fn backdrop_json(backdrop: &Backdrop) -> Value {
    json!({
        "btc_close": opt_string(backdrop.btc_close),
        "btc_ema50": opt_string(backdrop.btc_ema50),
        "btc_ema50_falling": backdrop.btc_ema50_falling,
        "btc_atr_percentile": opt_string(backdrop.btc_atr_percentile),
        "spot_longs_halted": backdrop.spot_longs_halted,
    })
}

pub fn run_summary_json(
    spot: &MarketSummary,
    futures: &MarketSummary,
    backdrop: &Backdrop,
) -> Value {
    json!({
        "spot": spot.to_json(),
        "futures": futures.to_json(),
        "backdrop": backdrop_json(backdrop),
    })
}

/// Every [`Features`] field as a decimal string (null when None), plus the
/// regime, for `market.signal_ideas.features`.
pub fn features_json(features: &Features, regime: Regime) -> Value {
    let mut map = Map::new();
    let mut put = |name: &str, value: Value| {
        map.insert(name.to_owned(), value);
    };
    put("daily_bars", json!(features.daily_bars));
    put("hourly_bars", json!(features.hourly_bars));
    put(
        "last_hour_close_time",
        features
            .last_hour_close_time
            .map_or(Value::Null, |t| Value::String(t.to_rfc3339())),
    );
    let required = [
        ("close_1d", features.close_1d),
        ("open_1h", features.open_1h),
        ("high_1h", features.high_1h),
        ("low_1h", features.low_1h),
        ("close_1h", features.close_1h),
    ];
    for (name, value) in required {
        put(name, opt_string(Some(value)));
    }
    let optional = [
        ("ema20_1d", features.ema20_1d),
        ("ema50_1d", features.ema50_1d),
        ("ema200_1d", features.ema200_1d),
        ("slope_1d", features.slope_1d),
        ("atr_1d", features.atr_1d),
        ("atr_percentile", features.atr_percentile),
        ("yz_vol_1d", features.yz_vol_1d),
        ("yz_percentile", features.yz_percentile),
        ("adx_1d", features.adx_1d),
        ("di_plus_1d", features.di_plus_1d),
        ("di_minus_1d", features.di_minus_1d),
        ("er14_1d", features.er14_1d),
        ("return_7d", features.return_7d),
        ("natr_1d", features.natr_1d),
        ("prev_high_1h", features.prev_high_1h),
        ("prev_low_1h", features.prev_low_1h),
        ("close_24h_ago", features.close_24h_ago),
        ("ema21_1h", features.ema21_1h),
        ("ema21_1h_prev", features.ema21_1h_prev),
        ("ema50_1h", features.ema50_1h),
        ("atr_1h", features.atr_1h),
        ("rsi14_1h", features.rsi14_1h),
        ("macd_hist_1h", features.macd_hist_1h),
        ("macd_hist_1h_prev", features.macd_hist_1h_prev),
        ("adx_1h", features.adx_1h),
        ("er14_1h", features.er14_1h),
        ("donchian_high_20_1h", features.donchian_high_20_1h),
        ("donchian_low_20_1h", features.donchian_low_20_1h),
        ("bb_width_1h", features.bb_width_1h),
        ("bb_width_percentile_90d", features.bb_width_percentile_90d),
        ("body_ratio_1h", features.body_ratio_1h),
        ("rvol_1h", features.rvol_1h),
        ("rs_btc", features.rs_btc),
    ];
    for (name, value) in optional {
        put(name, opt_string(value));
    }
    put("regime", Value::String(regime.as_str().to_owned()));
    Value::Object(map)
}

pub fn reasons_json(reasons: &[Reason]) -> Value {
    Value::Array(
        reasons
            .iter()
            .map(|r| {
                json!({
                    "factor_id": r.factor_id,
                    "score": r.score,
                    "max_score": r.max_score,
                    "metrics": r.metrics,
                    "message_en": r.message_en,
                    "message_tr": r.message_tr,
                })
            })
            .collect(),
    )
}

/// The -1R stop and +2R target of an idea.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Barriers {
    /// The daily ATR rounded up to 8 decimals, as `risk::calculate` does.
    pub atr_rounded: Decimal,
    pub stop: Decimal,
    pub target: Decimal,
    /// |entry - stop| / entry.
    pub distance_fraction: Decimal,
}

/// Stop = entry -/+ ATR x class multiplier (the same rule the risk engine
/// suggests), target = entry +/- 2R. None for stablecoins and for any input
/// that does not give a positive stop on the right side of the entry. A stop
/// that needs more than 8 decimals is widened outward to 8, which is the
/// precision the risk engine accepts for a manual stop.
pub fn barriers(entry: Decimal, atr: Decimal, class: CoinClass, side: Side) -> Option<Barriers> {
    if entry <= Decimal::ZERO || atr <= Decimal::ZERO {
        return None;
    }
    let multiplier = crate::risk::class_rules(class).ok()?.atr_multiplier;
    let atr_rounded = atr.round_dp_with_strategy(8, RoundingStrategy::AwayFromZero);
    let atr_distance = atr_rounded.checked_mul(multiplier)?;
    let (raw_stop, strategy) = match side {
        Side::Long => (
            entry.checked_sub(atr_distance)?,
            RoundingStrategy::ToNegativeInfinity,
        ),
        Side::Short => (
            entry.checked_add(atr_distance)?,
            RoundingStrategy::ToPositiveInfinity,
        ),
    };
    let stop = raw_stop.round_dp_with_strategy(8, strategy);
    if stop <= Decimal::ZERO {
        return None;
    }
    let risk = entry.checked_sub(stop)?.abs();
    if risk.is_zero() {
        return None;
    }
    let reward = risk.checked_mul(TARGET_R)?;
    let target = match side {
        Side::Long => entry.checked_add(reward)?,
        Side::Short => entry.checked_sub(reward)?,
    };
    Some(Barriers {
        atr_rounded,
        stop,
        target,
        distance_fraction: risk.checked_div(entry)?,
    })
}

/// Builds the row for a candidate that cleared the threshold. `safe_max` is
/// `leverage::safe_max` in production; it is injected so this stays testable.
#[allow(clippy::too_many_arguments)]
pub fn build_idea(
    ctx: &SymbolContext,
    features: &Features,
    regime: Regime,
    market: AccountMarket,
    side: Side,
    signal: &CandidateSignal,
    now: DateTime<Utc>,
    safe_max: impl Fn(Decimal, Side, CoinClass, Option<u32>) -> u32,
) -> Option<NewIdea> {
    let entry = features.close_1h;
    let atr = features.atr_1d?;
    let b = barriers(entry, atr, ctx.coin_class, side)?;
    let max_safe_leverage = match market {
        AccountMarket::Spot => 1,
        AccountMarket::Futures => {
            let exchange_max = ctx.futures.as_ref().and_then(|f| f.max_leverage);
            safe_max(b.distance_fraction, side, ctx.coin_class, exchange_max)
        }
    };
    let book = match market {
        AccountMarket::Spot => Some(&ctx.spot_book),
        AccountMarket::Futures => ctx.futures.as_ref().map(|f| &f.book),
    };
    Some(NewIdea {
        symbol: ctx.symbol.clone(),
        market: market.as_str().to_owned(),
        side: side.as_str().to_owned(),
        strategy_id: signal.strategy_id.to_owned(),
        raw_score: i32::try_from(signal.raw_score).ok()?,
        regime: regime.as_str().to_owned(),
        setup: signal.setup.to_owned(),
        coin_class: ctx.coin_class.as_str().to_owned(),
        reference_entry: entry,
        atr: b.atr_rounded,
        stop_price: b.stop,
        target_price: b.target,
        max_safe_leverage: i32::try_from(max_safe_leverage).ok()?,
        reasons: reasons_json(&signal.reasons),
        features: features_json(features, regime),
        published_at: now,
        expires_at: now + chrono::Duration::hours(IDEA_LIFETIME_HOURS),
        // Set by `publish` from the live calibration (phase 3).
        calibrated_win_prob_low: None,
        entry_spread_bps: book.and_then(|b| b.spread_bps),
        entry_slippage_bps: book.and_then(|b| b.slippage_10k_bps),
    })
}

async fn cycle(symbols: Vec<String>, pool: PgPool) -> anyhow::Result<()> {
    let now = Utc::now();
    let backdrop = match store::load_context(&pool, BACKDROP_SYMBOL, now).await {
        Ok(Some(btc)) => super::features::backdrop(&btc),
        Ok(None) => {
            warn!("BTCUSDT has no market row; scoring without a BTC backdrop");
            Backdrop::default()
        }
        Err(e) => {
            warn!(
                error = format!("{e:#}"),
                "BTC context failed; scoring without a BTC backdrop"
            );
            Backdrop::default()
        }
    };
    let models = super::scorer::registry();
    let mut spot = MarketSummary::default();
    let mut futures = MarketSummary::default();

    for symbol in &symbols {
        let ctx = match store::load_context(&pool, symbol, now).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => {
                debug!(symbol, "no market row yet; skipped");
                continue;
            }
            Err(e) => {
                warn!(symbol, error = format!("{e:#}"), "context load failed");
                continue;
            }
        };
        let Some(features) = super::features::compute(&ctx, &backdrop) else {
            debug!(symbol, "no candles yet; skipped");
            continue;
        };
        let regime = super::regime::classify(&features);
        let combos: [(AccountMarket, Side); 3] = [
            (AccountMarket::Spot, Side::Long),
            (AccountMarket::Futures, Side::Long),
            (AccountMarket::Futures, Side::Short),
        ];
        for (market, side) in combos {
            if market == AccountMarket::Futures && ctx.futures.is_none() {
                continue;
            }
            let summary = match market {
                AccountMarket::Spot => &mut spot,
                AccountMarket::Futures => &mut futures,
            };
            let candidate = Candidate {
                ctx: &ctx,
                features: &features,
                backdrop: &backdrop,
                regime,
                market,
                side,
            };
            let vetoes = super::vetoes::evaluate(&candidate, &[]);
            for model in &models {
                summary.evaluated += 1;
                if !vetoes.is_empty() {
                    for veto in &vetoes {
                        *summary.vetoed.entry(veto.gate.to_owned()).or_insert(0) += 1;
                    }
                    continue;
                }
                let Some(signal) = model.evaluate(&candidate) else {
                    summary.suppressed_by_regime += 1;
                    continue;
                };
                if signal.raw_score < PUBLICATION_THRESHOLD {
                    summary.below_threshold += 1;
                    continue;
                }
                match publish(&pool, &ctx, &features, regime, market, side, &signal, now).await {
                    Ok(Outcome::Published) => summary.published += 1,
                    Ok(Outcome::Refreshed) => summary.refreshed += 1,
                    Ok(Outcome::NoBarriers) => {
                        warn!(
                            symbol,
                            market = market.as_str(),
                            "no valid stop; idea skipped"
                        );
                    }
                    Err(e) => {
                        warn!(symbol, error = format!("{e:#}"), "idea store failed");
                    }
                }
            }
        }
    }

    let summary = run_summary_json(&spot, &futures, &backdrop);
    store::insert_run(
        &pool,
        now,
        backdrop.spot_longs_halted,
        backdrop.btc_atr_percentile,
        &summary,
    )
    .await?;
    info!(
        spot_published = spot.published,
        spot_refreshed = spot.refreshed,
        futures_published = futures.published,
        futures_refreshed = futures.refreshed,
        "idea scoring cycle done"
    );
    Ok(())
}

enum Outcome {
    Published,
    Refreshed,
    NoBarriers,
}

#[allow(clippy::too_many_arguments)]
async fn publish(
    pool: &PgPool,
    ctx: &SymbolContext,
    features: &Features,
    regime: Regime,
    market: AccountMarket,
    side: Side,
    signal: &CandidateSignal,
    now: DateTime<Utc>,
) -> anyhow::Result<Outcome> {
    let score = i32::try_from(signal.raw_score)?;
    if let Some(id) = store::active_idea_id(
        pool,
        &ctx.symbol,
        market.as_str(),
        side.as_str(),
        signal.strategy_id,
        now,
    )
    .await?
    {
        store::refresh_idea(pool, &id, now, score).await?;
        return Ok(Outcome::Refreshed);
    }
    let Some(mut idea) = build_idea(
        ctx,
        features,
        regime,
        market,
        side,
        signal,
        now,
        super::leverage::safe_max,
    ) else {
        return Ok(Outcome::NoBarriers);
    };
    idea.calibrated_win_prob_low = match super::calibration::calibrated_low(
        pool,
        signal.strategy_id,
        market.as_str(),
        signal.raw_score,
    )
    .await
    {
        Ok(low) => low,
        Err(e) => {
            warn!(
                symbol = ctx.symbol,
                error = %e,
                "calibrated win probability unavailable"
            );
            None
        }
    };
    store::insert_idea(pool, &idea).await?;
    Ok(Outcome::Published)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    #[test]
    fn core_long_barriers() {
        // ATR 2000 x 1.5 = 3000: stop 97000, risk 3000, target +6000.
        let b = barriers(dec!(100000), dec!(2000), CoinClass::Core, Side::Long).unwrap();
        assert_eq!(b.stop, dec!(97000));
        assert_eq!(b.target, dec!(106000));
        assert_eq!(b.distance_fraction, dec!(0.03));
        assert_eq!(b.atr_rounded, dec!(2000));
    }

    #[test]
    fn core_short_barriers() {
        let b = barriers(dec!(100000), dec!(2000), CoinClass::Core, Side::Short).unwrap();
        assert_eq!(b.stop, dec!(103000));
        assert_eq!(b.target, dec!(94000));
        assert_eq!(b.distance_fraction, dec!(0.03));
    }

    #[test]
    fn large_uses_the_same_multiplier_as_core() {
        let b = barriers(dec!(200), dec!(4), CoinClass::Large, Side::Long).unwrap();
        assert_eq!(b.stop, dec!(194));
        assert_eq!(b.target, dec!(212));
        assert_eq!(b.distance_fraction, dec!(0.03));
    }

    #[test]
    fn small_uses_a_two_atr_stop() {
        let long = barriers(dec!(10), dec!(0.5), CoinClass::Small, Side::Long).unwrap();
        assert_eq!(long.stop, dec!(9));
        assert_eq!(long.target, dec!(12));
        assert_eq!(long.distance_fraction, dec!(0.1));
        let short = barriers(dec!(10), dec!(0.5), CoinClass::Small, Side::Short).unwrap();
        assert_eq!(short.stop, dec!(11));
        assert_eq!(short.target, dec!(8));
    }

    #[test]
    fn atr_is_rounded_up_to_eight_decimals() {
        let b = barriers(dec!(1), dec!(0.000000011), CoinClass::Small, Side::Long).unwrap();
        // 0.000000011 -> 0.00000002 (away from zero), x 2 = 0.00000004.
        assert_eq!(b.atr_rounded, dec!(0.00000002));
        assert_eq!(b.stop, dec!(0.99999996));
    }

    #[test]
    fn stop_below_zero_or_stablecoin_is_none() {
        // ATR 100 x 1.5 = 150 > entry 100.
        assert_eq!(
            barriers(dec!(100), dec!(100), CoinClass::Core, Side::Long),
            None
        );
        // The same ATR is fine for a short.
        assert!(barriers(dec!(100), dec!(100), CoinClass::Core, Side::Short).is_some());
        assert_eq!(
            barriers(dec!(1), dec!(0.001), CoinClass::Stable, Side::Long),
            None
        );
        assert_eq!(
            barriers(dec!(1), Decimal::ZERO, CoinClass::Core, Side::Long),
            None
        );
        assert_eq!(
            barriers(Decimal::ZERO, dec!(1), CoinClass::Core, Side::Long),
            None
        );
    }

    #[test]
    fn nine_decimal_stops_widen_outward() {
        // ATR 0.00000001 x 1.5 = 0.000000015.
        let long = barriers(dec!(1), dec!(0.00000001), CoinClass::Core, Side::Long).unwrap();
        assert_eq!(long.stop, dec!(0.99999998));
        let short = barriers(dec!(1), dec!(0.00000001), CoinClass::Core, Side::Short).unwrap();
        assert_eq!(short.stop, dec!(1.00000002));
    }

    #[test]
    fn summary_json_shape() {
        let mut spot = MarketSummary {
            evaluated: 5,
            published: 1,
            refreshed: 2,
            below_threshold: 1,
            suppressed_by_regime: 1,
            vetoed: BTreeMap::new(),
        };
        spot.vetoed.insert("liquidity".into(), 3);
        let futures = MarketSummary::default();
        let backdrop = Backdrop {
            btc_close: Some(dec!(100000.50)),
            btc_ema50: Some(dec!(101000)),
            btc_ema50_falling: true,
            btc_atr_percentile: Some(dec!(93.5)),
            spot_longs_halted: true,
            ..Backdrop::default()
        };
        let json = run_summary_json(&spot, &futures, &backdrop);
        assert_eq!(json["spot"]["evaluated"], 5);
        assert_eq!(json["spot"]["refreshed"], 2);
        assert_eq!(json["spot"]["vetoed"]["liquidity"], 3);
        assert_eq!(json["futures"]["vetoed"], json!({}));
        assert_eq!(json["backdrop"]["btc_close"], "100000.5");
        assert_eq!(json["backdrop"]["btc_ema50"], "101000");
        assert_eq!(json["backdrop"]["btc_ema50_falling"], true);
        assert_eq!(json["backdrop"]["btc_atr_percentile"], "93.5");
        assert_eq!(json["backdrop"]["spot_longs_halted"], true);
        let empty = backdrop_json(&Backdrop::default());
        assert_eq!(empty["btc_close"], Value::Null);
    }

    #[test]
    fn features_json_has_every_field() {
        let features = Features {
            daily_bars: 300,
            hourly_bars: 2000,
            close_1d: dec!(100),
            close_1h: dec!(101.50),
            atr_1d: Some(dec!(3)),
            ..Features::default()
        };
        let json = features_json(&features, Regime::HealthyTrend);
        let object = json.as_object().unwrap();
        // 2 counts + close time + 5 required + 33 optional + regime.
        assert_eq!(object.len(), 2 + 1 + 5 + 33 + 1);
        assert_eq!(json["daily_bars"], 300);
        assert_eq!(json["close_1h"], "101.5");
        assert_eq!(json["atr_1d"], "3");
        assert_eq!(json["ema200_1d"], Value::Null);
        assert_eq!(json["last_hour_close_time"], Value::Null);
        assert_eq!(json["regime"], "healthy_trend");
    }

    #[test]
    fn reasons_json_carries_both_languages() {
        let reason = Reason {
            factor_id: "mtf_trend",
            score: 30,
            max_score: 35,
            metrics: BTreeMap::from([("adx".to_owned(), "28".to_owned())]),
            message_en: "Trend is up.".into(),
            message_tr: "Trend yukarı.".into(),
        };
        let json = reasons_json(&[reason]);
        assert_eq!(json[0]["factor_id"], "mtf_trend");
        assert_eq!(json[0]["score"], 30);
        assert_eq!(json[0]["max_score"], 35);
        assert_eq!(json[0]["metrics"]["adx"], "28");
        assert_eq!(json[0]["message_tr"], "Trend yukarı.");
    }

    fn context(class: CoinClass) -> SymbolContext {
        SymbolContext {
            symbol: "ETHUSDT".into(),
            coin_class: class,
            now: Utc::now(),
            daily: Vec::new(),
            hourly: Vec::new(),
            listing_complete: true,
            atr_1d: None,
            atr_1d_percentile: None,
            spot_book: Default::default(),
            futures: Some(super::super::FuturesSnapshot {
                futures_symbol: "ETHUSDT".into(),
                mark_price: None,
                funding_rate: None,
                open_interest_usdt: None,
                open_interest_usdt_24h_ago: None,
                max_leverage: Some(20),
                book: Default::default(),
                updated_at: Utc::now(),
            }),
        }
    }

    fn signal() -> CandidateSignal {
        CandidateSignal {
            strategy_id: "mtf_structural_v1",
            raw_score: 72,
            setup: "pullback",
            reasons: Vec::new(),
        }
    }

    fn features() -> Features {
        Features {
            close_1d: dec!(100),
            close_1h: dec!(100),
            atr_1d: Some(dec!(2)),
            ..Features::default()
        }
    }

    #[test]
    fn spot_idea_has_leverage_one_and_a_48h_expiry() {
        let now = Utc::now();
        let idea = build_idea(
            &context(CoinClass::Core),
            &features(),
            Regime::HealthyTrend,
            AccountMarket::Spot,
            Side::Long,
            &signal(),
            now,
            |_, _, _, _| unreachable!("spot never asks for futures leverage"),
        )
        .unwrap();
        assert_eq!(idea.max_safe_leverage, 1);
        assert_eq!(idea.market, "spot");
        assert_eq!(idea.stop_price, dec!(97));
        assert_eq!(idea.target_price, dec!(106));
        assert_eq!(idea.reference_entry, dec!(100));
        assert_eq!(
            idea.expires_at - idea.published_at,
            chrono::Duration::hours(48)
        );
        assert_eq!(idea.regime, "healthy_trend");
        assert_eq!(idea.raw_score, 72);
    }

    #[test]
    fn futures_idea_asks_for_safe_leverage_with_the_stop_distance() {
        let idea = build_idea(
            &context(CoinClass::Core),
            &features(),
            Regime::HealthyTrend,
            AccountMarket::Futures,
            Side::Short,
            &signal(),
            Utc::now(),
            |distance, side, class, exchange_max| {
                assert_eq!(distance, dec!(0.03));
                assert_eq!(side, Side::Short);
                assert_eq!(class, CoinClass::Core);
                assert_eq!(exchange_max, Some(20));
                7
            },
        )
        .unwrap();
        assert_eq!(idea.max_safe_leverage, 7);
        assert_eq!(idea.stop_price, dec!(103));
        assert_eq!(idea.target_price, dec!(94));
    }

    #[test]
    fn missing_atr_or_stablecoin_publishes_nothing() {
        let mut no_atr = features();
        no_atr.atr_1d = None;
        let build = |ctx: &SymbolContext, f: &Features| {
            build_idea(
                ctx,
                f,
                Regime::HealthyTrend,
                AccountMarket::Spot,
                Side::Long,
                &signal(),
                Utc::now(),
                |_, _, _, _| 1,
            )
        };
        assert!(build(&context(CoinClass::Core), &no_atr).is_none());
        assert!(build(&context(CoinClass::Stable), &features()).is_none());
    }
}
