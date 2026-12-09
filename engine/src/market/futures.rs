//! Binance USDT-M futures public REST: contract lookup, premium index, open
//! interest and order books. No API key needed.

use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;

use super::depth::Level;

/// A spot base asset's perpetual contract and its trading rules.
#[derive(Debug, Clone, PartialEq)]
pub struct Contract {
    pub base: String,
    /// Exchange symbol, e.g. `1000PEPEUSDT`.
    pub symbol: String,
    /// Base units one contract unit stands for (1000 for `1000PEPEUSDT`).
    pub multiplier: i64,
    pub tick_size: Option<Decimal>,
    pub step_size: Option<Decimal>,
    pub min_notional: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Premium {
    pub mark_price: Decimal,
    pub index_price: Decimal,
    pub funding_rate: Option<Decimal>,
    pub next_funding_at: Option<DateTime<Utc>>,
}

/// One settled funding payment, as a fraction per contract.
#[derive(Debug, Clone, PartialEq)]
pub struct FundingPoint {
    pub at: DateTime<Utc>,
    pub rate: Decimal,
}

/// One open-interest history point, in USDT.
#[derive(Debug, Clone, PartialEq)]
pub struct OiPoint {
    pub at: DateTime<Utc>,
    pub value_usdt: Decimal,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
}

impl Client {
    pub fn new(base_url: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("metron-engine/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
        })
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> anyhow::Result<String> {
        get_text(&self.http, &self.base_url, path, query).await
    }

    pub async fn exchange_info(&self, bases: &[String]) -> anyhow::Result<Vec<Contract>> {
        parse_exchange_info(&self.get("/fapi/v1/exchangeInfo", &[]).await?, bases)
    }

    pub async fn premium(&self, symbol: &str) -> anyhow::Result<Premium> {
        parse_premium(
            &self
                .get("/fapi/v1/premiumIndex", &[("symbol", symbol)])
                .await?,
        )
    }

    /// Open interest in contracts.
    pub async fn open_interest(&self, symbol: &str) -> anyhow::Result<Decimal> {
        parse_open_interest(
            &self
                .get("/fapi/v1/openInterest", &[("symbol", symbol)])
                .await?,
        )
    }

    pub async fn open_interest_hist(&self, symbol: &str) -> anyhow::Result<Vec<OiPoint>> {
        parse_open_interest_hist(
            &self
                .get(
                    "/futures/data/openInterestHist",
                    &[("symbol", symbol), ("period", "1h"), ("limit", "25")],
                )
                .await?,
        )
    }

    /// Settled funding rates with funding time at or after `start_ms`,
    /// oldest first, at most 1000 per call.
    pub async fn funding_rates(
        &self,
        symbol: &str,
        start_ms: i64,
    ) -> anyhow::Result<Vec<FundingPoint>> {
        let start = start_ms.to_string();
        parse_funding_rates(
            &self
                .get(
                    "/fapi/v1/fundingRate",
                    &[
                        ("symbol", symbol),
                        ("startTime", start.as_str()),
                        ("limit", "1000"),
                    ],
                )
                .await?,
        )
    }

    pub async fn depth(&self, symbol: &str) -> anyhow::Result<(Vec<Level>, Vec<Level>)> {
        let body = self
            .get("/fapi/v1/depth", &[("symbol", symbol), ("limit", "20")])
            .await?;
        parse_depth(&body)
    }
}

/// GET `base_url + path` and return the body, failing on non-2xx. Shared with
/// the spot depth call.
pub async fn get_text(
    http: &reqwest::Client,
    base_url: &str,
    path: &str,
    query: &[(&str, &str)],
) -> anyhow::Result<String> {
    let response = http
        .get(format!("{}{path}", base_url.trim_end_matches('/')))
        .query(query)
        .send()
        .await
        .with_context(|| format!("request {path}"))?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        bail!("{path}: HTTP {status}: {body}");
    }
    Ok(body)
}

fn decimal(s: &str) -> anyhow::Result<Decimal> {
    Decimal::from_str(s).with_context(|| format!("not a decimal: {s:?}"))
}

