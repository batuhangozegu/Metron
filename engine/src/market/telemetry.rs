//! The telemetry loop: USDT-M perpetual metrics and order-book liquidity.
//!
//! Runs on the candle-sync interval in its own task. One failing pair never
//! stops the others.

use std::time::Duration;
use tokio::sync::watch;

use chrono::Utc;
use rust_decimal::Decimal;
use sqlx::PgPool;
use tracing::{info, warn};

use super::depth::{self, Liquidity};
use super::futures::{self, Contract};
use super::spot_filters;
use super::{Config, QUOTE_ASSET};

/// Pause between requests, to stay far below Binance's rate limits.
const PAUSE: Duration = Duration::from_millis(50);

/// Runs forever, starting once the candle sync has finished its first cycle,
/// so the spot depth UPDATEs find their `market.symbols` rows.
pub async fn run(config: Config, pool: PgPool, mut sync_cycles: watch::Receiver<u64>) {
    if sync_cycles.wait_for(|n| *n > 0).await.is_err() {
        return;
    }
    let client = match futures::Client::new(&config.futures_rest_url) {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "futures client could not be built; telemetry disabled");
            return;
        }
    };
    let spot_http = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("metron-engine/", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            warn!(error = %e, "http client could not be built; telemetry disabled");
            return;
        }
    };

    let mut timer = tokio::time::interval(config.sync_every);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        cycle(&config, &client, &spot_http, &pool).await;
    }
}

async fn cycle(
    config: &Config,
    client: &futures::Client,
    spot_http: &reqwest::Client,
    pool: &PgPool,
) {
    // Spot order books first: independent of the futures host being reachable.
    let mut spot_done = 0;
    for symbol in config.symbols() {
        match spot_liquidity(spot_http, &config.rest_url, &symbol).await {
            Ok(Some(l)) => match store_spot(pool, &symbol, &l).await {
                Ok(()) => spot_done += 1,
                Err(e) => warn!(symbol, error = format!("{e:#}"), "spot depth store failed"),
            },
            Ok(None) => warn!(symbol, "spot order book empty"),
            Err(e) => warn!(symbol, error = format!("{e:#}"), "spot depth failed"),
        }
        tokio::time::sleep(PAUSE).await;
    }

    // Tick sizes feed the liquidity veto's one-tick spread exemption.
    match spot_filters::fetch_tick_sizes(spot_http, &config.rest_url, &config.symbols()).await {
        Ok(ticks) => {
            for (symbol, tick) in &ticks {
                if let Err(e) = store_spot_tick(pool, symbol, *tick).await {
                    warn!(
                        symbol,
                        error = format!("{e:#}"),
                        "spot tick size store failed"
                    );
                }
            }
        }
        Err(e) => warn!(error = format!("{e:#}"), "spot exchangeInfo failed"),
    }

    let contracts = match client.exchange_info(&config.base_assets).await {
        Ok(c) => c,
        Err(e) => {
            warn!(error = format!("{e:#}"), "futures exchangeInfo failed");
            info!(spot_done, "telemetry cycle done (futures skipped)");
            return;
        }
    };
    let mut futures_done = 0;
    for contract in &contracts {
        match futures_one(client, pool, contract).await {
            Ok(()) => futures_done += 1,
            Err(e) => warn!(
                symbol = contract.symbol,
                error = format!("{e:#}"),
                "futures telemetry failed"
            ),
        }
    }
    let keep: Vec<String> = contracts
        .iter()
        .map(|c| format!("{}{QUOTE_ASSET}", c.base))
        .collect();
    match prune_futures(pool, &keep).await {
        Ok(0) => {}
        Ok(n) => info!(removed = n, "dropped futures rows without a perpetual"),
        Err(e) => warn!(error = %e, "could not prune futures rows"),
    }
    info!(
        spot_done,
        futures_done,
        contracts = contracts.len(),
        "telemetry cycle done"
    );
}

async fn spot_liquidity(
    http: &reqwest::Client,
    base_url: &str,
    symbol: &str,
) -> anyhow::Result<Option<Liquidity>> {
    let body = futures::get_text(
        http,
        base_url,
        "/api/v3/depth",
        &[("symbol", symbol), ("limit", "20")],
    )
    .await?;
    let (bids, asks) = futures::parse_depth(&body)?;
    Ok(depth::liquidity(&bids, &asks))
}

