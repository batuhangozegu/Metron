//! Funding-rate history: backfilled for a year per perpetual, then topped up
//! incrementally. Feeds the funding leg of net-of-cost R (live resolver and
//! backtests). Nothing is ever deleted.
//!
//! Funding rates are per contract (a fraction of notional), so the contract
//! multiplier of `1000PEPEUSDT`-style symbols does not apply here.

use std::time::Duration;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;
use tracing::warn;

use super::futures::{Client, FundingPoint};

/// First run reaches back this far.
const BACKFILL_DAYS: i64 = 365;
/// Binance's maximum rows per funding request.
const PAGE_LIMIT: usize = 1000;
/// Funding settles every 8 hours; a newer stored row means nothing to fetch.
const SETTLEMENT_HOURS: i64 = 8;
/// Courtesy pause between requests.
const PAUSE: Duration = Duration::from_millis(100);

/// `startTime` of the first request: just after the newest stored row, or a
/// year back on the first run.
pub fn start_ms(newest: Option<DateTime<Utc>>, now: DateTime<Utc>) -> i64 {
    match newest {
        Some(t) => t.timestamp_millis() + 1,
        None => (now - chrono::Duration::days(BACKFILL_DAYS)).timestamp_millis(),
    }
}

/// Whether a request can return anything new: a settlement has passed since
/// the newest stored row.
pub fn needs_fetch(newest: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    match newest {
        Some(t) => now - t >= chrono::Duration::hours(SETTLEMENT_HOURS),
        None => true,
    }
}

/// Brings funding history up to date for every watched pair that has a
/// perpetual. A failing symbol is logged and skipped. Returns the number of
/// rows fetched.
pub async fn sync(
    client: &Client,
    pool: &PgPool,
    spot_symbols: &[String],
) -> anyhow::Result<usize> {
    let futures_symbols = futures_symbols(pool, spot_symbols).await?;
    let mut fetched = 0;
    for symbol in &futures_symbols {
        match sync_one(client, pool, symbol).await {
            Ok(n) => fetched += n,
            Err(e) => warn!(
                symbol,
                error = format!("{e:#}"),
                "funding history sync failed"
            ),
        }
    }
    Ok(fetched)
}

async fn sync_one(client: &Client, pool: &PgPool, symbol: &str) -> anyhow::Result<usize> {
    let now = Utc::now();
    let newest = newest_funding_time(pool, symbol).await?;
    if !needs_fetch(newest, now) {
        return Ok(0);
    }
    let mut start = start_ms(newest, now);
    let mut total = 0;
    loop {
        let page = client.funding_rates(symbol, start).await?;
        let Some(last) = page.last().map(|p| p.at) else {
            return Ok(total);
        };
        upsert(pool, symbol, &page).await?;
        total += page.len();
        if page.len() < PAGE_LIMIT {
            return Ok(total);
        }
        start = last.timestamp_millis() + 1;
        tokio::time::sleep(PAUSE).await;
    }
}

/// Perpetual symbols of the watched spot pairs, from `market.futures_metrics`.
pub async fn futures_symbols(pool: &PgPool, spot_symbols: &[String]) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT futures_symbol FROM market.futures_metrics
         WHERE symbol = ANY($1) ORDER BY symbol",
    )
    .bind(spot_symbols)
    .fetch_all(pool)
    .await
}

async fn newest_funding_time(pool: &PgPool, symbol: &str) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "SELECT max(funding_time) FROM market.funding_rates WHERE futures_symbol = $1",
    )
    .bind(symbol)
    .fetch_one(pool)
    .await
}

async fn upsert(pool: &PgPool, symbol: &str, points: &[FundingPoint]) -> sqlx::Result<()> {
    let times: Vec<DateTime<Utc>> = points.iter().map(|p| p.at).collect();
    let rates: Vec<Decimal> = points.iter().map(|p| p.rate).collect();
    sqlx::query(
        "INSERT INTO market.funding_rates (futures_symbol, funding_time, funding_rate)
         SELECT $1, * FROM UNNEST($2::timestamptz[], $3::numeric[])
         ON CONFLICT (futures_symbol, funding_time) DO NOTHING",
    )
    .bind(symbol)
    .bind(times)
    .bind(rates)
    .execute(pool)
    .await?;
    Ok(())
}

/// Settled funding rates with funding_time in (`after`, `until`], oldest first.
pub async fn rates_between(
    pool: &PgPool,
    futures_symbol: &str,
    after: DateTime<Utc>,
    until: DateTime<Utc>,
) -> sqlx::Result<Vec<Decimal>> {
    sqlx::query_scalar(
        "SELECT funding_rate FROM market.funding_rates
         WHERE futures_symbol = $1 AND funding_time > $2 AND funding_time <= $3
         ORDER BY funding_time",
    )
    .bind(futures_symbol)
    .bind(after)
    .bind(until)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(h: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap() + chrono::Duration::hours(h)
    }

    #[test]
    fn first_run_reaches_back_a_year() {
        let now = t(0);
        assert_eq!(
            start_ms(None, now),
            now.timestamp_millis() - 365 * 86_400_000
        );
    }

    #[test]
    fn incremental_start_is_after_the_newest_row() {
        assert_eq!(start_ms(Some(t(-8)), t(0)), t(-8).timestamp_millis() + 1);
    }

    #[test]
    fn fetches_only_after_a_settlement_passed() {
        assert!(needs_fetch(None, t(0)));
        assert!(!needs_fetch(Some(t(-7)), t(0)));
        assert!(needs_fetch(Some(t(-8)), t(0)));
    }
}
