//! Triple-Barrier resolution of published ideas (docs/INTELLIGENCE.md 6.1).
//!
//! After each market sync, every `active` idea is walked over the closed
//! hourly candles since its publication: the first candle touching the stop
//! (`-1R`) or the target (`+2R`) resolves it; a candle touching both is a
//! stop (pessimistic tie-break); reaching `expires_at` first is `expired` at
//! that candle's close. Only the outcome columns are written, and only while
//! the row is still `active`.
//!
//! [`walk`] and [`net_r`] are pure so the backtester resolves simulated
//! trades with exactly the same rules.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;
use tokio::sync::watch;
use tracing::{info, warn};

use super::{AccountMarket, Side};
use crate::market::store as market_store;
use crate::market::{Candle, Config, Interval, funding, futures};

/// Round-trip taker fees in bps (section 6.1).
pub const SPOT_ROUND_TRIP_FEE_BPS: Decimal = Decimal::from_parts(20, 0, 0, false, 0);
pub const FUTURES_ROUND_TRIP_FEE_BPS: Decimal = Decimal::from_parts(10, 0, 0, false, 0);

/// How an idea ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    HitTarget,
    HitStop,
    Expired,
}

impl Outcome {
    /// The `market.signal_ideas.status` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HitTarget => "hit_target",
            Self::HitStop => "hit_stop",
            Self::Expired => "expired",
        }
    }
}

/// The three barriers of one idea or simulated trade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Barrier {
    pub side: Side,
    pub entry: Decimal,
    pub stop: Decimal,
    pub target: Decimal,
    pub published_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Where and how the price path resolved the barriers, before costs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resolution {
    pub outcome: Outcome,
    /// Stop or target price for barrier hits; the expiring candle's close.
    pub exit_price: Decimal,
    /// close_time of the resolving candle.
    pub exit_time: DateTime<Utc>,
    /// (exit - entry) / |entry - stop| in the trade direction.
    pub gross_r: Decimal,
    /// Maximum favorable / adverse excursion in R over the candles walked,
    /// both >= 0.
    pub mfe_r: Decimal,
    pub mae_r: Decimal,
}

/// The costs a trade faced.
#[derive(Debug, Clone, PartialEq)]
pub struct CostInputs {
    pub market: AccountMarket,
    /// Observed at publication; None falls back to a conservative default.
    pub spread_bps: Option<Decimal>,
    pub slippage_bps: Option<Decimal>,
    /// Futures only: settled funding rates with funding_time in
    /// (published_at, exit_time]. Empty for spot.
    pub funding_rates: Vec<Decimal>,
}

/// Net-of-cost R and its breakdown; every cost is a positive R amount
/// subtracted from gross, except funding, which is signed (a short earns
/// positive funding).
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct NetR {
    pub net_r: Decimal,
    pub gross_r: Decimal,
    pub fee_r: Decimal,
    pub spread_r: Decimal,
    pub slippage_r: Decimal,
    /// Funding paid in R (negative when the position received funding).
    pub funding_r: Decimal,
}

/// Used when an idea has no observed spread (phase-2 rows): conservative.
pub const DEFAULT_SPREAD_BPS: Decimal = Decimal::TEN;
/// Used when an idea has no observed slippage (phase-2 rows): conservative.
pub const DEFAULT_SLIPPAGE_BPS: Decimal = Decimal::TEN;

const BPS: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);
const R_DP: u32 = 6;

fn r6(value: Decimal) -> Decimal {
    value.round_dp(R_DP)
}

fn sign(side: Side) -> Decimal {
    match side {
        Side::Long => Decimal::ONE,
        Side::Short => Decimal::NEGATIVE_ONE,
    }
}