async fn futures_one(
    client: &futures::Client,
    pool: &PgPool,
    contract: &Contract,
) -> anyhow::Result<()> {
    let symbol = contract.symbol.as_str();
    let premium = client.premium(symbol).await?;
    tokio::time::sleep(PAUSE).await;
    let open_interest = client.open_interest(symbol).await?;
    tokio::time::sleep(PAUSE).await;
    // History and depth are nice to have: a failure leaves those columns NULL.
    let oi_24h_ago = match client.open_interest_hist(symbol).await {
        Ok(points) => futures::value_24h_before_newest(&points),
        Err(e) => {
            warn!(
                symbol,
                error = format!("{e:#}"),
                "open interest history failed"
            );
            None
        }
    };
    tokio::time::sleep(PAUSE).await;
    let liquidity = match client.depth(symbol).await {
        Ok((bids, asks)) => depth::liquidity(&bids, &asks),
        Err(e) => {
            warn!(symbol, error = format!("{e:#}"), "futures depth failed");
            None
        }
    };
    tokio::time::sleep(PAUSE).await;

    sqlx::query(
        "INSERT INTO market.futures_metrics (
             symbol, futures_symbol, contract_multiplier, mark_price, index_price,
             funding_rate, next_funding_at, open_interest, open_interest_usdt,
             open_interest_usdt_24h_ago, tick_size, step_size, min_notional,
             spread_bps, slippage_10k_bps, depth_covers_10k, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)
         ON CONFLICT (symbol) DO UPDATE SET
             futures_symbol = EXCLUDED.futures_symbol,
             contract_multiplier = EXCLUDED.contract_multiplier,
             mark_price = EXCLUDED.mark_price,
             index_price = EXCLUDED.index_price,
             funding_rate = EXCLUDED.funding_rate,
             next_funding_at = EXCLUDED.next_funding_at,
             open_interest = EXCLUDED.open_interest,
             open_interest_usdt = EXCLUDED.open_interest_usdt,
             open_interest_usdt_24h_ago = EXCLUDED.open_interest_usdt_24h_ago,
             tick_size = EXCLUDED.tick_size,
             step_size = EXCLUDED.step_size,
             min_notional = EXCLUDED.min_notional,
             spread_bps = EXCLUDED.spread_bps,
             slippage_10k_bps = EXCLUDED.slippage_10k_bps,
             depth_covers_10k = EXCLUDED.depth_covers_10k,
             updated_at = EXCLUDED.updated_at",
    )
    .bind(format!("{}{QUOTE_ASSET}", contract.base))
    .bind(symbol)
    .bind(Decimal::from(contract.multiplier))
    .bind(premium.mark_price)
    .bind(premium.index_price)
    .bind(premium.funding_rate)
    .bind(premium.next_funding_at)
    .bind(open_interest)
    .bind(open_interest * premium.mark_price)
    .bind(oi_24h_ago)
    .bind(contract.tick_size)
    .bind(contract.step_size)
    .bind(contract.min_notional)
    .bind(liquidity.as_ref().map(|l| l.spread_bps))
    .bind(liquidity.as_ref().and_then(|l| l.slippage_10k_bps))
    .bind(liquidity.as_ref().map(|l| l.depth_covers_10k))
    .bind(Utc::now())
    .execute(pool)
    .await?;
    Ok(())
}

/// Updates the spot liquidity columns; a pair without a row yet is skipped.
async fn store_spot(pool: &PgPool, symbol: &str, l: &Liquidity) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE market.symbols
         SET spot_spread_bps = $2, spot_slippage_10k_bps = $3,
             spot_depth_covers_10k = $4, depth_updated_at = $5
         WHERE symbol = $1",
    )
    .bind(symbol)
    .bind(l.spread_bps)
    .bind(l.slippage_10k_bps)
    .bind(l.depth_covers_10k)
    .bind(Utc::now())
    .execute(pool)
    .await?;
    Ok(())
}

/// Stores the spot PRICE_FILTER tick; a pair without a row yet is skipped.
async fn store_spot_tick(pool: &PgPool, symbol: &str, tick: Decimal) -> anyhow::Result<()> {
    sqlx::query("UPDATE market.symbols SET spot_tick_size = $2 WHERE symbol = $1")
        .bind(symbol)
        .bind(tick)
        .execute(pool)
        .await?;
    Ok(())
}

/// Deletes futures rows for pairs that are not in `keep`.
async fn prune_futures(pool: &PgPool, keep: &[String]) -> anyhow::Result<u64> {
    let result = sqlx::query("DELETE FROM market.futures_metrics WHERE symbol <> ALL($1)")
        .bind(keep)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}
