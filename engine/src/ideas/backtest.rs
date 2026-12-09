//! Purged and embargoed walk-forward backtester (docs/INTELLIGENCE.md 6.2).
//!
//! Replays every comparison model over stored candles with the live vetoes,
//! barriers, dedup and [`super::resolver`] rules, splits the timeline into
//! rolling folds (60d train, 48h purge, 24h embargo, 30d test) and stores a
//! [`Report`] in `market.backtest_runs`.

use sqlx::PgPool;
use tonic::Status;

use crate::market::Config;
use crate::pb;

/// Latest stored run, converted for `GetScorecard`; None before the first.
pub async fn latest_run(pool: &PgPool) -> sqlx::Result<Option<pb::BacktestRun>> {
    let _ = pool;
    todo!("phase 3 lane D")
}

/// `IdeasService/RunBacktest`: runs now, stores and returns the run.
pub async fn run_manual(
    config: &Config,
    pool: &PgPool,
    request: pb::RunBacktestRequest,
) -> Result<pb::BacktestRun, Status> {
    let _ = (config, pool, request);
    todo!("phase 3 lane D")
}

/// Runs forever: a backtest shortly after start-up when none ran in the last
/// day, then once a day. Never panics; failures are logged.
pub async fn run_scheduled(config: Config, pool: PgPool) {
    let _ = (config, pool);
}
