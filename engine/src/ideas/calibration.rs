//! Honest outcome statistics and Wilson calibration (docs/INTELLIGENCE.md
//! 4.5 and 6), shared by the live scorecard and the backtester.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;
use tonic::Status;

use super::resolver::Outcome;
use crate::pb;

/// A score tier needs this many resolved ideas before it is "calibrated".
pub const MIN_CALIBRATION_SAMPLES: u32 = 30;

/// One resolved idea or simulated trade.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Trade {
    pub outcome: Outcome,
    pub net_r: Decimal,
    pub mfe_r: Decimal,
    pub mae_r: Decimal,
    pub raw_score: u32,
    pub coin_class: String,
    pub resolved_at: DateTime<Utc>,
}

/// See `pb::OutcomeStats` for the meaning of each field. A win is
/// net_r > 0. None where undefined.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Stats {
    pub resolved: u32,
    pub hit_target: u32,
    pub hit_stop: u32,
    pub expired: u32,
    pub wins: u32,
    pub hit_rate: Option<Decimal>,
    pub wilson_low: Option<Decimal>,
    pub expectancy_r: Option<Decimal>,
    pub profit_factor: Option<Decimal>,
    pub max_drawdown_r: Decimal,
    pub avg_mfe_r: Option<Decimal>,
    pub avg_mae_r: Option<Decimal>,
    pub total_r: Decimal,
}

/// "68-74", "75-82", "83-100"; None below the publication threshold.
pub fn score_tier(raw_score: u32) -> Option<&'static str> {
    match raw_score {
        68..=74 => Some("68-74"),
        75..=82 => Some("75-82"),
        83..=100 => Some("83-100"),
        _ => None,
    }
}

const TIERS: [&str; 3] = ["68-74", "75-82", "83-100"];

/// Wilson 95% lower bound (z = 1.96) of k wins out of n; None for n = 0.
pub fn wilson_lower(wins: u32, n: u32) -> Option<Decimal> {
    if n == 0 {
        return None;
    }
    let z2 = Decimal::new(38416, 4);
    let n_d = Decimal::from(n);
    let p = Decimal::from(wins.min(n)) / n_d;
    let spread =
        super::indicators::sqrt(p * (Decimal::ONE - p) / n_d + z2 / (Decimal::from(4) * n_d * n_d));
    let low =
        (p + z2 / (Decimal::TWO * n_d) - Decimal::new(196, 2) * spread) / (Decimal::ONE + z2 / n_d);
    Some(low.clamp(Decimal::ZERO, Decimal::ONE).round_dp(4))
}

/// Statistics over trades; drawdown follows the slice order, so pass trades
/// sorted by `resolved_at`.
pub fn summarize(trades: &[Trade]) -> Stats {
    if trades.is_empty() {
        return Stats::default();
    }
    let n = u32::try_from(trades.len()).unwrap_or(u32::MAX);
    let n_d = Decimal::from(n);
    let mut stats = Stats {
        resolved: n,
        ..Stats::default()
    };
    let (mut gain, mut loss) = (Decimal::ZERO, Decimal::ZERO);
    let (mut mfe, mut mae) = (Decimal::ZERO, Decimal::ZERO);
    let (mut cumulative, mut peak) = (Decimal::ZERO, Decimal::ZERO);
    for t in trades {
        match t.outcome {
            Outcome::HitTarget => stats.hit_target += 1,
            Outcome::HitStop => stats.hit_stop += 1,
            Outcome::Expired => stats.expired += 1,
        }
        if t.net_r > Decimal::ZERO {
            stats.wins += 1;
            gain += t.net_r;
        } else if t.net_r < Decimal::ZERO {
            loss += t.net_r;
        }
        mfe += t.mfe_r;
        mae += t.mae_r;
        cumulative += t.net_r;
        peak = peak.max(cumulative);
        stats.max_drawdown_r = stats.max_drawdown_r.max(peak - cumulative);
    }
    stats.hit_rate = Some((Decimal::from(stats.wins) / n_d).round_dp(4));
    stats.wilson_low = wilson_lower(stats.wins, n);
    stats.expectancy_r = Some((cumulative / n_d).round_dp(4));
    stats.profit_factor = (loss < Decimal::ZERO).then(|| (gain / loss.abs()).round_dp(2));
    stats.avg_mfe_r = Some((mfe / n_d).round_dp(4));
    stats.avg_mae_r = Some((mae / n_d).round_dp(4));
    stats.total_r = cumulative;
    stats
}

