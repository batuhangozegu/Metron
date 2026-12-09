//! `IdeasService`: serves the active trade ideas, and with an account
//! context previews each one (size, safe leverage, rule checks) through the
//! same code as `RiskService.Check`.

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use rust_decimal::Decimal;
use serde_json::Value;
use sqlx::PgPool;
use tonic::{Request, Response, Status};

use super::leverage::{self, Selection};
use super::store::{self, StoredIdea, StoredRun};
use crate::market::classify::CoinClass;
use crate::pb::{self, ideas_service_server::IdeasService};
use crate::risk::grpc::{activity_from_pb, check_response, invalid, profile_from_pb};
use crate::risk::{
    AccountMarket, Activity, Input, Market, Profile, QUANTITY_STEP, Side, calculate, parse_decimal,
    parse_nonnegative_decimal, validate_symbol,
};

pub struct Service {
    pub pool: PgPool,
    pub config: crate::market::Config,
}

/// The authenticated owner's account state, parsed and validated.
#[derive(Debug, Clone)]
pub struct Account {
    pub equity: Decimal,
    pub profile: Profile,
    pub activity: Activity,
    /// Open spot entry notional per coin class name.
    pub class_holdings: BTreeMap<String, Decimal>,
}

fn account_from_pb(account: pb::IdeaAccount) -> Result<Account, Status> {
    let mut class_holdings = BTreeMap::new();
    for (class, value) in account.class_holdings {
        let value = parse_nonnegative_decimal(&value, "class_holdings").map_err(invalid)?;
        class_holdings.insert(class, value);
    }
    Ok(Account {
        equity: parse_decimal(&account.account_equity, "account_equity").map_err(invalid)?,
        profile: profile_from_pb(account.risk_profile.unwrap_or_default())?,
        activity: activity_from_pb(account.activity.unwrap_or_default())?,
        class_holdings,
    })
}

const HALT_EN: &str = "Retreat-to-Cash regime: BTC volatility is in its top 8% and price is below a falling 50-day EMA; spot long ideas are paused.";
const HALT_TR: &str = "Nakde Çekilme rejimi: BTC volatilitesi en yüksek %8'lik dilimde ve fiyat düşen 50 günlük EMA'nın altında; spot long fikirleri duraklatıldı.";

fn json_string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The BTC backdrop from the latest run; all-empty before the first run.
pub fn backdrop_from_run(run: Option<&StoredRun>) -> pb::MarketBackdrop {
    let Some(run) = run else {
        return pb::MarketBackdrop::default();
    };
    let backdrop = run.summary.get("backdrop").cloned().unwrap_or(Value::Null);
    let halted = run.spot_longs_halted;
    pb::MarketBackdrop {
        spot_longs_halted: halted,
        btc_atr_percentile: json_string(&backdrop, "btc_atr_percentile"),
        btc_close: json_string(&backdrop, "btc_close"),
        btc_ema50: json_string(&backdrop, "btc_ema50"),
        btc_ema50_falling: backdrop
            .get("btc_ema50_falling")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        message_en: if halted {
            HALT_EN.into()
        } else {
            String::new()
        },
        message_tr: if halted {
            HALT_TR.into()
        } else {
            String::new()
        },
    }
}

/// The tallies of one market from the latest run.
pub fn run_summary_from_run(run: &StoredRun, market: AccountMarket) -> Option<pb::RunSummary> {
    let summary = run.summary.get(market.as_str())?;
    let count = |key: &str| {
        summary
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0)
    };
    let vetoed = summary
        .get("vetoed")
        .and_then(Value::as_object)
        .map(|gates| {
            gates
                .iter()
                .filter_map(|(gate, n)| Some((gate.clone(), u32::try_from(n.as_u64()?).ok()?)))
                .collect()
        })
        .unwrap_or_default();
    Some(pb::RunSummary {
        evaluated: count("evaluated"),
        published: count("published"),
        refreshed: count("refreshed"),
        below_threshold: count("below_threshold"),
        suppressed_by_regime: count("suppressed_by_regime"),
        vetoed,
    })
}

