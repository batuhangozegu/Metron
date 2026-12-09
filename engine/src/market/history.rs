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
/// Hourly bars the backfill aims for (one year, so walk-forward backtests
/// have enough history).
const HOURLY_TARGET: usize = 8760;
/// The hourly target of phase 2 (180 days); rows recorded without a
/// `target_bars` ran with it.
const LEGACY_HOURLY_TARGET: usize = 4320;
/// Slack when judging whether a finished backfill fell short of its target:
/// the unclosed latest bar and a bar of rounding.
const TARGET_SLACK_BARS: i32 = 2;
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

/// What the last finished backfill of a pair and interval recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackfillRecord {
    pub oldest_open_time: Option<DateTime<Utc>>,
    pub completed_at: DateTime<Utc>,
    /// None on rows written before the target was recorded.
    pub target_bars: Option<usize>,
}

/// What `sync_candles` does for one pair and interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackfillPlan {
    /// Nothing stored or never finished: page back from now.
    Full,
    /// A smaller target was met earlier: page back from the oldest stored
    /// candle until the current target.
    Extend { oldest: DateTime<Utc> },
    /// Complete: only sync forward.
    Forward,
}

/// The target a record was backfilled against (NULL = the pre-phase-3 one).
fn recorded_target(interval: Interval, record: &BackfillRecord) -> usize {
    record.target_bars.unwrap_or(match interval {
        Interval::Day => DAILY_TARGET,
        Interval::Hour => LEGACY_HOURLY_TARGET,
    })
}

/// Whether the recorded backfill needs no more history: it ran against the
/// current target, or it ended short of its own target because the listing's
/// first candle was reached (the oldest candle is newer than the target would
/// have required).
pub fn backfill_complete(interval: Interval, record: &BackfillRecord) -> bool {
    let target = recorded_target(interval, record);
    if target >= backfill_target(interval) {
        return true;
    }
    match record.oldest_open_time {
        None => true,
        Some(oldest) => {
            let required = record.completed_at - interval.duration() * target as i32;
            oldest > required + interval.duration() * TARGET_SLACK_BARS
        }
    }
}

/// Decides between a full backfill, an extension and a forward sync.
pub fn plan(
    interval: Interval,
    last_open: Option<DateTime<Utc>>,
    record: Option<&BackfillRecord>,
) -> BackfillPlan {
    let (Some(_), Some(record)) = (last_open, record) else {
        return BackfillPlan::Full;
    };
    if backfill_complete(interval, record) {
        return BackfillPlan::Forward;
    }
    match record.oldest_open_time {
        Some(oldest) => BackfillPlan::Extend { oldest },
        None => BackfillPlan::Full,
    }
}

/// Brings the stored candles of `symbol` up to date: backfills once (or
/// extends an older, shallower backfill), then syncs forward from the newest
/// stored candle.
pub async fn sync_candles(
    rest: &Rest,
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
) -> anyhow::Result<()> {
    let last_open = store::last_open_time(pool, symbol, interval).await?;
    let record = store::backfill_record(pool, symbol, interval).await?;
    match plan(interval, last_open, record.as_ref()) {
        BackfillPlan::Forward => {
            let Some(last_open) = last_open else {
                return Ok(());
            };
            sync_forward(rest, pool, symbol, interval, last_open).await
        }
        BackfillPlan::Full => backfill(rest, pool, symbol, interval, None).await,
        BackfillPlan::Extend { oldest } => {
            let stored = store::count_candles(pool, symbol, interval).await?;
            backfill(rest, pool, symbol, interval, Some((oldest, stored))).await?;
            if let Some(last_open) = last_open {
                sync_forward(rest, pool, symbol, interval, last_open).await?;
            }
            Ok(())
        }
    }
}

/// Pages backwards until the target or the listing date is reached, storing
/// each page, then records the backfill as done. A full backfill starts from
/// now; an extension starts just before `extend = (oldest stored, stored
/// count)` and only fetches the shortfall.
async fn backfill(
    rest: &Rest,
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
    extend: Option<(DateTime<Utc>, usize)>,
) -> anyhow::Result<()> {
    let target = backfill_target(interval);
    let (mut window, mut stored, mut oldest) = match extend {
        Some((oldest, stored)) => (
            Window::EndingAt(previous_end_ms(oldest)),
            stored,
            Some(oldest),
        ),
        None => (Window::Latest, 0, None),
    };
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
    store::record_backfill(pool, symbol, interval, oldest, Utc::now(), target).await?;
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
        assert_eq!(backfill_target(Interval::Hour), 8760);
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

    fn at(days_ago: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap() - chrono::Duration::days(days_ago)
    }

    fn record(target: Option<usize>, oldest_days_ago: i64) -> BackfillRecord {
        BackfillRecord {
            oldest_open_time: Some(at(oldest_days_ago)),
            completed_at: at(0),
            target_bars: target,
        }
    }

    #[test]
    fn legacy_hourly_backfill_is_extended() {
        // 4320 hourly bars = 180 days back, target NULL.
        let r = record(None, 180);
        assert!(!backfill_complete(Interval::Hour, &r));
        assert_eq!(
            plan(Interval::Hour, Some(at(0)), Some(&r)),
            BackfillPlan::Extend { oldest: at(180) }
        );
    }

    #[test]
    fn young_listing_is_complete_despite_a_lower_target() {
        // Only 40 days of history exist: the listing date was reached.
        let r = record(None, 40);
        assert!(backfill_complete(Interval::Hour, &r));
        assert_eq!(
            plan(Interval::Hour, Some(at(0)), Some(&r)),
            BackfillPlan::Forward
        );
    }

    #[test]
    fn current_target_is_complete_and_daily_legacy_is_not_extended() {
        assert!(backfill_complete(Interval::Hour, &record(Some(8760), 365)));
        // Daily target is unchanged: NULL means 1,000, which is current.
        assert!(backfill_complete(Interval::Day, &record(None, 1000)));
    }

    #[test]
    fn plan_without_candles_or_record_is_full() {
        assert_eq!(plan(Interval::Hour, None, None), BackfillPlan::Full);
        let r = record(Some(8760), 365);
        assert_eq!(plan(Interval::Hour, None, Some(&r)), BackfillPlan::Full);
        assert_eq!(plan(Interval::Hour, Some(at(0)), None), BackfillPlan::Full);
    }

    #[test]
    fn extension_fetches_only_the_shortfall() {
        assert_eq!(backfill_page_limit(8760, 4320), Some(1000));
        assert_eq!(backfill_page_limit(8760, 8000), Some(760));
        assert_eq!(backfill_page_limit(8760, 8760), None);
    }
}
