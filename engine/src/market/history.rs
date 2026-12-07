//! Candle history: a one-time deep backfill per pair, then forward syncs.
//!
//! Nothing is ever deleted. Backfill pages backwards from now with `endTime`;
//! later syncs page forwards from the newest stored candle with `startTime`,
//! so an engine that was down for days catches up too.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use super::binance::{Rest, Window, closed_only};
use super::{Candle, Interval, store};

/// Binance's maximum klines per request.
const PAGE_LIMIT: u16 = 1000;
/// Daily bars the backfill aims for (about 2.7 years).
const DAILY_TARGET: usize = 1000;
/// Hourly bars the backfill aims for (180 days).
const HOURLY_TARGET: usize = 4320;
/// Bars re-fetched before the newest stored one, to settle late corrections.
const OVERLAP_BARS: i32 = 3;
/// Courtesy pause between paged requests.
const PAGE_PAUSE: Duration = Duration::from_millis(100);

/// Closed bars the backfill aims to store for `interval`.
pub fn backfill_target(interval: Interval) -> usize {
    match interval {
        Interval::Day => DAILY_TARGET,
        Interval::Hour => HOURLY_TARGET,
    }
}

/// Size of the next backfill page, or `None` once `stored` reaches `target`.
pub fn backfill_page_limit(target: usize, stored: usize) -> Option<u16> {
    let remaining = target.checked_sub(stored).filter(|r| *r > 0)?;
    Some(remaining.min(PAGE_LIMIT as usize) as u16)
}

/// Whether paging back should stop: the target is met, or Binance returned
/// fewer rows than asked for (the listing's first candle was reached).
pub fn backfill_finished(target: usize, stored: usize, requested: u16, returned: usize) -> bool {
    stored >= target || returned < requested as usize
}

/// `endTime` for the page before one whose oldest candle opened at `oldest`.
pub fn previous_end_ms(oldest: DateTime<Utc>) -> i64 {
    oldest.timestamp_millis() - 1
}

/// `startTime` of the first incremental request: a few bars before the newest
/// stored one.
pub fn incremental_start_ms(last_open: DateTime<Utc>, interval: Interval) -> i64 {
    (last_open - interval.duration() * OVERLAP_BARS).timestamp_millis()
}

/// `startTime` for the page after one whose newest candle opened at `newest`.
pub fn next_start_ms(newest: DateTime<Utc>) -> i64 {
    newest.timestamp_millis() + 1
}

/// Brings the stored candles of `symbol` up to date: backfills once, then
/// syncs forward from the newest stored candle.
pub async fn sync_candles(
    rest: &Rest,
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
) -> anyhow::Result<()> {
    let last_open = store::last_open_time(pool, symbol, interval).await?;
    let backfilled = store::is_backfilled(pool, symbol, interval).await?;
    match last_open {
        Some(last_open) if backfilled => {
            sync_forward(rest, pool, symbol, interval, last_open).await
        }
        _ => backfill(rest, pool, symbol, interval).await,
    }
}

/// Pages backwards from now until the target or the listing date is reached,
/// storing each page, then records the backfill as done.
async fn backfill(
    rest: &Rest,
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
) -> anyhow::Result<()> {
    let target = backfill_target(interval);
    let mut window = Window::Latest;
    let mut stored = 0;
    let mut oldest: Option<DateTime<Utc>> = None;
    while let Some(limit) = backfill_page_limit(target, stored) {
        let page = rest.klines(symbol, interval, window, limit).await?;
        let returned = page.len();
        let Some(page_oldest) = page.first().map(|c| c.open_time) else {
            break;
        };
        let closed = closed_only(page, Utc::now());
        store::upsert_candles(pool, symbol, interval, &closed).await?;
        stored += closed.len();
        oldest = Some(page_oldest);
        if backfill_finished(target, stored, limit, returned) {
            break;
        }
        window = Window::EndingAt(previous_end_ms(page_oldest));
        tokio::time::sleep(PAGE_PAUSE).await;
    }
    store::record_backfill(pool, symbol, interval, oldest, Utc::now()).await?;
    Ok(())
}

/// Pages forwards from just before the newest stored candle to now.
async fn sync_forward(
    rest: &Rest,
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
    last_open: DateTime<Utc>,
) -> anyhow::Result<()> {
    let mut start = incremental_start_ms(last_open, interval);
    loop {
        let page = rest
            .klines(symbol, interval, Window::StartingAt(start), PAGE_LIMIT)
            .await?;
        let returned = page.len();
        let Some(newest) = last_open_of(&page) else {
            return Ok(());
        };
        let closed = closed_only(page, Utc::now());
        store::upsert_candles(pool, symbol, interval, &closed).await?;
        if returned < PAGE_LIMIT as usize {
            return Ok(());
        }
        start = next_start_ms(newest);
        tokio::time::sleep(PAGE_PAUSE).await;
    }
}

fn last_open_of(candles: &[Candle]) -> Option<DateTime<Utc>> {
    candles.last().map(|c| c.open_time)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn targets_per_interval() {
        assert_eq!(backfill_target(Interval::Day), 1000);
        assert_eq!(backfill_target(Interval::Hour), 4320);
    }

    #[test]
    fn page_limit_shrinks_to_the_remainder() {
        assert_eq!(backfill_page_limit(4320, 0), Some(1000));
        assert_eq!(backfill_page_limit(4320, 3999), Some(321));
        assert_eq!(backfill_page_limit(1000, 999), Some(1));
        assert_eq!(backfill_page_limit(1000, 1000), None);
        assert_eq!(backfill_page_limit(1000, 1200), None);
    }

    #[test]
    fn backfill_stops_on_target_or_short_page() {
        assert!(!backfill_finished(4320, 999, 1000, 1000));
        assert!(backfill_finished(1000, 1000, 1000, 1000));
        // A young listing: Binance had only 200 of the 1000 asked for.
        assert!(backfill_finished(1000, 199, 1000, 200));
        assert!(backfill_finished(1000, 0, 1000, 0));
    }

    #[test]
    fn paging_windows_step_past_the_edge_candle() {
        let t = Utc.timestamp_millis_opt(1_700_000_000_000).unwrap();
        assert_eq!(previous_end_ms(t), 1_699_999_999_999);
        assert_eq!(next_start_ms(t), 1_700_000_000_001);
    }

    #[test]
    fn incremental_start_overlaps_a_few_bars() {
        let t = Utc.timestamp_millis_opt(1_700_000_000_000).unwrap();
        assert_eq!(
            incremental_start_ms(t, Interval::Hour),
            1_700_000_000_000 - 3 * 3_600_000
        );
        assert_eq!(
            incremental_start_ms(t, Interval::Day),
            1_700_000_000_000 - 3 * 86_400_000
        );
    }
}
