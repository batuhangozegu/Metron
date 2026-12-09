//! Postgres access for the ideas pipeline: scoring context in, ideas and run
//! summaries out. Runtime queries only, like `market::store`.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;

use super::{BookLiquidity, DAILY_BARS, FuturesSnapshot, HOURLY_BARS, SymbolContext};
use crate::market::classify::CoinClass;
use crate::market::{self, Interval};

pub fn parse_class(value: &str) -> Option<CoinClass> {
    match value {
        "core" => Some(CoinClass::Core),
        "large" => Some(CoinClass::Large),
        "small" => Some(CoinClass::Small),
        "stable" => Some(CoinClass::Stable),
        _ => None,
    }
}

#[derive(sqlx::FromRow)]
struct SymbolRow {
    coin_class: String,
    atr_1d: Option<Decimal>,
    atr_1d_percentile: Option<Decimal>,
    spot_spread_bps: Option<Decimal>,
    spot_slippage_10k_bps: Option<Decimal>,
    spot_depth_covers_10k: Option<bool>,
    depth_updated_at: Option<DateTime<Utc>>,
    spot_tick_size: Option<Decimal>,
}

#[derive(sqlx::FromRow)]
struct FuturesRow {
    futures_symbol: String,
    contract_multiplier: Decimal,
    mark_price: Option<Decimal>,
    funding_rate: Option<Decimal>,
    open_interest_usdt: Option<Decimal>,
    open_interest_usdt_24h_ago: Option<Decimal>,
    max_leverage: Option<i32>,
    tick_size: Option<Decimal>,
    spread_bps: Option<Decimal>,
    slippage_10k_bps: Option<Decimal>,
    depth_covers_10k: Option<bool>,
    updated_at: DateTime<Utc>,
}

/// Divides a contract-unit price into spot units; None for a zero multiplier.
fn to_spot_units(price: Option<Decimal>, multiplier: Decimal) -> Option<Decimal> {
    price.and_then(|p| p.checked_div(multiplier))
}

fn futures_snapshot(row: FuturesRow) -> FuturesSnapshot {
    let multiplier = row.contract_multiplier;
    FuturesSnapshot {
        futures_symbol: row.futures_symbol,
        mark_price: to_spot_units(row.mark_price, multiplier),
        funding_rate: row.funding_rate,
        open_interest_usdt: row.open_interest_usdt,
        open_interest_usdt_24h_ago: row.open_interest_usdt_24h_ago,
        max_leverage: row.max_leverage.and_then(|v| u32::try_from(v).ok()),
        book: BookLiquidity {
            spread_bps: row.spread_bps,
            slippage_10k_bps: row.slippage_10k_bps,
            depth_covers_10k: row.depth_covers_10k,
            tick_size: to_spot_units(row.tick_size, multiplier),
            updated_at: Some(row.updated_at),
        },
        updated_at: row.updated_at,
    }
}

/// Loads everything the scoring run needs for one pair. None when the pair
/// has no `market.symbols` row yet.
pub async fn load_context(
    pool: &PgPool,
    symbol: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<SymbolContext>> {
    let row: Option<SymbolRow> = sqlx::query_as(
        "SELECT coin_class, atr_1d, atr_1d_percentile, spot_spread_bps,
                spot_slippage_10k_bps, spot_depth_covers_10k, depth_updated_at, spot_tick_size
         FROM market.symbols WHERE symbol = $1 AND quote_asset = 'USDT'",
    )
    .bind(symbol)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let Some(coin_class) = parse_class(&row.coin_class) else {
        anyhow::bail!("unknown coin class {:?} for {symbol}", row.coin_class);
    };
    let daily = market::store::load_candles(pool, symbol, Interval::Day, DAILY_BARS).await?;
    let hourly = market::store::load_candles(pool, symbol, Interval::Hour, HOURLY_BARS).await?;
    let listing_complete = market::store::is_backfilled(pool, symbol, Interval::Day).await?;
    let futures: Option<FuturesRow> = sqlx::query_as(
        "SELECT futures_symbol, contract_multiplier, mark_price, funding_rate, open_interest_usdt,
                open_interest_usdt_24h_ago, max_leverage, tick_size, spread_bps,
                slippage_10k_bps, depth_covers_10k, updated_at
         FROM market.futures_metrics WHERE symbol = $1",
    )
    .bind(symbol)
    .fetch_optional(pool)
    .await?;
    Ok(Some(SymbolContext {
        symbol: symbol.to_owned(),
        coin_class,
        now,
        daily,
        hourly,
        listing_complete,
        atr_1d: row.atr_1d,
        atr_1d_percentile: row.atr_1d_percentile,
        spot_book: BookLiquidity {
            spread_bps: row.spot_spread_bps,
            slippage_10k_bps: row.spot_slippage_10k_bps,
            depth_covers_10k: row.spot_depth_covers_10k,
            tick_size: row.spot_tick_size,
            updated_at: row.depth_updated_at,
        },
        futures: futures.map(futures_snapshot),
    }))
}

/// A published idea as stored. `reasons` is the stored JSON array.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredIdea {
    pub id: String,
    pub symbol: String,
    pub market: String,
    pub side: String,
    pub strategy_id: String,
    pub raw_score: i32,
    pub regime: String,
    pub setup: String,
    pub coin_class: String,
    pub reference_entry: Decimal,
    pub atr: Decimal,
    pub stop_price: Decimal,
    pub target_price: Decimal,
    pub max_safe_leverage: i32,
    pub reasons: serde_json::Value,
    pub published_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub last_raw_score: i32,
    /// Wilson lower bound of the score tier's hit rate at publication;
    /// None while the tier is unverified.
    pub calibrated_win_prob_low: Option<Decimal>,
}