fn reasons_from_json(reasons: &Value) -> Vec<pb::IdeaReason> {
    let number = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0)
    };
    reasons
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|r| pb::IdeaReason {
                    factor_id: json_string(r, "factor_id"),
                    score: number(r, "score"),
                    max_score: number(r, "max_score"),
                    metrics: r
                        .get("metrics")
                        .and_then(Value::as_object)
                        .map(|m| {
                            m.iter()
                                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                                .collect()
                        })
                        .unwrap_or_default(),
                    message_en: json_string(r, "message_en"),
                    message_tr: json_string(r, "message_tr"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn dec(value: Decimal) -> String {
    crate::risk::grpc::decimal(value)
}

/// The account-independent part of an idea.
pub fn idea_to_pb(idea: &StoredIdea) -> pb::Idea {
    pb::Idea {
        id: idea.id.clone(),
        symbol: idea.symbol.clone(),
        market: idea.market.clone(),
        side: idea.side.clone(),
        strategy_id: idea.strategy_id.clone(),
        raw_score: u32::try_from(idea.raw_score).unwrap_or(0),
        confidence_tier: if idea.calibrated_win_prob_low.is_some() {
            "calibrated"
        } else {
            "unverified"
        }
        .into(),
        calibrated_win_prob_low: idea.calibrated_win_prob_low.map(dec).unwrap_or_default(),
        regime: idea.regime.clone(),
        setup: idea.setup.clone(),
        coin_class: idea.coin_class.clone(),
        reference_entry: dec(idea.reference_entry),
        atr: dec(idea.atr),
        stop_price: dec(idea.stop_price),
        target_price: dec(idea.target_price),
        max_safe_leverage: u32::try_from(idea.max_safe_leverage).unwrap_or(1),
        reasons: reasons_from_json(&idea.reasons),
        published_at: idea.published_at.to_rfc3339(),
        expires_at: idea.expires_at.to_rfc3339(),
        last_seen_at: idea.last_seen_at.to_rfc3339(),
        last_raw_score: u32::try_from(idea.last_raw_score).unwrap_or(0),
        ..Default::default()
    }
}

fn selection_to_pb(selection: &Selection) -> pb::LeverageSelection {
    pb::LeverageSelection {
        recommended: selection.recommended,
        l_min: selection.l_min,
        l_safe: selection.l_safe,
        l_liquidation: selection.l_liquidation,
        l_class: selection.l_class,
        slot_exceeded: selection.slot_exceeded,
        note_en: selection.note_en.clone(),
        note_tr: selection.note_tr.clone(),
    }
}

/// The account-specific fields of one idea.
#[derive(Debug, Clone, Default)]
pub struct Enrichment {
    pub preview_entry: Decimal,
    pub actionable: bool,
    pub leverage: Option<pb::LeverageSelection>,
    pub check: Option<pb::CheckResponse>,
}

/// Arguments of the leverage selector: notional, equity, position slots,
/// stop distance as a fraction of entry, side and class.
pub type Selector<'a> = &'a dyn Fn(Decimal, Decimal, u32, Decimal, Side, CoinClass) -> Selection;

fn parse_class(value: &str) -> Option<CoinClass> {
    store::parse_class(value)
}

fn parse_side(value: &str) -> Option<Side> {
    match value {
        "long" => Some(Side::Long),
        "short" => Some(Side::Short),
        _ => None,
    }
}

/// Previews one idea for an account: the entry is the live price when it
/// parses, else the idea's reference entry. Never fails; anything that cannot
/// be sized makes the idea non-actionable without a check.
pub fn enrich(
    idea: &StoredIdea,
    market: AccountMarket,
    account: &Account,
    live_prices: &HashMap<String, String>,
    select: Selector<'_>,
) -> Enrichment {
    let entry = live_prices
        .get(&idea.symbol)
        .and_then(|price| parse_decimal(price, "live_price").ok())
        .unwrap_or(idea.reference_entry);
    let mut result = Enrichment {
        preview_entry: entry,
        ..Default::default()
    };
    let (Some(side), Some(class)) = (parse_side(&idea.side), parse_class(&idea.coin_class)) else {
        return result;
    };
    let (stop, target) = (idea.stop_price, idea.target_price);
    result.actionable = match side {
        Side::Long => stop < entry && entry < target,
        Side::Short => target < entry && entry < stop,
    };
    if !result.actionable {
        return result;
    }
    let input = |leverage: Option<u32>| Input {
        account_market: market,
        leverage,
        current_class_holding: account
            .class_holdings
            .get(class.as_str())
            .copied()
            .unwrap_or(Decimal::ZERO),
        activity: account.activity.clone(),
        symbol: idea.symbol.clone(),
        side,
        entry,
        manual_stop: Some(stop),
        equity: account.equity,
        profile: account.profile.clone(),
    };
    let sized = |leverage: Option<u32>| {
        let input = input(leverage);
        calculate(
            &input,
            Market {
                class,
                atr: idea.atr,
                quantity_step: QUANTITY_STEP,
            },
        )
        .map(|output| (input, output))
    };
    let first = sized(match market {
        AccountMarket::Spot => None,
        AccountMarket::Futures => Some(1),
    });
    let Ok((mut input, mut output)) = first else {
        result.actionable = false;
        return result;
    };
    if market == AccountMarket::Futures {
        let Some(distance) = entry.checked_sub(stop).map(|d| d.abs()) else {
            result.actionable = false;
            return result;
        };
        let Some(fraction) = distance.checked_div(entry) else {
            result.actionable = false;
            return result;
        };
        let selection = select(
            output.notional,
            account.equity,
            account.profile.max_open_positions,
            fraction,
            side,
            class,
        );
        let Ok(resized) = sized(Some(selection.recommended)) else {
            result.actionable = false;
            return result;
        };
        (input, output) = resized;
        result.leverage = Some(selection_to_pb(&selection));
    }
    result.check = Some(check_response(
        &input,
        class,
        idea.atr,
        output,
        idea.last_seen_at,
    ));
    result
}

fn apply(idea: &StoredIdea, enrichment: Enrichment) -> pb::Idea {
    let mut out = idea_to_pb(idea);
    out.preview_entry = dec(enrichment.preview_entry);
    out.actionable = enrichment.actionable;
    out.leverage = enrichment.leverage;
    out.check = enrichment.check;
    out
}

fn production_selector(
    notional: Decimal,
    equity: Decimal,
    slots: u32,
    distance: Decimal,
    side: Side,
    class: CoinClass,
) -> Selection {
    leverage::select(notional, equity, slots, distance, side, class, None)
}

#[tonic::async_trait]
impl IdeasService for Service {
    async fn list_ideas(
        &self,
        request: Request<pb::ListIdeasRequest>,
    ) -> Result<Response<pb::ListIdeasResponse>, Status> {
        let request = request.into_inner();
        let market = match request.market.as_str() {
            "spot" => AccountMarket::Spot,
            "futures" => AccountMarket::Futures,
            _ => return Err(invalid(crate::risk::Error::InvalidMarket)),
        };
        if let Some(symbol) = &request.symbol {
            validate_symbol(symbol).map_err(invalid)?;
        }
        let account = request.account.map(account_from_pb).transpose()?;

        let unavailable = |_: sqlx::Error| Status::unavailable("ideas_unavailable");
        let stored = store::list_active(
            &self.pool,
            market.as_str(),
            request.symbol.as_deref(),
            Utc::now(),
        )
        .await
        .map_err(unavailable)?;
        let run = store::latest_run(&self.pool).await.map_err(unavailable)?;

        let ideas = stored
            .iter()
            .map(|idea| match &account {
                Some(account) => apply(
                    idea,
                    enrich(
                        idea,
                        market,
                        account,
                        &request.live_prices,
                        &production_selector,
                    ),
                ),
                None => idea_to_pb(idea),
            })
            .collect();
        Ok(Response::new(pb::ListIdeasResponse {
            ideas,
            backdrop: Some(backdrop_from_run(run.as_ref())),
            last_run_at: run
                .as_ref()
                .map(|r| r.run_at.to_rfc3339())
                .unwrap_or_default(),
            last_run: run.as_ref().and_then(|r| run_summary_from_run(r, market)),
        }))
    }

    async fn get_scorecard(
        &self,
        request: Request<pb::GetScorecardRequest>,
    ) -> Result<Response<pb::GetScorecardResponse>, Status> {
        super::calibration::scorecard(&self.pool, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn run_backtest(
        &self,
        request: Request<pb::RunBacktestRequest>,
    ) -> Result<Response<pb::RunBacktestResponse>, Status> {
        super::backtest::run_manual(&self.config, &self.pool, request.into_inner())
            .await
            .map(|run| Response::new(pb::RunBacktestResponse { run: Some(run) }))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use chrono::{DateTime, TimeZone};
    use rust_decimal::dec;
    use serde_json::json;

    use super::*;

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap()
    }

    fn idea(side: &str) -> StoredIdea {
        let long = side == "long";
        StoredIdea {
            id: "0b0e7f4e-0000-4000-8000-000000000001".into(),
            symbol: "BTCUSDT".into(),
            market: "spot".into(),
            side: side.into(),
            strategy_id: "mtf_structural_v1".into(),
            raw_score: 72,
            regime: "healthy_trend".into(),
            setup: "pullback".into(),
            coin_class: "core".into(),
            reference_entry: dec!(100),
            atr: dec!(2),
            stop_price: if long { dec!(97) } else { dec!(103) },
            target_price: if long { dec!(106) } else { dec!(94) },
            max_safe_leverage: 1,
            reasons: json!([{
                "factor_id": "mtf_trend", "score": 30, "max_score": 35,
                "metrics": {"adx": "28"}, "message_en": "Up.", "message_tr": "Yukarı."
            }]),
            published_at: at(),
            expires_at: at() + chrono::Duration::hours(48),
            last_seen_at: at() + chrono::Duration::hours(1),
            last_raw_score: 75,
            calibrated_win_prob_low: None,
        }
    }

    fn account() -> Account {
        Account {
            equity: dec!(10000),
            profile: Profile::default(),
            activity: Activity::default(),
            class_holdings: BTreeMap::new(),
        }
    }

    fn no_select(_: Decimal, _: Decimal, _: u32, _: Decimal, _: Side, _: CoinClass) -> Selection {
        unreachable!("spot never selects leverage")
    }

    fn prices(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn idea_maps_to_the_wire() {
        let wire = idea_to_pb(&idea("long"));
        assert_eq!(wire.confidence_tier, "unverified");
        assert_eq!(wire.calibrated_win_prob_low, "");
        assert_eq!(wire.raw_score, 72);
        assert_eq!(wire.last_raw_score, 75);
        assert_eq!(wire.stop_price, "97");
        assert_eq!(wire.target_price, "106");
        assert_eq!(wire.published_at, "2026-12-08T12:00:00+00:00");
        assert_eq!(wire.expires_at, "2026-12-10T12:00:00+00:00");
        assert_eq!(wire.last_seen_at, "2026-12-08T13:00:00+00:00");
        assert_eq!(wire.reasons.len(), 1);
        assert_eq!(wire.reasons[0].factor_id, "mtf_trend");
        assert_eq!(wire.reasons[0].metrics["adx"], "28");
        assert_eq!(wire.reasons[0].message_tr, "Yukarı.");
        assert!(wire.check.is_none() && wire.leverage.is_none());
    }

    #[test]
    fn calibrated_idea_carries_its_wilson_bound() {
        let mut calibrated = idea("long");
        calibrated.calibrated_win_prob_low = Some(dec!(0.6269));
        let wire = idea_to_pb(&calibrated);
        assert_eq!(wire.confidence_tier, "calibrated");
        assert_eq!(wire.calibrated_win_prob_low, "0.6269");
    }

    #[test]
    fn spot_preview_sizes_at_the_live_price() {
        let live = prices(&[("BTCUSDT", "100")]);
        let e = enrich(
            &idea("long"),
            AccountMarket::Spot,
            &account(),
            &live,
            &no_select,
        );
        assert!(e.actionable);
        assert_eq!(e.preview_entry, dec!(100));
        assert!(e.leverage.is_none());
        let check = e.check.unwrap();
        // Risk 2% of 10000 = 200 over a stop distance of 3: 66.66666666 units.
        assert_eq!(check.risk_amount, "200");
        assert_eq!(check.stop, "97");
        assert_eq!(check.target_price, "106");
        assert_eq!(check.position_size, "66.66666666");
        assert_eq!(check.notional, "6666.666666");
        assert_eq!(check.market, "spot");
        assert_eq!(check.leverage, 1);
        assert_eq!(check.market_updated_at, "2026-12-08T13:00:00+00:00");
    }

    #[test]
    fn spot_preview_counts_the_class_holding() {
        let mut acct = account();
        acct.class_holdings.insert("core".into(), dec!(1000));
        let with = enrich(
            &idea("long"),
            AccountMarket::Spot,
            &acct,
            &HashMap::new(),
            &no_select,
        )
        .check
        .unwrap();
        let without = enrich(
            &idea("long"),
            AccountMarket::Spot,
            &account(),
            &HashMap::new(),
            &no_select,
        )
        .check
        .unwrap();
        assert_ne!(
            serde_json::to_string(&with.checks.iter().map(|c| &c.values).collect::<Vec<_>>())
                .unwrap(),
            serde_json::to_string(&without.checks.iter().map(|c| &c.values).collect::<Vec<_>>())
                .unwrap()
        );
    }

    #[test]
    fn futures_preview_selects_leverage_then_recomputes_with_it() {
        let seen = RefCell::new(None);
        let select = |notional: Decimal,
                      equity: Decimal,
                      slots: u32,
                      distance: Decimal,
                      side: Side,
                      class: CoinClass| {
            *seen.borrow_mut() = Some((notional, equity, slots, distance, side, class));
            Selection {
                recommended: 4,
                l_min: 3,
                l_safe: 6,
                l_liquidation: 9,
                l_class: 10,
                slot_exceeded: false,
                note_en: "ok".into(),
                note_tr: "tamam".into(),
            }
        };
        let live = prices(&[("BTCUSDT", "100")]);
        let e = enrich(
            &idea("long"),
            AccountMarket::Futures,
            &account(),
            &live,
            &select,
        );
        assert!(e.actionable);
        assert_eq!(
            seen.into_inner(),
            Some((
                dec!(6666.666666),
                dec!(10000),
                5,
                dec!(0.03),
                Side::Long,
                CoinClass::Core
            ))
        );
        let lev = e.leverage.unwrap();
        assert_eq!((lev.recommended, lev.l_min, lev.l_safe), (4, 3, 6));
        assert_eq!((lev.l_liquidation, lev.l_class), (9, 10));
        assert_eq!(lev.note_tr, "tamam");
        let check = e.check.unwrap();
        assert_eq!(check.market, "futures");
        assert_eq!(check.leverage, 4);
        assert_eq!(check.notional, "6666.666666");
        assert_eq!(check.initial_margin.as_deref(), Some("1666.6666665"));
        assert_eq!(check.max_position_percent, "");
    }

    #[test]
    fn short_idea_is_actionable_between_target_and_stop() {
        let select = |_: Decimal, _: Decimal, _: u32, _: Decimal, side: Side, _: CoinClass| {
            assert_eq!(side, Side::Short);
            Selection {
                recommended: 2,
                l_min: 1,
                l_safe: 5,
                l_liquidation: 8,
                l_class: 10,
                slot_exceeded: false,
                note_en: String::new(),
                note_tr: String::new(),
            }
        };
        let e = enrich(
            &idea("short"),
            AccountMarket::Futures,
            &account(),
            &prices(&[("BTCUSDT", "101")]),
            &select,
        );
        assert!(e.actionable);
        assert_eq!(e.check.unwrap().side, "short");
    }

    #[test]
    fn price_beyond_the_stop_or_target_is_not_actionable() {
        for price in ["96", "97", "106", "120"] {
            let e = enrich(
                &idea("long"),
                AccountMarket::Spot,
                &account(),
                &prices(&[("BTCUSDT", price)]),
                &no_select,
            );
            assert!(!e.actionable, "{price}");
            assert!(e.check.is_none() && e.leverage.is_none());
            assert_eq!(e.preview_entry, price.parse::<Decimal>().unwrap());
        }
        let short = enrich(
            &idea("short"),
            AccountMarket::Spot,
            &account(),
            &prices(&[("BTCUSDT", "104")]),
            &no_select,
        );
        assert!(!short.actionable);
    }

    #[test]
    fn bad_live_price_falls_back_to_the_reference_entry() {
        for price in ["abc", "0", "-5", "1e3", "", "1.123456789"] {
            let e = enrich(
                &idea("long"),
                AccountMarket::Spot,
                &account(),
                &prices(&[("BTCUSDT", price)]),
                &no_select,
            );
            assert_eq!(e.preview_entry, dec!(100), "{price:?}");
            assert!(e.actionable);
        }
        let other = enrich(
            &idea("long"),
            AccountMarket::Spot,
            &account(),
            &prices(&[("ETHUSDT", "50")]),
            &no_select,
        );
        assert_eq!(other.preview_entry, dec!(100));
    }

    #[test]
    fn a_calculation_error_only_drops_this_idea() {
        let mut acct = account();
        acct.profile.max_open_positions = 0;
        let e = enrich(
            &idea("long"),
            AccountMarket::Spot,
            &acct,
            &HashMap::new(),
            &no_select,
        );
        assert!(!e.actionable);
        assert!(e.check.is_none());
        assert_eq!(e.preview_entry, dec!(100));
        let mut stable = idea("long");
        stable.coin_class = "stable".into();
        let e = enrich(
            &stable,
            AccountMarket::Spot,
            &account(),
            &HashMap::new(),
            &no_select,
        );
        assert!(!e.actionable);
    }

    fn run(halted: bool) -> StoredRun {
        StoredRun {
            run_at: at(),
            spot_longs_halted: halted,
            btc_atr_percentile: Some(dec!(93.5)),
            summary: json!({
                "spot": {"evaluated": 8, "published": 2, "refreshed": 1, "below_threshold": 3,
                         "suppressed_by_regime": 1, "vetoed": {"liquidity": 1}},
                "futures": {"evaluated": 12, "published": 0, "refreshed": 0,
                            "below_threshold": 0, "suppressed_by_regime": 0, "vetoed": {}},
                "backdrop": {"btc_close": "90000", "btc_ema50": "95000",
                             "btc_ema50_falling": true, "btc_atr_percentile": "93.5",
                             "spot_longs_halted": halted}
            }),
        }
    }

    #[test]
    fn backdrop_and_summary_come_from_the_last_run() {
        let halted = backdrop_from_run(Some(&run(true)));
        assert!(halted.spot_longs_halted);
        assert_eq!(halted.btc_close, "90000");
        assert_eq!(halted.btc_ema50, "95000");
        assert_eq!(halted.btc_atr_percentile, "93.5");
        assert!(halted.btc_ema50_falling);
        assert!(halted.message_en.starts_with("Retreat-to-Cash regime"));
        assert!(halted.message_tr.starts_with("Nakde Çekilme rejimi"));
        let calm = backdrop_from_run(Some(&run(false)));
        assert!(calm.message_en.is_empty() && calm.message_tr.is_empty());
        assert_eq!(backdrop_from_run(None), pb::MarketBackdrop::default());

        let spot = run_summary_from_run(&run(false), AccountMarket::Spot).unwrap();
        assert_eq!((spot.evaluated, spot.published, spot.refreshed), (8, 2, 1));
        assert_eq!((spot.below_threshold, spot.suppressed_by_regime), (3, 1));
        assert_eq!(spot.vetoed["liquidity"], 1);
        let futures = run_summary_from_run(&run(false), AccountMarket::Futures).unwrap();
        assert_eq!(futures.evaluated, 12);
        assert!(futures.vetoed.is_empty());
    }

    fn lazy_service() -> Service {
        Service {
            pool: sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://u:p@127.0.0.1:1/none")
                .unwrap(),
            config: crate::market::Config {
                database_url: "postgres://u:p@127.0.0.1:1/none".into(),
                redis_url: String::new(),
                rest_url: String::new(),
                ws_url: String::new(),
                futures_rest_url: String::new(),
                base_assets: vec!["BTC".into()],
                sync_every: std::time::Duration::from_secs(60),
                large_cap_min_daily_volume: Decimal::ZERO,
            },
        }
    }

    #[tokio::test]
    async fn bad_market_and_symbol_are_rejected_before_the_database() {
        let service = lazy_service();
        let bad_market = service
            .list_ideas(Request::new(pb::ListIdeasRequest {
                market: "margin".into(),
                ..Default::default()
            }))
            .await
            .unwrap_err();
        assert_eq!(bad_market.code(), tonic::Code::InvalidArgument);
        assert_eq!(bad_market.message(), "invalid_market");
        let bad_symbol = service
            .list_ideas(Request::new(pb::ListIdeasRequest {
                market: "spot".into(),
                symbol: Some("btcusdt".into()),
                ..Default::default()
            }))
            .await
            .unwrap_err();
        assert_eq!(bad_symbol.code(), tonic::Code::InvalidArgument);
        assert_eq!(bad_symbol.message(), "invalid_symbol");
    }

    #[test]
    fn account_parsing_rejects_bad_equity() {
        let bad = pb::IdeaAccount {
            account_equity: "ten".into(),
            ..Default::default()
        };
        assert_eq!(
            account_from_pb(bad).unwrap_err().code(),
            tonic::Code::InvalidArgument
        );
        let good = pb::IdeaAccount {
            account_equity: "10000".into(),
            class_holdings: HashMap::from([("core".to_owned(), "250.5".to_owned())]),
            ..Default::default()
        };
        let parsed = account_from_pb(good).unwrap();
        assert_eq!(parsed.class_holdings["core"], dec!(250.5));
        assert_eq!(parsed.profile.max_open_positions, 5);
    }
}