fn millis(ms: i64) -> anyhow::Result<DateTime<Utc>> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .with_context(|| format!("bad timestamp {ms}"))
}

#[derive(Deserialize)]
struct RawExchangeInfo {
    symbols: Vec<RawSymbol>,
}

#[derive(Deserialize)]
struct RawSymbol {
    symbol: String,
    status: String,
    #[serde(rename = "contractType")]
    contract_type: String,
    #[serde(rename = "quoteAsset")]
    quote_asset: String,
    #[serde(default)]
    filters: Vec<serde_json::Value>,
}

impl RawSymbol {
    fn filter_value(&self, filter_type: &str, key: &str) -> Option<Decimal> {
        self.filters
            .iter()
            .find(|f| f["filterType"] == filter_type)
            .and_then(|f| f[key].as_str())
            .and_then(|s| Decimal::from_str(s).ok())
    }
}

/// Maps each of `bases` to its trading USDT perpetual: `{BASE}USDT`, else
/// `1000{BASE}USDT`, else `1000000{BASE}USDT`. Bases without one are absent.
pub fn parse_exchange_info(body: &str, bases: &[String]) -> anyhow::Result<Vec<Contract>> {
    let info: RawExchangeInfo = serde_json::from_str(body).context("parse exchangeInfo")?;
    let live = |name: &str| {
        info.symbols.iter().find(|s| {
            s.symbol == name
                && s.status == "TRADING"
                && s.contract_type == "PERPETUAL"
                && s.quote_asset == "USDT"
        })
    };
    let mut contracts = Vec::new();
    for base in bases {
        for (prefix, multiplier) in [("", 1), ("1000", 1_000), ("1000000", 1_000_000)] {
            if let Some(s) = live(&format!("{prefix}{base}USDT")) {
                contracts.push(Contract {
                    base: base.clone(),
                    symbol: s.symbol.clone(),
                    multiplier,
                    tick_size: s.filter_value("PRICE_FILTER", "tickSize"),
                    step_size: s.filter_value("LOT_SIZE", "stepSize"),
                    min_notional: s.filter_value("MIN_NOTIONAL", "notional"),
                });
                break;
            }
        }
    }
    Ok(contracts)
}

#[derive(Deserialize)]
struct RawPremium {
    #[serde(rename = "markPrice")]
    mark_price: String,
    #[serde(rename = "indexPrice")]
    index_price: String,
    #[serde(rename = "lastFundingRate", default)]
    last_funding_rate: Option<String>,
    #[serde(rename = "nextFundingTime", default)]
    next_funding_time: Option<i64>,
}

pub fn parse_premium(body: &str) -> anyhow::Result<Premium> {
    let raw: RawPremium = serde_json::from_str(body).context("parse premiumIndex")?;
    Ok(Premium {
        mark_price: decimal(&raw.mark_price)?,
        index_price: decimal(&raw.index_price)?,
        funding_rate: match raw.last_funding_rate.as_deref() {
            Some(s) if !s.is_empty() => Some(decimal(s)?),
            _ => None,
        },
        next_funding_at: match raw.next_funding_time {
            Some(ms) if ms > 0 => Some(millis(ms)?),
            _ => None,
        },
    })
}

#[derive(Deserialize)]
struct RawOpenInterest {
    #[serde(rename = "openInterest")]
    open_interest: String,
}

pub fn parse_open_interest(body: &str) -> anyhow::Result<Decimal> {
    let raw: RawOpenInterest = serde_json::from_str(body).context("parse openInterest")?;
    decimal(&raw.open_interest)
}

#[derive(Deserialize)]
struct RawOiHist {
    #[serde(rename = "sumOpenInterestValue")]
    value: String,
    timestamp: i64,
}