/// Walks closed hourly candles (oldest first, starting with the first candle
/// that opens at or after `published_at`) against the barriers. None while
/// unresolved: no barrier touched and no candle closing at or after
/// `expires_at` yet.
pub fn walk(barrier: &Barrier, candles: &[Candle]) -> Option<Resolution> {
    let risk = (barrier.entry - barrier.stop).abs();
    if risk.is_zero() {
        return None;
    }
    let dir = sign(barrier.side);
    let long = barrier.side == Side::Long;
    let mut mfe = Decimal::ZERO;
    let mut mae = Decimal::ZERO;
    for c in candles
        .iter()
        .filter(|c| c.open_time >= barrier.published_at && c.open_time < barrier.expires_at)
    {
        let (favorable, adverse) = if long {
            (c.high, c.low)
        } else {
            (c.low, c.high)
        };
        mfe = mfe.max(dir * (favorable - barrier.entry) / risk);
        mae = mae.max(dir * (barrier.entry - adverse) / risk);

        let (stop_hit, target_hit) = if long {
            (c.low <= barrier.stop, c.high >= barrier.target)
        } else {
            (c.high >= barrier.stop, c.low <= barrier.target)
        };
        let resolved = if stop_hit {
            // A gap through the stop fills at the open, never better.
            let exit = if long {
                barrier.stop.min(c.open)
            } else {
                barrier.stop.max(c.open)
            };
            Some((Outcome::HitStop, exit))
        } else if target_hit {
            Some((Outcome::HitTarget, barrier.target))
        } else if c.close_time + chrono::Duration::milliseconds(1) >= barrier.expires_at {
            // Binance closes a candle 1 ms before the next one opens, so an
            // hour-aligned `expires_at` is reached by the candle ending there.
            Some((Outcome::Expired, c.close))
        } else {
            None
        };
        if let Some((outcome, exit_price)) = resolved {
            return Some(Resolution {
                outcome,
                exit_price,
                exit_time: c.close_time,
                gross_r: r6(dir * (exit_price - barrier.entry) / risk),
                mfe_r: r6(mfe),
                mae_r: r6(mae),
            });
        }
    }
    None
}

/// Deducts round-trip fees, spread, slippage and funding from the gross R.
pub fn net_r(barrier: &Barrier, resolution: &Resolution, costs: &CostInputs) -> NetR {
    let risk = (barrier.entry - barrier.stop).abs();
    let gross_r = resolution.gross_r;
    if risk.is_zero() {
        return NetR {
            net_r: gross_r,
            gross_r,
            ..NetR::default()
        };
    }
    let to_r = |bps: Decimal| r6(bps / BPS * barrier.entry / risk);
    let fee_bps = match costs.market {
        AccountMarket::Spot => SPOT_ROUND_TRIP_FEE_BPS,
        AccountMarket::Futures => FUTURES_ROUND_TRIP_FEE_BPS,
    };
    let spread_bps = costs.spread_bps.unwrap_or(DEFAULT_SPREAD_BPS);
    let slippage_bps = costs.slippage_bps.unwrap_or(DEFAULT_SLIPPAGE_BPS);
    let fee_r = to_r(fee_bps);
    let spread_r = to_r(spread_bps);
    // Slippage is paid on entry and again on exit.
    let slippage_r = to_r(slippage_bps * Decimal::TWO);
    let funding_r = match costs.market {
        AccountMarket::Spot => Decimal::ZERO,
        AccountMarket::Futures => {
            let total: Decimal = costs.funding_rates.iter().copied().sum();
            r6(sign(barrier.side) * total * barrier.entry / risk)
        }
    };
    NetR {
        net_r: gross_r - fee_r - spread_r - slippage_r - funding_r,
        gross_r,
        fee_r,
        spread_r,
        slippage_r,
        funding_r,
    }
}

/// Runs forever: after each completed sync cycle, resolves active ideas and
/// tops up funding history. Never panics; failures are logged.
pub async fn run(config: Config, pool: PgPool, mut sync_cycles: watch::Receiver<u64>) {
    if sync_cycles.wait_for(|n| *n > 0).await.is_err() {
        return;
    }
    let client = match futures::Client::new(&config.futures_rest_url) {
        Ok(c) => Some(c),
        Err(e) => {
            warn!(error = %e, "futures client could not be built; funding history disabled");
            None
        }
    };
    loop {
        // A separate task so a bug cannot kill the loop.
        let task = tokio::spawn(cycle(config.symbols(), client.clone(), pool.clone()));
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => warn!(error = format!("{e:#}"), "idea resolution cycle failed"),
            Err(e) => warn!(error = %e, "idea resolution cycle aborted"),
        }
        if sync_cycles.changed().await.is_err() {
            return;
        }
    }
}

async fn cycle(
    symbols: Vec<String>,
    client: Option<futures::Client>,
    pool: PgPool,
) -> anyhow::Result<()> {
    if let Some(client) = &client {
        match funding::sync(client, &pool, &symbols).await {
            Ok(0) => {}
            Ok(rows) => info!(rows, "funding history topped up"),
            Err(e) => warn!(error = format!("{e:#}"), "funding history top-up failed"),
        }
    }
    let ideas = load_active(&pool).await?;
    let mut summary = Summary {
        active: ideas.len(),
        ..Summary::default()
    };
    for idea in &ideas {
        match resolve_one(&pool, idea).await {
            Ok(Some(Outcome::HitTarget)) => summary.hit_target += 1,
            Ok(Some(Outcome::HitStop)) => summary.hit_stop += 1,
            Ok(Some(Outcome::Expired)) => summary.expired += 1,
            Ok(None) => {}
            Err(e) => {
                summary.failed += 1;
                warn!(
                    id = idea.id,
                    symbol = idea.symbol,
                    error = format!("{e:#}"),
                    "idea resolution failed"
                );
            }
        }
    }
    info!(
        active = summary.active,
        hit_target = summary.hit_target,
        hit_stop = summary.hit_stop,
        expired = summary.expired,
        failed = summary.failed,
        "idea resolution cycle done"
    );
    Ok(())
}

