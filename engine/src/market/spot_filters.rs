//! Spot exchange filters: the PRICE_FILTER tick size per watched pair.
//!
//! The liquidity veto needs it to tell a spread that is just one tick wide
//! (PEPE) from a genuinely thin book.

use std::collections::HashMap;
use std::str::FromStr;

use anyhow::Context;
use rust_decimal::Decimal;
use serde::Deserialize;

use super::futures::get_text;

#[derive(Deserialize)]
struct RawExchangeInfo {
    symbols: Vec<RawSymbol>,
}

#[derive(Deserialize)]
struct RawSymbol {
    symbol: String,
    #[serde(default)]
    filters: Vec<serde_json::Value>,
}

/// Parses `/api/v3/exchangeInfo` into symbol -> PRICE_FILTER tickSize.
/// Symbols without a usable filter are left out.
pub fn parse_tick_sizes(body: &str) -> anyhow::Result<HashMap<String, Decimal>> {
    let info: RawExchangeInfo = serde_json::from_str(body).context("parse spot exchangeInfo")?;
    let mut ticks = HashMap::new();
    for s in info.symbols {
        let tick = s
            .filters
            .iter()
            .find(|f| f["filterType"] == "PRICE_FILTER")
            .and_then(|f| f["tickSize"].as_str())
            .and_then(|t| Decimal::from_str(t).ok())
            .filter(|t| *t > Decimal::ZERO);
        if let Some(tick) = tick {
            ticks.insert(s.symbol, tick);
        }
    }
    Ok(ticks)
}

/// Fetches the tick sizes of `symbols` from the spot REST host.
pub async fn fetch_tick_sizes(
    http: &reqwest::Client,
    base_url: &str,
    symbols: &[String],
) -> anyhow::Result<HashMap<String, Decimal>> {
    let list = serde_json::to_string(symbols).context("encode symbol list")?;
    let body = get_text(
        http,
        base_url,
        "/api/v3/exchangeInfo",
        &[("symbols", list.as_str())],
    )
    .await?;
    parse_tick_sizes(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    const SAMPLE: &str = r#"{
        "timezone": "UTC",
        "serverTime": 1780000000000,
        "symbols": [
            {"symbol": "BTCUSDT", "status": "TRADING", "filters": [
                {"filterType": "PRICE_FILTER", "minPrice": "0.01000000", "maxPrice": "1000000.00000000", "tickSize": "0.01000000"},
                {"filterType": "LOT_SIZE", "minQty": "0.00001000", "maxQty": "9000.00000000", "stepSize": "0.00001000"}
            ]},
            {"symbol": "PEPEUSDT", "status": "TRADING", "filters": [
                {"filterType": "PRICE_FILTER", "minPrice": "0.00000001", "maxPrice": "1000.00000000", "tickSize": "0.00000001"}
            ]},
            {"symbol": "ODDUSDT", "status": "BREAK", "filters": [
                {"filterType": "LOT_SIZE", "stepSize": "1.00000000"}
            ]},
            {"symbol": "ZEROUSDT", "status": "TRADING", "filters": [
                {"filterType": "PRICE_FILTER", "tickSize": "0.00000000"}
            ]}
        ]
    }"#;

    #[test]
    fn parses_price_filter_tick_sizes() {
        let ticks = parse_tick_sizes(SAMPLE).unwrap();
        assert_eq!(ticks["BTCUSDT"], dec!(0.01));
        assert_eq!(ticks["PEPEUSDT"], dec!(0.00000001));
        assert!(!ticks.contains_key("ODDUSDT"));
        assert!(!ticks.contains_key("ZEROUSDT"));
        assert_eq!(ticks.len(), 2);
    }

    #[test]
    fn rejects_malformed_body() {
        assert!(parse_tick_sizes("{}").is_err());
    }
}
