//! Honest outcome statistics and Wilson calibration (docs/INTELLIGENCE.md
//! 4.5 and 6), shared by the live scorecard and the backtester.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;
use tonic::Status;

use super::resolver::Outcome;
use crate::pb;

/// A score tier needs this many resolved ideas before it is "calibrated".
pub const MIN_CALIBRATION_SAMPLES: u32 = 30;

/// One resolved idea or simulated trade.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Trade {
    pub outcome: Outcome,
    pub net_r: Decimal,
    pub mfe_r: Decimal,
    pub mae_r: Decimal,
    pub raw_score: u32,
    pub coin_class: String,
    pub resolved_at: DateTime<Utc>,
}

/// See `pb::OutcomeStats` for the meaning of each field. A win is
/// net_r > 0. None where undefined.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Stats {
    pub resolved: u32,
    pub hit_target: u32,
    pub hit_stop: u32,
    pub expired: u32,
    pub wins: u32,
    pub hit_rate: Option<Decimal>,
    pub wilson_low: Option<Decimal>,
    pub expectancy_r: Option<Decimal>,
    pub profit_factor: Option<Decimal>,
    pub max_drawdown_r: Decimal,
    pub avg_mfe_r: Option<Decimal>,
    pub avg_mae_r: Option<Decimal>,
    pub total_r: Decimal,
}

/// "68-74", "75-82", "83-100"; None below the publication threshold.
pub fn score_tier(raw_score: u32) -> Option<&'static str> {
    let _ = raw_score;
    todo!("phase 3 lane B")
}

/// Wilson 95% lower bound (z = 1.96) of k wins out of n; None for n = 0.
pub fn wilson_lower(wins: u32, n: u32) -> Option<Decimal> {
    let _ = (wins, n);
    todo!("phase 3 lane B")
}

/// Statistics over trades; drawdown follows the slice order, so pass trades
/// sorted by `resolved_at`.
pub fn summarize(trades: &[Trade]) -> Stats {
    let _ = trades;
    todo!("phase 3 lane B")
}

/// Per-tier stats in tier order, with "unverified"/"calibrated".
pub fn tiers(trades: &[Trade]) -> Vec<pb::ScoreTierStats> {
    let _ = trades;
    todo!("phase 3 lane B")
}

pub fn stats_to_pb(stats: &Stats) -> pb::OutcomeStats {
    let _ = stats;
    todo!("phase 3 lane B")
}

/// The Wilson lower bound to store on a new idea: from the resolved live
/// ideas of the same strategy and market in the idea's score tier, once that
/// tier has [`MIN_CALIBRATION_SAMPLES`]; else None.
pub async fn calibrated_low(
    pool: &PgPool,
    strategy_id: &str,
    market: &str,
    raw_score: u32,
) -> sqlx::Result<Option<Decimal>> {
    let _ = (pool, strategy_id, market, raw_score);
    todo!("phase 3 lane B")
}

/// `IdeasService/GetScorecard`.
pub async fn scorecard(
    pool: &PgPool,
    request: pb::GetScorecardRequest,
) -> Result<pb::GetScorecardResponse, Status> {
    let _ = (pool, request);
    todo!("phase 3 lane B")
}