#[derive(Debug, Default)]
struct Summary {
    active: usize,
    hit_target: usize,
    hit_stop: usize,
    expired: usize,
    failed: usize,
}

#[derive(sqlx::FromRow)]
struct ActiveIdea {
    id: String,
    symbol: String,
    market: String,
    side: String,
    reference_entry: Decimal,
    stop_price: Decimal,
    target_price: Decimal,
    published_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    entry_spread_bps: Option<Decimal>,
    entry_slippage_bps: Option<Decimal>,
}

async fn load_active(pool: &PgPool) -> sqlx::Result<Vec<ActiveIdea>> {
    sqlx::query_as(
        "SELECT id::text AS id, symbol, market, side, reference_entry, stop_price, target_price,
                published_at, expires_at, entry_spread_bps, entry_slippage_bps
         FROM market.signal_ideas WHERE status = 'active' ORDER BY published_at",
    )
    .fetch_all(pool)
    .await
}

async fn resolve_one(pool: &PgPool, idea: &ActiveIdea) -> anyhow::Result<Option<Outcome>> {
    let side = match idea.side.as_str() {
        "long" => Side::Long,
        "short" => Side::Short,
        other => anyhow::bail!("unknown side {other:?}"),
    };
    let market = match idea.market.as_str() {
        "spot" => AccountMarket::Spot,
        "futures" => AccountMarket::Futures,
        other => anyhow::bail!("unknown market {other:?}"),
    };
    let barrier = Barrier {
        side,
        entry: idea.reference_entry,
        stop: idea.stop_price,
        target: idea.target_price,
        published_at: idea.published_at,
        expires_at: idea.expires_at,
    };
    let candles =
        market_store::load_candles_since(pool, &idea.symbol, Interval::Hour, idea.published_at)
            .await?;
    let Some(resolution) = walk(&barrier, &candles) else {
        return Ok(None);
    };
    let funding_rates = match market {
        AccountMarket::Spot => Vec::new(),
        AccountMarket::Futures => match futures_symbol(pool, &idea.symbol).await? {
            Some(fs) => {
                funding::rates_between(pool, &fs, idea.published_at, resolution.exit_time).await?
            }
            None => Vec::new(),
        },
    };
    let costs = CostInputs {
        market,
        spread_bps: idea.entry_spread_bps,
        slippage_bps: idea.entry_slippage_bps,
        funding_rates,
    };
    let net = net_r(&barrier, &resolution, &costs);
    let breakdown = serde_json::json!({
        "gross_r": net.gross_r.to_string(),
        "fee_r": net.fee_r.to_string(),
        "spread_r": net.spread_r.to_string(),
        "slippage_r": net.slippage_r.to_string(),
        "funding_r": net.funding_r.to_string(),
    });
    let updated = sqlx::query(
        "UPDATE market.signal_ideas
         SET status = $2, resolved_at = $3, exit_price = $4, net_r = $5, mfe_r = $6,
             mae_r = $7, costs = $8::jsonb
         WHERE id = $1::uuid AND status = 'active'",
    )
    .bind(&idea.id)
    .bind(resolution.outcome.as_str())
    .bind(resolution.exit_time)
    .bind(resolution.exit_price)
    .bind(net.net_r)
    .bind(resolution.mfe_r)
    .bind(resolution.mae_r)
    .bind(breakdown.to_string())
    .execute(pool)
    .await?
    .rows_affected();
    Ok((updated > 0).then_some(resolution.outcome))
}