#[derive(sqlx::FromRow)]
struct IdeaRow {
    id: String,
    symbol: String,
    market: String,
    side: String,
    strategy_id: String,
    raw_score: i32,
    regime: String,
    setup: String,
    coin_class: String,
    reference_entry: Decimal,
    atr: Decimal,
    stop_price: Decimal,
    target_price: Decimal,
    max_safe_leverage: i32,
    reasons: String,
    published_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    last_raw_score: i32,
    calibrated_win_prob_low: Option<Decimal>,
}

impl From<IdeaRow> for StoredIdea {
    fn from(r: IdeaRow) -> Self {
        Self {
            id: r.id,
            symbol: r.symbol,
            market: r.market,
            side: r.side,
            strategy_id: r.strategy_id,
            raw_score: r.raw_score,
            regime: r.regime,
            setup: r.setup,
            coin_class: r.coin_class,
            reference_entry: r.reference_entry,
            atr: r.atr,
            stop_price: r.stop_price,
            target_price: r.target_price,
            max_safe_leverage: r.max_safe_leverage,
            // A reasons column that is not valid JSON cannot happen (jsonb);
            // fall back to an empty list rather than failing a whole listing.
            reasons: serde_json::from_str(&r.reasons)
                .unwrap_or_else(|_| serde_json::Value::Array(Vec::new())),
            published_at: r.published_at,
            expires_at: r.expires_at,
            last_seen_at: r.last_seen_at,
            last_raw_score: r.last_raw_score,
            calibrated_win_prob_low: r.calibrated_win_prob_low,
        }
    }
}

/// The id of the active, unexpired idea for this key, if any.
pub async fn active_idea_id(
    pool: &PgPool,
    symbol: &str,
    market: &str,
    side: &str,
    strategy_id: &str,
    now: DateTime<Utc>,
) -> sqlx::Result<Option<String>> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT id::text FROM market.signal_ideas
         WHERE symbol = $1 AND market = $2 AND side = $3 AND strategy_id = $4
           AND status = 'active' AND expires_at > $5
         ORDER BY published_at DESC LIMIT 1",
    )
    .bind(symbol)
    .bind(market)
    .bind(side)
    .bind(strategy_id)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| r.0))
}

/// Everything written when an idea is first published.
#[derive(Debug, Clone)]
pub struct NewIdea {
    pub symbol: String,
    pub market: String,
    pub side: String,
    pub strategy_id: String,
    pub raw_score: i32,
    pub regime: String,
    pub setup: String,
    pub coin_class: String,
    pub reference_entry: Decimal,
    pub atr: Decimal,
    pub stop_price: Decimal,
    pub target_price: Decimal,
    pub max_safe_leverage: i32,
    pub reasons: serde_json::Value,
    pub features: serde_json::Value,
    pub published_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Wilson lower bound for the idea's score tier, None while unverified.
    pub calibrated_win_prob_low: Option<Decimal>,
    /// Liquidity of the idea's market at publication, charged at resolution.
    pub entry_spread_bps: Option<Decimal>,
    pub entry_slippage_bps: Option<Decimal>,
}

pub async fn insert_idea(pool: &PgPool, idea: &NewIdea) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO market.signal_ideas
            (id, symbol, market, side, strategy_id, raw_score, regime, setup, coin_class,
             reference_entry, atr, stop_price, target_price, max_safe_leverage, reasons, features,
             status, published_at, expires_at, last_seen_at, last_raw_score,
             calibrated_win_prob_low, entry_spread_bps, entry_slippage_bps)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13,
                 $14::jsonb, $15::jsonb, 'active', $16, $17, $16, $5, $18, $19, $20)",
    )
    .bind(&idea.symbol)
    .bind(&idea.market)
    .bind(&idea.side)
    .bind(&idea.strategy_id)
    .bind(idea.raw_score)
    .bind(&idea.regime)
    .bind(&idea.setup)
    .bind(&idea.coin_class)
    .bind(idea.reference_entry)
    .bind(idea.atr)
    .bind(idea.stop_price)
    .bind(idea.target_price)
    .bind(idea.max_safe_leverage)
    .bind(idea.reasons.to_string())
    .bind(idea.features.to_string())
    .bind(idea.published_at)
    .bind(idea.expires_at)
    .bind(idea.calibrated_win_prob_low)
    .bind(idea.entry_spread_bps)
    .bind(idea.entry_slippage_bps)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records that a later run still qualified the idea. Only the `last_*`
