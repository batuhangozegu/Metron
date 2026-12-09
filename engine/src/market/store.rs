//! Writes to the `market` schema. The engine is its only writer.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;

use super::classify::CoinClass;
use super::history::BackfillRecord;
use super::{Candle, Interval};

/// Inserts closed candles, replacing any row with the same key.
pub async fn upsert_candles(
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
    candles: &[Candle],
) -> sqlx::Result<()> {
    if candles.is_empty() {
        return Ok(());
    }
    // One round trip: each column goes in as an array and UNNEST zips them.
    let col = |f: fn(&Candle) -> Decimal| candles.iter().map(f).collect::<Vec<_>>();
    let open_times: Vec<DateTime<Utc>> = candles.iter().map(|c| c.open_time).collect();
    let close_times: Vec<DateTime<Utc>> = candles.iter().map(|c| c.close_time).collect();
    let trades: Vec<i64> = candles.iter().map(|c| c.trades).collect();

    sqlx::query(
        "INSERT INTO market.candles
             (symbol, interval, open_time, close_time, open, high, low, close, volume, quote_volume, trades)
         SELECT $1, $2, * FROM UNNEST(
             $3::timestamptz[], $4::timestamptz[], $5::numeric[], $6::numeric[], $7::numeric[],
             $8::numeric[], $9::numeric[], $10::numeric[], $11::bigint[])
         ON CONFLICT (symbol, interval, open_time) DO UPDATE SET
             close_time = EXCLUDED.close_time, open = EXCLUDED.open, high = EXCLUDED.high,
             low = EXCLUDED.low, close = EXCLUDED.close, volume = EXCLUDED.volume,
             quote_volume = EXCLUDED.quote_volume, trades = EXCLUDED.trades",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .bind(open_times)
    .bind(close_times)
    .bind(col(|c| c.open))
    .bind(col(|c| c.high))
    .bind(col(|c| c.low))
    .bind(col(|c| c.close))
    .bind(col(|c| c.volume))
    .bind(col(|c| c.quote_volume))
    .bind(trades)
    .execute(pool)
    .await?;
    Ok(())
}

type CandleRow = (
    DateTime<Utc>,
    DateTime<Utc>,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    i64,
);

/// The latest `limit` stored candles, oldest first.
pub async fn load_candles(
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
    limit: i64,
) -> sqlx::Result<Vec<Candle>> {
    let rows: Vec<CandleRow> = sqlx::query_as(
        "SELECT open_time, close_time, open, high, low, close, volume, quote_volume, trades
         FROM market.candles WHERE symbol = $1 AND interval = $2
         ORDER BY open_time DESC LIMIT $3",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().rev().map(candle_from_row).collect())
}

fn candle_from_row(r: CandleRow) -> Candle {
    Candle {
        open_time: r.0,
        close_time: r.1,
        open: r.2,
        high: r.3,
        low: r.4,
        close: r.5,
        volume: r.6,
        quote_volume: r.7,
        trades: r.8,
    }
}

/// Open time of the newest stored candle, if any.
pub async fn last_open_time(
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "SELECT max(open_time) FROM market.candles WHERE symbol = $1 AND interval = $2",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .fetch_one(pool)
    .await
}

/// Whether the one-time backfill of this pair and interval has finished.
pub async fn is_backfilled(pool: &PgPool, symbol: &str, interval: Interval) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM market.history_backfills WHERE symbol = $1 AND interval = $2)",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .fetch_one(pool)
    .await
}