/// Per-tier stats in tier order, with "unverified"/"calibrated".
pub fn tiers(trades: &[Trade]) -> Vec<pb::ScoreTierStats> {
    TIERS
        .iter()
        .map(|tier| {
            let in_tier: Vec<Trade> = trades
                .iter()
                .filter(|t| score_tier(t.raw_score) == Some(tier))
                .cloned()
                .collect();
            let stats = summarize(&in_tier);
            let confidence = if stats.resolved >= MIN_CALIBRATION_SAMPLES {
                "calibrated"
            } else {
                "unverified"
            };
            pb::ScoreTierStats {
                tier: (*tier).into(),
                confidence_tier: confidence.into(),
                stats: Some(stats_to_pb(&stats)),
            }
        })
        .collect()
}

pub fn stats_to_pb(stats: &Stats) -> pb::OutcomeStats {
    let opt = |v: Option<Decimal>| v.map(crate::risk::grpc::decimal).unwrap_or_default();
    pb::OutcomeStats {
        resolved: stats.resolved,
        hit_target: stats.hit_target,
        hit_stop: stats.hit_stop,
        expired: stats.expired,
        wins: stats.wins,
        hit_rate: opt(stats.hit_rate),
        wilson_low: opt(stats.wilson_low),
        expectancy_r: opt(stats.expectancy_r),
        profit_factor: opt(stats.profit_factor),
        max_drawdown_r: crate::risk::grpc::decimal(stats.max_drawdown_r),
        avg_mfe_r: opt(stats.avg_mfe_r),
        avg_mae_r: opt(stats.avg_mae_r),
        total_r: crate::risk::grpc::decimal(stats.total_r),
    }
}

/// The Wilson lower bound to store on a new idea: from the resolved live
/// ideas of the same strategy and market in the idea's score tier, once that
/// tier has [`MIN_CALIBRATION_SAMPLES`]; else None.
pub async fn calibrated_low(
    pool: &PgPool,
    strategy_id: &str,
    market: &str,
    raw_score: u32,
) -> sqlx::Result<Option<Decimal>> {
    let Some(tier) = score_tier(raw_score) else {
        return Ok(None);
    };
    let (lo, hi): (i32, i32) = match tier {
        "68-74" => (68, 74),
        "75-82" => (75, 82),
        _ => (83, 100),
    };
    let (n, wins): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE net_r > 0)
         FROM market.signal_ideas
         WHERE strategy_id = $1 AND market = $2
           AND status IN ('hit_target', 'hit_stop', 'expired')
           AND net_r IS NOT NULL AND raw_score BETWEEN $3 AND $4",
    )
    .bind(strategy_id)
    .bind(market)
    .bind(lo)
    .bind(hi)
    .fetch_one(pool)
    .await?;
    let n = u32::try_from(n).unwrap_or(u32::MAX);
    if n < MIN_CALIBRATION_SAMPLES {
        return Ok(None);
    }
    Ok(wilson_lower(u32::try_from(wins).unwrap_or(0), n))
}

#[derive(sqlx::FromRow)]
struct ResolvedRow {
    strategy_id: String,
    market: String,
    raw_score: i32,
    coin_class: String,
    status: String,
    net_r: Decimal,
    mfe_r: Option<Decimal>,
    mae_r: Option<Decimal>,
    resolved_at: DateTime<Utc>,
}

fn outcome_from_status(status: &str) -> Option<Outcome> {
    match status {
        "hit_target" => Some(Outcome::HitTarget),
        "hit_stop" => Some(Outcome::HitStop),
        "expired" => Some(Outcome::Expired),
        _ => None,
    }
}