async fn futures_symbol(pool: &PgPool, symbol: &str) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT futures_symbol FROM market.futures_metrics WHERE symbol = $1")
        .bind(symbol)
        .fetch_optional(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rust_decimal::dec;

    fn t(h: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap() + chrono::Duration::hours(h)
    }

    /// Hourly candle opening at hour `h`.
    fn c(h: i64, open: Decimal, high: Decimal, low: Decimal, close: Decimal) -> Candle {
        Candle {
            open_time: t(h),
            close_time: t(h + 1) - chrono::Duration::milliseconds(1),
            open,
            high,
            low,
            close,
            volume: Decimal::ONE,
            quote_volume: Decimal::ONE,
            trades: 1,
        }
    }

    /// Long: entry 100, stop 90 (risk 10), target 120.
    fn long() -> Barrier {
        Barrier {
            side: Side::Long,
            entry: dec!(100),
            stop: dec!(90),
            target: dec!(120),
            published_at: t(0),
            expires_at: t(48),
        }
    }

    /// Short: entry 100, stop 110 (risk 10), target 80.
    fn short() -> Barrier {
        Barrier {
            side: Side::Short,
            entry: dec!(100),
            stop: dec!(110),
            target: dec!(80),
            published_at: t(0),
            expires_at: t(48),
        }
    }

    #[test]
    fn long_target_hit_with_excursions() {
        let candles = [
            c(0, dec!(100), dec!(105), dec!(95), dec!(102)),
            c(1, dec!(102), dec!(121), dec!(101), dec!(120)),
        ];
        let r = walk(&long(), &candles).unwrap();
        assert_eq!(r.outcome, Outcome::HitTarget);
        assert_eq!(r.exit_price, dec!(120));
        assert_eq!(r.exit_time, candles[1].close_time);
        assert_eq!(r.gross_r, dec!(2));
        assert_eq!(r.mfe_r, dec!(2.1));
        assert_eq!(r.mae_r, dec!(0.5));
    }

    #[test]
    fn long_stop_hit() {
        let candles = [
            c(0, dec!(100), dec!(104), dec!(98), dec!(99)),
            c(1, dec!(99), dec!(100), dec!(89), dec!(90)),
        ];
        let r = walk(&long(), &candles).unwrap();
        assert_eq!(r.outcome, Outcome::HitStop);
        assert_eq!(r.exit_price, dec!(90));
        assert_eq!(r.gross_r, dec!(-1));
        assert_eq!(r.mfe_r, dec!(0.4));
        assert_eq!(r.mae_r, dec!(1.1));
    }

    #[test]
    fn short_target_and_stop() {
        let win = [c(0, dec!(100), dec!(103), dec!(79), dec!(81))];
        let r = walk(&short(), &win).unwrap();
        assert_eq!(r.outcome, Outcome::HitTarget);
        assert_eq!(r.exit_price, dec!(80));
        assert_eq!(r.gross_r, dec!(2));
        assert_eq!(r.mfe_r, dec!(2.1));
        assert_eq!(r.mae_r, dec!(0.3));

        let loss = [c(0, dec!(100), dec!(110), dec!(98), dec!(105))];
        let r = walk(&short(), &loss).unwrap();
        assert_eq!(r.outcome, Outcome::HitStop);
        assert_eq!(r.exit_price, dec!(110));
        assert_eq!(r.gross_r, dec!(-1));
    }

    #[test]
    fn both_barriers_in_one_candle_is_a_stop() {
        let candles = [c(0, dec!(100), dec!(125), dec!(85), dec!(110))];
        let r = walk(&long(), &candles).unwrap();
        assert_eq!(r.outcome, Outcome::HitStop);
        let candles = [c(0, dec!(100), dec!(115), dec!(75), dec!(90))];
        let r = walk(&short(), &candles).unwrap();
        assert_eq!(r.outcome, Outcome::HitStop);
    }

    #[test]
    fn gap_through_the_stop_fills_at_the_open() {
        let candles = [c(0, dec!(85), dec!(88), dec!(80), dec!(82))];
        let r = walk(&long(), &candles).unwrap();
        assert_eq!(r.outcome, Outcome::HitStop);
        assert_eq!(r.exit_price, dec!(85));
        assert_eq!(r.gross_r, dec!(-1.5));
        assert_eq!(r.mae_r, dec!(2));

        let candles = [c(0, dec!(115), dec!(120), dec!(112), dec!(118))];
        let r = walk(&short(), &candles).unwrap();
        assert_eq!(r.exit_price, dec!(115));
        assert_eq!(r.gross_r, dec!(-1.5));
    }

    #[test]
    fn gap_through_the_target_fills_at_the_target() {
        let candles = [c(0, dec!(130), dec!(135), dec!(128), dec!(131))];
        let r = walk(&long(), &candles).unwrap();
        assert_eq!(r.outcome, Outcome::HitTarget);
        assert_eq!(r.exit_price, dec!(120));
        assert_eq!(r.gross_r, dec!(2));
    }

    #[test]
    fn expires_at_the_close_of_the_last_candle() {
        let mut candles: Vec<Candle> = (0..48)
            .map(|h| c(h, dec!(100), dec!(104), dec!(97), dec!(103)))
            .collect();
        candles[47].close = dec!(106);
        let r = walk(&long(), &candles).unwrap();
        assert_eq!(r.outcome, Outcome::Expired);
        assert_eq!(r.exit_price, dec!(106));
        assert_eq!(r.exit_time, candles[47].close_time);
        assert_eq!(r.gross_r, dec!(0.6));
        assert_eq!(r.mfe_r, dec!(0.4));
        assert_eq!(r.mae_r, dec!(0.3));
    }

    #[test]
    fn unresolved_is_none() {
        let candles: Vec<Candle> = (0..10)
            .map(|h| c(h, dec!(100), dec!(104), dec!(97), dec!(103)))
            .collect();
        assert_eq!(walk(&long(), &candles), None);
        assert_eq!(walk(&long(), &[]), None);
    }

    #[test]
    fn candles_outside_the_window_are_ignored() {
        let mut b = long();
        b.published_at = t(5);
        b.expires_at = t(53);
        let candles = [
            // Before publication: would have hit the stop.
            c(4, dec!(100), dec!(101), dec!(80), dec!(85)),
            c(5, dec!(100), dec!(101), dec!(99), dec!(100)),
            // At expires_at: opens too late to count.
            c(53, dec!(100), dec!(101), dec!(80), dec!(85)),
        ];
        assert_eq!(walk(&b, &candles), None);
    }

    fn resolution(gross: Decimal) -> Resolution {
        Resolution {
            outcome: Outcome::HitTarget,
            exit_price: dec!(120),
            exit_time: t(3),
            gross_r: gross,
            mfe_r: dec!(2),
            mae_r: dec!(0),
        }
    }

    fn costs(market: AccountMarket, funding: &[Decimal]) -> CostInputs {
        CostInputs {
            market,
            spread_bps: Some(dec!(4)),
            slippage_bps: Some(dec!(3)),
            funding_rates: funding.to_vec(),
        }
    }

    #[test]
    fn spot_net_r_charges_fee_spread_and_double_slippage() {
        // entry/risk = 10, so bps / 1000 R.
        let n = net_r(
            &long(),
            &resolution(dec!(2)),
            &costs(AccountMarket::Spot, &[]),
        );
        assert_eq!(n.fee_r, dec!(0.02));
        assert_eq!(n.spread_r, dec!(0.004));
        assert_eq!(n.slippage_r, dec!(0.006));
        assert_eq!(n.funding_r, dec!(0));
        assert_eq!(n.net_r, dec!(1.97));
    }

    #[test]
    fn futures_fee_is_lower_and_funding_is_charged_to_longs() {
        // 3 payments of 0.01% = 0.0003 * 10 = 0.003 R.
        let rates = [dec!(0.0001); 3];
        let n = net_r(
            &long(),
            &resolution(dec!(2)),
            &costs(AccountMarket::Futures, &rates),
        );
        assert_eq!(n.fee_r, dec!(0.01));
        assert_eq!(n.funding_r, dec!(0.003));
        assert_eq!(n.net_r, dec!(1.977));
    }

    #[test]
    fn shorts_earn_positive_funding() {
        let rates = [dec!(0.0001); 3];
        let n = net_r(
            &short(),
            &resolution(dec!(2)),
            &costs(AccountMarket::Futures, &rates),
        );
        assert_eq!(n.funding_r, dec!(-0.003));
        assert_eq!(n.net_r, dec!(1.983));
        // Negative rates reverse it.
        let n = net_r(
            &short(),
            &resolution(dec!(2)),
            &costs(AccountMarket::Futures, &[dec!(-0.0002)]),
        );
        assert_eq!(n.funding_r, dec!(0.002));
    }

    #[test]
    fn missing_liquidity_uses_conservative_defaults() {
        let inputs = CostInputs {
            market: AccountMarket::Spot,
            spread_bps: None,
            slippage_bps: None,
            funding_rates: vec![],
        };
        let n = net_r(&long(), &resolution(dec!(2)), &inputs);
        // 10 bps spread = 0.01 R; 2 x 10 bps slippage = 0.02 R.
        assert_eq!(n.spread_r, dec!(0.01));
        assert_eq!(n.slippage_r, dec!(0.02));
        assert_eq!(n.net_r, dec!(1.95));
    }

    #[test]
    fn spot_ignores_funding_rates() {
        let n = net_r(
            &long(),
            &resolution(dec!(2)),
            &costs(AccountMarket::Spot, &[dec!(0.01)]),
        );
        assert_eq!(n.funding_r, dec!(0));
    }
}