/// The recorded backfill of this pair and interval, if one finished.
pub async fn backfill_record(
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
) -> sqlx::Result<Option<BackfillRecord>> {
    type Row = (Option<DateTime<Utc>>, DateTime<Utc>, Option<i32>);
    let row: Option<Row> = sqlx::query_as(
        "SELECT oldest_open_time, completed_at, target_bars FROM market.history_backfills
         WHERE symbol = $1 AND interval = $2",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .fetch_optional(pool)
    .await?;
    Ok(
        row.map(|(oldest_open_time, completed_at, target)| BackfillRecord {
            oldest_open_time,
            completed_at,
            target_bars: target.and_then(|t| usize::try_from(t).ok()),
        }),
    )
}

/// Number of stored candles of this pair and interval.
pub async fn count_candles(pool: &PgPool, symbol: &str, interval: Interval) -> sqlx::Result<usize> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM market.candles WHERE symbol = $1 AND interval = $2",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .fetch_one(pool)
    .await?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// Stored candles opening at or after `from`, oldest first.
pub async fn load_candles_since(
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
    from: DateTime<Utc>,
) -> sqlx::Result<Vec<Candle>> {
    let rows: Vec<CandleRow> = sqlx::query_as(
        "SELECT open_time, close_time, open, high, low, close, volume, quote_volume, trades
         FROM market.candles WHERE symbol = $1 AND interval = $2 AND open_time >= $3
         ORDER BY open_time",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .bind(from)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(candle_from_row).collect())
}

/// Marks the backfill finished; `oldest` is the earliest candle seen and
/// `target_bars` the target it ran against.
pub async fn record_backfill(
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
    oldest: Option<DateTime<Utc>>,
    completed_at: DateTime<Utc>,
    target_bars: usize,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO market.history_backfills
             (symbol, interval, oldest_open_time, completed_at, target_bars)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (symbol, interval) DO UPDATE SET
             oldest_open_time = EXCLUDED.oldest_open_time, completed_at = EXCLUDED.completed_at,
             target_bars = EXCLUDED.target_bars",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .bind(oldest)
    .bind(completed_at)
    .bind(i32::try_from(target_bars).unwrap_or(i32::MAX))
    .execute(pool)
    .await?;
    Ok(())
}

/// A pair's latest class and statistics.
#[derive(Debug, Clone)]
pub struct SymbolStats {
    pub symbol: String,
    pub base_asset: String,
    pub quote_asset: String,
    pub coin_class: CoinClass,
    pub avg_daily_quote_volume: Option<Decimal>,
    pub atr_period: i32,
    pub atr_1d: Option<Decimal>,
    pub atr_1d_percent: Option<Decimal>,
    /// Latest daily ATR% ranked against its trailing 180 values, 0-100.
    pub atr_1d_percentile: Option<Decimal>,
    pub atr_1h: Option<Decimal>,
    pub atr_1h_percent: Option<Decimal>,
    pub updated_at: DateTime<Utc>,
}

pub async fn upsert_symbol(pool: &PgPool, s: &SymbolStats) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO market.symbols
             (symbol, base_asset, quote_asset, coin_class, avg_daily_quote_volume, atr_period,
              atr_1d, atr_1d_percent, atr_1h, atr_1h_percent, updated_at, atr_1d_percentile)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
         ON CONFLICT (symbol) DO UPDATE SET
             base_asset = EXCLUDED.base_asset, quote_asset = EXCLUDED.quote_asset,
             coin_class = EXCLUDED.coin_class,
             avg_daily_quote_volume = EXCLUDED.avg_daily_quote_volume,
             atr_period = EXCLUDED.atr_period,
             atr_1d = EXCLUDED.atr_1d, atr_1d_percent = EXCLUDED.atr_1d_percent,
             atr_1h = EXCLUDED.atr_1h, atr_1h_percent = EXCLUDED.atr_1h_percent,
             updated_at = EXCLUDED.updated_at,
             atr_1d_percentile = EXCLUDED.atr_1d_percentile",
    )
    .bind(&s.symbol)
    .bind(&s.base_asset)
    .bind(&s.quote_asset)
    .bind(s.coin_class.as_str())
    .bind(s.avg_daily_quote_volume)
    .bind(s.atr_period)
    .bind(s.atr_1d)
    .bind(s.atr_1d_percent)
    .bind(s.atr_1h)
    .bind(s.atr_1h_percent)
    .bind(s.updated_at)
    .bind(s.atr_1d_percentile)
    .execute(pool)
    .await?;
    Ok(())
}

/// Removes pairs that are no longer on the watch list. Their candles stay.
pub async fn retain_symbols(pool: &PgPool, symbols: &[String]) -> sqlx::Result<u64> {
    let result = sqlx::query("DELETE FROM market.symbols WHERE symbol <> ALL($1)")
        .bind(symbols)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}