/// Window name and its length in days; None means all time.
const WINDOWS: [(&str, Option<i64>); 3] = [("30d", Some(30)), ("90d", Some(90)), ("all", None)];

/// Builds the live scorecards from resolved trades (with their strategy and
/// market) and the active counts. Pure so it is testable without a database.
fn build_scorecards(
    resolved: &[(String, String, Trade)],
    active: &BTreeMap<(String, String), u32>,
    now: DateTime<Utc>,
) -> Vec<pb::StrategyScorecard> {
    let mut keys: BTreeSet<(String, String)> = active.keys().cloned().collect();
    keys.extend(resolved.iter().map(|(s, m, _)| (s.clone(), m.clone())));
    let mut out = Vec::new();
    for (strategy, market) in keys {
        let mut trades: Vec<&Trade> = resolved
            .iter()
            .filter(|(s, m, _)| *s == strategy && *m == market)
            .map(|(_, _, t)| t)
            .collect();
        trades.sort_by_key(|t| t.resolved_at);
        for (window, days) in WINDOWS {
            let cutoff = days.map(|d| now - Duration::days(d));
            let in_window: Vec<Trade> = trades
                .iter()
                .filter(|t| cutoff.is_none_or(|c| t.resolved_at >= c))
                .map(|t| (*t).clone())
                .collect();
            let mut classes: BTreeMap<&str, Vec<Trade>> = BTreeMap::new();
            for t in &in_window {
                classes.entry(&t.coin_class).or_default().push(t.clone());
            }
            out.push(pb::StrategyScorecard {
                strategy_id: strategy.clone(),
                market: market.clone(),
                window: window.into(),
                overall: Some(stats_to_pb(&summarize(&in_window))),
                tiers: tiers(&in_window),
                by_class: classes
                    .into_iter()
                    .map(|(class, ts)| (class.to_owned(), stats_to_pb(&summarize(&ts))))
                    .collect(),
                active: active
                    .get(&(strategy.clone(), market.clone()))
                    .copied()
                    .unwrap_or(0),
            });
        }
    }
    out
}