/// History points sorted oldest first.
pub fn parse_open_interest_hist(body: &str) -> anyhow::Result<Vec<OiPoint>> {
    let rows: Vec<RawOiHist> = serde_json::from_str(body).context("parse openInterestHist")?;
    let mut points = rows
        .into_iter()
        .map(|r| {
            Ok(OiPoint {
                at: millis(r.timestamp)?,
                value_usdt: decimal(&r.value)?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    points.sort_by_key(|p| p.at);
    Ok(points)
}

/// The history value about 24h before the newest point, within 30 minutes of
/// the target; None when the history does not reach back that far.
pub fn value_24h_before_newest(points: &[OiPoint]) -> Option<Decimal> {
    let newest = points.iter().map(|p| p.at).max()?;
    let target = newest - chrono::Duration::hours(24);
    points
        .iter()
        .min_by_key(|p| (p.at - target).num_seconds().abs())
        .filter(|p| (p.at - target).num_seconds().abs() <= 30 * 60)
        .map(|p| p.value_usdt)
}

#[derive(Deserialize)]
struct RawFunding {
    #[serde(rename = "fundingTime")]
    funding_time: i64,
    #[serde(rename = "fundingRate")]
    funding_rate: String,
}

/// Funding history sorted oldest first.
pub fn parse_funding_rates(body: &str) -> anyhow::Result<Vec<FundingPoint>> {
    let rows: Vec<RawFunding> = serde_json::from_str(body).context("parse fundingRate")?;
    let mut points = rows
        .into_iter()
        .map(|r| {
            Ok(FundingPoint {
                at: millis(r.funding_time)?,
                rate: decimal(&r.funding_rate)?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    points.sort_by_key(|p| p.at);
    Ok(points)
}

#[derive(Deserialize)]
struct RawDepth {
    bids: Vec<(String, String)>,
    asks: Vec<(String, String)>,
}

/// Parses a depth snapshot (spot or futures) into best-first (bids, asks).
pub fn parse_depth(body: &str) -> anyhow::Result<(Vec<Level>, Vec<Level>)> {
    let raw: RawDepth = serde_json::from_str(body).context("parse depth")?;
    let levels = |rows: Vec<(String, String)>| {
        rows.into_iter()
            .map(|(p, q)| Ok((decimal(&p)?, decimal(&q)?)))
            .collect::<anyhow::Result<Vec<Level>>>()
    };
    Ok((levels(raw.bids)?, levels(raw.asks)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    const EXCHANGE_INFO: &str = r#"{"symbols":[
      {"symbol":"BTCUSDT","status":"TRADING","contractType":"PERPETUAL","quoteAsset":"USDT","filters":[
        {"filterType":"PRICE_FILTER","tickSize":"0.10","minPrice":"261.10","maxPrice":"809484"},
        {"filterType":"LOT_SIZE","stepSize":"0.001","minQty":"0.001","maxQty":"1000"},
        {"filterType":"MIN_NOTIONAL","notional":"100"}]},
      {"symbol":"1000PEPEUSDT","status":"TRADING","contractType":"PERPETUAL","quoteAsset":"USDT","filters":[
        {"filterType":"PRICE_FILTER","tickSize":"0.0000010"},
        {"filterType":"LOT_SIZE","stepSize":"1"},
        {"filterType":"MIN_NOTIONAL","notional":"5"}]},
      {"symbol":"PEPEUSDT","status":"BREAK","contractType":"PERPETUAL","quoteAsset":"USDT","filters":[]},
      {"symbol":"ETHUSDT_260327","status":"TRADING","contractType":"CURRENT_QUARTER","quoteAsset":"USDT","filters":[]},
      {"symbol":"1000000MOGUSDT","status":"TRADING","contractType":"PERPETUAL","quoteAsset":"USDT","filters":[]}
    ]}"#;

    #[test]
    fn maps_bases_to_perpetuals() {
        let bases: Vec<String> = ["BTC", "PEPE", "MOG", "ETH", "NOPE"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let contracts = parse_exchange_info(EXCHANGE_INFO, &bases).unwrap();
        let names: Vec<_> = contracts.iter().map(|c| c.symbol.as_str()).collect();
        // ETH has only a quarterly, NOPE has nothing: no rows.
        assert_eq!(names, ["BTCUSDT", "1000PEPEUSDT", "1000000MOGUSDT"]);

        let btc = &contracts[0];
        assert_eq!(btc.multiplier, 1);
        assert_eq!(btc.tick_size, Some(dec!(0.10)));
        assert_eq!(btc.step_size, Some(dec!(0.001)));
        assert_eq!(btc.min_notional, Some(dec!(100)));

        let pepe = &contracts[1];
        assert_eq!(pepe.base, "PEPE");
        assert_eq!(pepe.multiplier, 1000);
        assert_eq!(pepe.min_notional, Some(dec!(5)));
        assert_eq!(contracts[2].multiplier, 1_000_000);
        assert_eq!(contracts[2].tick_size, None);
    }

    #[test]
    fn parses_premium_index() {
        let body = r#"{"symbol":"BTCUSDT","markPrice":"67123.45000000","indexPrice":"67120.10000000",
          "estimatedSettlePrice":"67100","lastFundingRate":"0.00010000","interestRate":"0.0001",
          "nextFundingTime":1767225600000,"time":1767200000000}"#;
        let p = parse_premium(body).unwrap();
        assert_eq!(p.mark_price, dec!(67123.45));
        assert_eq!(p.index_price, dec!(67120.1));
        assert_eq!(p.funding_rate, Some(dec!(0.0001)));
        assert_eq!(
            p.next_funding_at,
            Some(Utc.timestamp_millis_opt(1_767_225_600_000).unwrap())
        );
    }

    #[test]
    fn parses_open_interest() {
        let body = r#"{"openInterest":"10659.509","symbol":"BTCUSDT","time":1767200000000}"#;
        assert_eq!(parse_open_interest(body).unwrap(), dec!(10659.509));
    }

    fn hist(count: i64) -> String {
        let rows: Vec<String> = (0..count)
            .map(|i| {
                format!(
                    r#"{{"symbol":"BTCUSDT","sumOpenInterest":"1","sumOpenInterestValue":"{}","timestamp":{}}}"#,
                    1000 + i,
                    1_767_000_000_000i64 + i * 3_600_000
                )
            })
            .collect();
        format!("[{}]", rows.join(","))
    }

    #[test]
    fn open_interest_hist_picks_the_24h_old_entry() {
        let points = parse_open_interest_hist(&hist(25)).unwrap();
        assert_eq!(points.len(), 25);
        assert_eq!(points[24].value_usdt, dec!(1024));
        assert_eq!(value_24h_before_newest(&points), Some(dec!(1000)));
    }

    #[test]
    fn open_interest_hist_short_history_is_none() {
        let points = parse_open_interest_hist(&hist(10)).unwrap();
        assert_eq!(value_24h_before_newest(&points), None);
        assert_eq!(value_24h_before_newest(&[]), None);
    }

    #[test]
    fn parses_funding_rates_oldest_first() {
        let body = r#"[
          {"symbol":"BTCUSDT","fundingTime":1767254400003,"fundingRate":"-0.00002500","markPrice":"67000.1"},
          {"symbol":"BTCUSDT","fundingTime":1767225600000,"fundingRate":"0.00010000","markPrice":"66900"}]"#;
        let points = parse_funding_rates(body).unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].rate, dec!(0.0001));
        assert_eq!(
            points[0].at,
            Utc.timestamp_millis_opt(1_767_225_600_000).unwrap()
        );
        assert_eq!(points[1].rate, dec!(-0.000025));
        assert!(parse_funding_rates("[]").unwrap().is_empty());
        assert!(parse_funding_rates(r#"[{"fundingTime":1,"fundingRate":"x"}]"#).is_err());
    }

    #[test]
    fn parses_depth() {
        let body =
            r#"{"lastUpdateId":1,"bids":[["99.5","2"],["99.0","3.5"]],"asks":[["100.5","1.25"]]}"#;
        let (bids, asks) = parse_depth(body).unwrap();
        assert_eq!(bids, [(dec!(99.5), dec!(2)), (dec!(99.0), dec!(3.5))]);
        assert_eq!(asks, [(dec!(100.5), dec!(1.25))]);
    }
}