/// columns change; the published idea itself is immutable.
pub async fn refresh_idea(
    pool: &PgPool,
    id: &str,
    seen_at: DateTime<Utc>,
    raw_score: i32,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE market.signal_ideas SET last_seen_at = $2, last_raw_score = $3
         WHERE id = $1::uuid AND status = 'active'",
    )
    .bind(id)
    .bind(seen_at)
    .bind(raw_score)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn insert_run(
    pool: &PgPool,
    run_at: DateTime<Utc>,
    spot_longs_halted: bool,
    btc_atr_percentile: Option<Decimal>,
    summary: &serde_json::Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO market.idea_runs (run_at, spot_longs_halted, btc_atr_percentile, summary)
         VALUES ($1, $2, $3, $4::jsonb)",
    )
    .bind(run_at)
    .bind(spot_longs_halted)
    .bind(btc_atr_percentile)
    .bind(summary.to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Active ideas that have not expired, best score first.
pub async fn list_active(
    pool: &PgPool,
    market: &str,
    symbol: Option<&str>,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<StoredIdea>> {
    let rows: Vec<IdeaRow> = sqlx::query_as(
        "SELECT id::text AS id, symbol, market, side, strategy_id, raw_score, regime,
                setup, coin_class, reference_entry, atr, stop_price, target_price,
                max_safe_leverage, reasons::text AS reasons, published_at, expires_at,
                last_seen_at, last_raw_score, calibrated_win_prob_low
         FROM market.signal_ideas
         WHERE market = $1 AND status = 'active' AND expires_at > $2
           AND ($3::text IS NULL OR symbol = $3)
         ORDER BY last_raw_score DESC, published_at DESC",
    )
    .bind(market)
    .bind(now)
    .bind(symbol)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(StoredIdea::from).collect())
}

/// The most recent scoring run.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRun {
    pub run_at: DateTime<Utc>,
    pub spot_longs_halted: bool,
    pub btc_atr_percentile: Option<Decimal>,
    pub summary: serde_json::Value,
}

pub async fn latest_run(pool: &PgPool) -> sqlx::Result<Option<StoredRun>> {
    let row: Option<(DateTime<Utc>, bool, Option<Decimal>, String)> = sqlx::query_as(
        "SELECT run_at, spot_longs_halted, btc_atr_percentile, summary::text
         FROM market.idea_runs ORDER BY run_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(run_at, halted, pct, summary)| StoredRun {
        run_at,
        spot_longs_halted: halted,
        btc_atr_percentile: pct,
        summary: serde_json::from_str(&summary).unwrap_or(serde_json::Value::Null),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    #[test]
    fn class_names_round_trip() {
        for class in [
            CoinClass::Core,
            CoinClass::Large,
            CoinClass::Small,
            CoinClass::Stable,
        ] {
            assert_eq!(parse_class(class.as_str()), Some(class));
        }
        assert_eq!(parse_class("meme"), None);
    }

    #[test]
    fn futures_prices_are_converted_to_spot_units() {
        let row = FuturesRow {
            futures_symbol: "1000PEPEUSDT".into(),
            contract_multiplier: dec!(1000),
            mark_price: Some(dec!(0.0123)),
            funding_rate: Some(dec!(0.0001)),
            open_interest_usdt: Some(dec!(5000000)),
            open_interest_usdt_24h_ago: None,
            max_leverage: Some(50),
            tick_size: Some(dec!(0.0000001)),
            spread_bps: Some(dec!(1.2)),
            slippage_10k_bps: None,
            depth_covers_10k: Some(false),
            updated_at: Utc::now(),
        };
        let snapshot = futures_snapshot(row);
        assert_eq!(snapshot.mark_price, Some(dec!(0.0000123)));
        assert_eq!(snapshot.book.tick_size, Some(dec!(0.0000000001)));
        assert_eq!(snapshot.max_leverage, Some(50));
        assert_eq!(snapshot.book.depth_covers_10k, Some(false));
    }

    #[test]
    fn zero_multiplier_gives_no_price() {
        assert_eq!(to_spot_units(Some(dec!(1)), Decimal::ZERO), None);
        assert_eq!(to_spot_units(None, dec!(1)), None);
    }
}