/// `IdeasService/GetScorecard`.
pub async fn scorecard(
    pool: &PgPool,
    request: pb::GetScorecardRequest,
) -> Result<pb::GetScorecardResponse, Status> {
    if let Some(market) = &request.market
        && market != "spot"
        && market != "futures"
    {
        return Err(crate::risk::grpc::invalid(
            crate::risk::Error::InvalidMarket,
        ));
    }
    let unavailable = |_: sqlx::Error| Status::unavailable("scorecard_unavailable");
    let rows: Vec<ResolvedRow> = sqlx::query_as(
        "SELECT strategy_id, market, raw_score, coin_class, status, net_r,
                mfe_r, mae_r, resolved_at
         FROM market.signal_ideas
         WHERE status IN ('hit_target', 'hit_stop', 'expired')
           AND net_r IS NOT NULL AND resolved_at IS NOT NULL
           AND ($1::text IS NULL OR market = $1)
           AND ($2::text IS NULL OR strategy_id = $2)
         ORDER BY resolved_at",
    )
    .bind(request.market.as_deref())
    .bind(request.strategy_id.as_deref())
    .fetch_all(pool)
    .await
    .map_err(unavailable)?;
    let active_rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT strategy_id, market, COUNT(*)
         FROM market.signal_ideas
         WHERE status = 'active'
           AND ($1::text IS NULL OR market = $1)
           AND ($2::text IS NULL OR strategy_id = $2)
         GROUP BY strategy_id, market",
    )
    .bind(request.market.as_deref())
    .bind(request.strategy_id.as_deref())
    .fetch_all(pool)
    .await
    .map_err(unavailable)?;
    let latest_backtest = super::backtest::latest_run(pool)
        .await
        .map_err(unavailable)?;

    let resolved: Vec<(String, String, Trade)> = rows
        .into_iter()
        .filter_map(|r| {
            let trade = Trade {
                outcome: outcome_from_status(&r.status)?,
                net_r: r.net_r,
                mfe_r: r.mfe_r.unwrap_or_default(),
                mae_r: r.mae_r.unwrap_or_default(),
                raw_score: u32::try_from(r.raw_score).unwrap_or(0),
                coin_class: r.coin_class,
                resolved_at: r.resolved_at,
            };
            Some((r.strategy_id, r.market, trade))
        })
        .collect();
    let active = active_rows
        .into_iter()
        .map(|(s, m, n)| ((s, m), u32::try_from(n).unwrap_or(u32::MAX)))
        .collect();
    Ok(pb::GetScorecardResponse {
        live: build_scorecards(&resolved, &active, Utc::now()),
        latest_backtest,
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use rust_decimal::dec;

    use super::*;

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()
    }

    fn trade(net_r: Decimal, score: u32, hours: i64) -> Trade {
        Trade {
            outcome: if net_r > Decimal::ZERO {
                Outcome::HitTarget
            } else {
                Outcome::HitStop
            },
            net_r,
            mfe_r: dec!(1),
            mae_r: dec!(-0.5),
            raw_score: score,
            coin_class: "core".into(),
            resolved_at: t0() + Duration::hours(hours),
        }
    }

    #[test]
    fn tier_boundaries() {
        for (s, t) in [
            (0, None),
            (67, None),
            (68, Some("68-74")),
            (74, Some("68-74")),
            (75, Some("75-82")),
            (82, Some("75-82")),
            (83, Some("83-100")),
            (100, Some("83-100")),
        ] {
            assert_eq!(score_tier(s), t, "{s}");
        }
    }

    #[test]
    fn wilson_known_values() {
        assert_eq!(wilson_lower(0, 0), None);
        assert_eq!(wilson_lower(0, 10), Some(dec!(0)));
        assert_eq!(wilson_lower(24, 30), Some(dec!(0.6269)));
        assert_eq!(wilson_lower(10, 10), Some(dec!(0.7225)));
        assert_eq!(wilson_lower(30, 30), Some(dec!(0.8865)));
        assert!(wilson_lower(1, 1000).unwrap() < dec!(0.01));
    }

    #[test]
    fn summarize_empty_is_default() {
        assert_eq!(summarize(&[]), Stats::default());
    }

    #[test]
    fn summarize_counts_drawdown_and_expectancy() {
        let trades = [
            trade(dec!(2), 70, 1),
            trade(dec!(-1), 70, 2),
            trade(dec!(-1.5), 70, 3),
            trade(dec!(2), 70, 4),
        ];
        let s = summarize(&trades);
        assert_eq!((s.resolved, s.hit_target, s.hit_stop, s.wins), (4, 2, 2, 2));
        assert_eq!(s.hit_rate, Some(dec!(0.5)));
        assert_eq!(s.expectancy_r, Some(dec!(0.375)));
        assert_eq!(s.total_r, dec!(1.5));
        // Peak 2, trough -0.5.
        assert_eq!(s.max_drawdown_r, dec!(2.5));
        assert_eq!(s.profit_factor, Some(dec!(1.6)));
        assert_eq!(s.avg_mfe_r, Some(dec!(1)));
        assert_eq!(s.avg_mae_r, Some(dec!(-0.5)));
        assert_eq!(s.wilson_low, wilson_lower(2, 4));
    }

    #[test]
    fn drawdown_starts_from_a_zero_peak() {
        let s = summarize(&[trade(dec!(-1), 70, 1), trade(dec!(-1), 70, 2)]);
        assert_eq!(s.max_drawdown_r, dec!(2));
        let up = summarize(&[trade(dec!(1), 70, 1)]);
        assert_eq!(up.max_drawdown_r, dec!(0));
    }

    #[test]
    fn profit_factor_is_none_without_losses() {
        let s = summarize(&[trade(dec!(2), 70, 1), trade(dec!(1), 70, 2)]);
        assert_eq!(s.profit_factor, None);
        assert_eq!(s.expectancy_r, Some(dec!(1.5)));
    }

    #[test]
    fn expired_with_positive_net_r_is_a_win() {
        let mut t = trade(dec!(0.3), 70, 1);
        t.outcome = Outcome::Expired;
        let s = summarize(&[t]);
        assert_eq!((s.expired, s.wins, s.hit_target), (1, 1, 0));
    }

    #[test]
    fn tiers_are_ordered_and_calibration_needs_thirty() {
        let mut trades: Vec<Trade> = (0..30).map(|i| trade(dec!(2), 80, i)).collect();
        trades.push(trade(dec!(-1), 70, 40));
        trades.push(trade(dec!(2), 50, 41));
        let t = tiers(&trades);
        let names: Vec<_> = t.iter().map(|x| x.tier.as_str()).collect();
        assert_eq!(names, ["68-74", "75-82", "83-100"]);
        assert_eq!(t[0].confidence_tier, "unverified");
        assert_eq!(t[0].stats.as_ref().unwrap().resolved, 1);
        assert_eq!(t[1].confidence_tier, "calibrated");
        assert_eq!(t[1].stats.as_ref().unwrap().resolved, 30);
        assert_eq!(t[2].confidence_tier, "unverified");
        assert_eq!(t[2].stats.as_ref().unwrap().resolved, 0);
        assert_eq!(t[2].stats.as_ref().unwrap().hit_rate, "");
    }

    #[test]
    fn stats_to_pb_uses_decimal_strings() {
        let s = summarize(&[trade(dec!(2), 70, 1), trade(dec!(-1), 70, 2)]);
        let wire = stats_to_pb(&s);
        assert_eq!(wire.hit_rate, "0.5");
        assert_eq!(wire.expectancy_r, "0.5");
        assert_eq!(wire.profit_factor, "2");
        assert_eq!(wire.max_drawdown_r, "1");
        assert_eq!(wire.total_r, "1");
        let none = stats_to_pb(&Stats::default());
        assert_eq!(none.profit_factor, "");
        assert_eq!(none.wilson_low, "");
        assert_eq!(none.max_drawdown_r, "0");
    }

    #[test]
    fn scorecards_cover_windows_classes_and_active_only_pairs() {
        let now = t0() + Duration::days(100);
        let mut old = trade(dec!(2), 70, 0);
        old.resolved_at = now - Duration::days(95);
        let mut mid = trade(dec!(-1), 80, 0);
        mid.resolved_at = now - Duration::days(45);
        mid.coin_class = "small".into();
        let mut recent = trade(dec!(2), 90, 0);
        recent.resolved_at = now - Duration::days(2);
        let resolved = vec![
            ("s1".to_owned(), "spot".to_owned(), recent),
            ("s1".to_owned(), "spot".to_owned(), old),
            ("s1".to_owned(), "spot".to_owned(), mid),
        ];
        let active = BTreeMap::from([
            (("s1".to_owned(), "spot".to_owned()), 2),
            (("s0".to_owned(), "futures".to_owned()), 1),
        ]);
        let cards = build_scorecards(&resolved, &active, now);
        let ids: Vec<_> = cards
            .iter()
            .map(|c| format!("{}/{}/{}", c.strategy_id, c.market, c.window))
            .collect();
        assert_eq!(
            ids,
            [
                "s0/futures/30d",
                "s0/futures/90d",
                "s0/futures/all",
                "s1/spot/30d",
                "s1/spot/90d",
                "s1/spot/all"
            ]
        );
        assert_eq!(cards[0].active, 1);
        assert_eq!(cards[0].overall.as_ref().unwrap().resolved, 0);
        let resolved_n = |i: usize| cards[i].overall.as_ref().unwrap().resolved;
        assert_eq!((resolved_n(3), resolved_n(4), resolved_n(5)), (1, 2, 3));
        assert_eq!(cards[5].active, 2);
        assert_eq!(cards[5].by_class["core"].resolved, 2);
        assert_eq!(cards[5].by_class["small"].resolved, 1);
        assert_eq!(cards[5].tiers.len(), 3);
    }

    #[tokio::test]
    async fn scorecard_rejects_a_bad_market_before_the_database() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .unwrap();
        let err = scorecard(
            &pool,
            pb::GetScorecardRequest {
                market: Some("margin".into()),
                strategy_id: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
        assert_eq!(err.message(), "invalid_market");
    }
}
