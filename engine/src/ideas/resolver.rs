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

use super::{AccountMarket, Side};
use crate::market::{Candle, Config};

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

/// Walks closed hourly candles (oldest first, starting with the first candle
/// that opens at or after `published_at`) against the barriers. None while
/// unresolved: no barrier touched and no candle closing at or after
/// `expires_at` yet.
pub fn walk(barrier: &Barrier, candles: &[Candle]) -> Option<Resolution> {
    let _ = (barrier, candles);
    todo!("phase 3 lane A")
}

/// Deducts round-trip fees, spread, slippage and funding from the gross R.
pub fn net_r(barrier: &Barrier, resolution: &Resolution, costs: &CostInputs) -> NetR {
    let _ = (barrier, resolution, costs);
    todo!("phase 3 lane A")
}

/// Runs forever: after each completed sync cycle, resolves active ideas and
/// tops up funding history. Never panics; failures are logged.
pub async fn run(config: Config, pool: PgPool, sync_cycles: watch::Receiver<u64>) {
    let _ = (config, pool, sync_cycles);
}
