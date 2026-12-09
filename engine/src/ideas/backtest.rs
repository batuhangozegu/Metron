//! Purged and embargoed walk-forward backtester (docs/INTELLIGENCE.md 6.2).
//!
//! Replays every comparison model over stored candles with the live vetoes,
//! barriers, dedup and [`super::resolver`] rules, splits the timeline into
//! rolling folds (60d train, 48h purge, 24h embargo, 30d test) and stores a
//! [`Report`] in `market.backtest_runs`.
//!
//! Fold semantics. Every model here is causal: each evaluation sees only
//! candles closed at or before the decision time (ridge_arx_v1 refits on
//! labels closed before that time), so nothing is fitted across a fold
//! boundary. The train window is therefore the history a fold's models could
//! have used, and the 48h purge (the idea lifetime, so no train-side trade is
//! still open at test start) plus the 24h embargo keep the boundary honest.
//! A trade belongs to the fold whose test window contains its `published_at`;
//! the out-of-sample set is all fold test trades sorted by `resolved_at`.
//!
//! Known proxy: historical order books are not stored, so the current spread
//! and slippage of each market stand in for the whole history (documented in
//! the run's report only through this note).

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::{DateTime, SecondsFormat, Utc};
use rust_decimal::Decimal;
use rust_decimal::dec;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::Mutex;
use tonic::Status;
use tracing::{info, warn};

use super::calibration::{self, Stats, Trade};
use super::resolver::{self, Barrier, CostInputs};
use super::{
    AccountMarket, Backdrop, BookLiquidity, Candidate, DAILY_BARS, FuturesSnapshot, HOURLY_BARS,
    IDEA_LIFETIME_HOURS, PUBLICATION_THRESHOLD, Side, SignalModel, SymbolContext, features,
    publisher, regime, scorer, store, vetoes,
};
use crate::market::classify::CoinClass;
use crate::market::{Candle, Config, Interval};
use crate::pb;

/// Decision times are hourly closes on this grid (UTC hours divisible by it).
pub const STRIDE_HOURS: i64 = 4;
/// Warm-up before the first decision of a pair.
const MIN_DAILY_BARS: usize = 200;
const MIN_HOURLY_DAYS: usize = 30;

pub const TRAIN_DAYS: i64 = 60;
pub const PURGE_HOURS: i64 = 48;
pub const EMBARGO_HOURS: i64 = 24;
pub const TEST_DAYS: i64 = 30;
pub const STEP_DAYS: i64 = 30;

/// Promotion criteria (section 6.2).
pub const PROMOTE_MIN_FOLDS: usize = 4;
pub const PROMOTE_MIN_TRADES: u32 = 60;
pub const PROMOTE_MIN_EXPECTANCY: Decimal = dec!(0.15);
pub const PROMOTE_MIN_PROFIT_FACTOR: Decimal = dec!(1.25);
pub const PROMOTE_MAX_DRAWDOWN: Decimal = dec!(12);

/// Lets candles, backfills and telemetry settle after start-up.
const SCHEDULE_DELAY: Duration = Duration::from_secs(15 * 60);
const SCHEDULE_PERIOD: Duration = Duration::from_secs(24 * 60 * 60);
/// Same grace the live publisher gives telemetry after a candle close.
const TELEMETRY_GRACE_SECONDS: i64 = 90;
const BACKDROP_SYMBOL: &str = "BTCUSDT";

/// Only one backtest at a time; manual runs wait for the running one.
static RUN_LOCK: Mutex<()> = Mutex::const_new(());

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// A fold's train and test windows. Train ends, then a 48h purge and a 24h
/// embargo, then the test window `[test_start, test_end)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldWindow {
    pub index: u32,
    pub train_start: DateTime<Utc>,
    pub train_end: DateTime<Utc>,
    pub test_start: DateTime<Utc>,
    pub test_end: DateTime<Utc>,
}

/// `pb::OutcomeStats` as stored JSON (decimal strings, empty when undefined).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatsRecord {
    pub resolved: u32,
    pub hit_target: u32,
    pub hit_stop: u32,
    pub expired: u32,
    pub wins: u32,
    pub hit_rate: String,
    pub wilson_low: String,
    pub expectancy_r: String,
    pub profit_factor: String,
    pub max_drawdown_r: String,
    pub avg_mfe_r: String,
    pub avg_mae_r: String,
    pub total_r: String,
}

impl From<&pb::OutcomeStats> for StatsRecord {
    fn from(s: &pb::OutcomeStats) -> Self {
        Self {
            resolved: s.resolved,
            hit_target: s.hit_target,
            hit_stop: s.hit_stop,
            expired: s.expired,
            wins: s.wins,
            hit_rate: s.hit_rate.clone(),
            wilson_low: s.wilson_low.clone(),
            expectancy_r: s.expectancy_r.clone(),
            profit_factor: s.profit_factor.clone(),
            max_drawdown_r: s.max_drawdown_r.clone(),
            avg_mfe_r: s.avg_mfe_r.clone(),
            avg_mae_r: s.avg_mae_r.clone(),
            total_r: s.total_r.clone(),
        }
    }
}

impl StatsRecord {
    fn to_pb(&self) -> pb::OutcomeStats {
        pb::OutcomeStats {
            resolved: self.resolved,
            hit_target: self.hit_target,
            hit_stop: self.hit_stop,
            expired: self.expired,
            wins: self.wins,
            hit_rate: self.hit_rate.clone(),
            wilson_low: self.wilson_low.clone(),
            expectancy_r: self.expectancy_r.clone(),
            profit_factor: self.profit_factor.clone(),
            max_drawdown_r: self.max_drawdown_r.clone(),
            avg_mfe_r: self.avg_mfe_r.clone(),
            avg_mae_r: self.avg_mae_r.clone(),
            total_r: self.total_r.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierRecord {
    pub tier: String,
    pub confidence_tier: String,
    pub stats: StatsRecord,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FoldReport {
    pub index: u32,
    pub stats: StatsRecord,
}

/// One (strategy, market) result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelReport {
    pub strategy_id: String,
    pub market: String,
    pub folds: Vec<FoldReport>,
    pub out_of_sample: StatsRecord,
    /// "validated" or "experimental_unproven".
    pub status: String,
    pub failed_criteria: Vec<String>,
    pub tiers: Vec<TierRecord>,
}

/// The JSON stored in `market.backtest_runs.report`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub folds: Vec<FoldWindow>,
    pub models: Vec<ModelReport>,
}

fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Pure conversion of a stored run to the wire type.
pub fn run_to_pb(
    id: i64,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    trigger: &str,
    symbols: &[String],
    report: &Report,
) -> pb::BacktestRun {
    let models = report
        .models
        .iter()
        .map(|m| pb::BacktestModelResult {
            strategy_id: m.strategy_id.clone(),
            market: m.market.clone(),
            folds: m
                .folds
                .iter()
                .filter_map(|f| {
                    let w = report.folds.iter().find(|w| w.index == f.index)?;
                    Some(pb::BacktestFold {
                        index: f.index,
                        train_start: rfc3339(w.train_start),
                        train_end: rfc3339(w.train_end),
                        test_start: rfc3339(w.test_start),
                        test_end: rfc3339(w.test_end),
                        stats: Some(f.stats.to_pb()),
                    })
                })
                .collect(),
            out_of_sample: Some(m.out_of_sample.to_pb()),
            status: m.status.clone(),
            failed_criteria: m.failed_criteria.clone(),
            tiers: m
                .tiers
                .iter()
                .map(|t| pb::ScoreTierStats {
                    tier: t.tier.clone(),
                    confidence_tier: t.confidence_tier.clone(),
                    stats: Some(t.stats.to_pb()),
                })
                .collect(),
        })
        .collect();
    pb::BacktestRun {
        id,
        started_at: rfc3339(started_at),
        finished_at: rfc3339(finished_at),
        trigger: trigger.to_owned(),
        symbols: symbols.to_vec(),
        models,
    }
}

// ---------------------------------------------------------------------------
// Folds and promotion (pure)
// ---------------------------------------------------------------------------

/// Rolling folds from `first` (the first decision time): train 60d, purge
/// 48h, embargo 24h, test 30d, stepping 30d while the whole test window fits
/// before `last` (the end of the data). Data shorter than one fold gives none.
pub fn fold_windows(first: DateTime<Utc>, last: DateTime<Utc>) -> Vec<FoldWindow> {
    let mut folds = Vec::new();
    let mut train_start = first;
    loop {
        let train_end = train_start + chrono::Duration::days(TRAIN_DAYS);
        let test_start = train_end
            + chrono::Duration::hours(PURGE_HOURS)
            + chrono::Duration::hours(EMBARGO_HOURS);
        let test_end = test_start + chrono::Duration::days(TEST_DAYS);
        if test_end > last {
            break;
        }
        folds.push(FoldWindow {
            index: folds.len() as u32,
            train_start,
            train_end,
            test_start,
            test_end,
        });
        train_start += chrono::Duration::days(STEP_DAYS);
    }
    folds
}

/// The fold whose test window `[test_start, test_end)` holds `published_at`.
/// Test windows overlap when the step is shorter than the test length; the
/// earliest fold wins, so a trade is never counted twice.
pub fn fold_of(folds: &[FoldWindow], published_at: DateTime<Utc>) -> Option<usize> {
    folds
        .iter()
        .position(|f| published_at >= f.test_start && published_at < f.test_end)
}

/// Promotion verdict: "validated" only when folds (with at least one trade),
/// trades, expectancy, profit factor and drawdown all clear their bars;
/// otherwise "experimental_unproven" with the failing criteria. A profit
/// factor of None (no losing trade) passes only when the trade count already
/// meets the minimum; a missing expectancy fails.
pub fn promote(active_folds: usize, oos: &Stats) -> (&'static str, Vec<&'static str>) {
    let mut failed = Vec::new();
    if active_folds < PROMOTE_MIN_FOLDS {
        failed.push("min_folds");
    }
    if oos.resolved < PROMOTE_MIN_TRADES {
        failed.push("min_trades");
    }
    if !oos
        .expectancy_r
        .is_some_and(|e| e >= PROMOTE_MIN_EXPECTANCY)
    {
        failed.push("expectancy");
    }
    let pf_ok = match oos.profit_factor {
        Some(pf) => pf >= PROMOTE_MIN_PROFIT_FACTOR,
        None => oos.resolved >= PROMOTE_MIN_TRADES,
    };
    if !pf_ok {
        failed.push("profit_factor");
    }
    if oos.max_drawdown_r > PROMOTE_MAX_DRAWDOWN {
        failed.push("max_drawdown");
    }
    if failed.is_empty() {
        ("validated", failed)
    } else {
        ("experimental_unproven", failed)
    }
}

// ---------------------------------------------------------------------------
// Replay inputs and helpers (pure)
// ---------------------------------------------------------------------------

/// A perpetual's stored telemetry plus its settled funding history.
#[derive(Debug, Clone)]
pub struct FuturesInfo {
    pub futures_symbol: String,
    /// Current book, charged as the cost proxy.
    pub book: BookLiquidity,
    /// (funding_time, rate), oldest first.
    pub funding: Vec<(DateTime<Utc>, Decimal)>,
}

/// Everything stored about one pair.
#[derive(Debug, Clone)]
pub struct PairData {
    pub symbol: String,
    pub coin_class: CoinClass,
    pub listing_complete: bool,
    pub daily: Vec<Candle>,
    pub hourly: Vec<Candle>,
    pub spot_book: BookLiquidity,
    pub futures: Option<FuturesInfo>,
}

/// Last settled rate with funding_time at or before `t`.
pub fn funding_rate_at(funding: &[(DateTime<Utc>, Decimal)], t: DateTime<Utc>) -> Option<Decimal> {
    let end = funding.partition_point(|(time, _)| *time <= t);
    end.checked_sub(1).map(|i| funding[i].1)
}

/// Rates with funding_time in `(from, to]`.
pub fn funding_between(
    funding: &[(DateTime<Utc>, Decimal)],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<Decimal> {
    funding
        .iter()
        .filter(|(time, _)| *time > from && *time <= to)
        .map(|(_, rate)| *rate)
        .collect()
}

/// The last `max` candles closed at or before `t` (candles sorted by time).
pub fn window(candles: &[Candle], t: DateTime<Utc>, max: usize) -> &[Candle] {
    let end = candles.partition_point(|c| c.close_time <= t);
    &candles[end.saturating_sub(max)..end]
}

/// Indices into `hourly` that are decision times: on the stride grid, with at
/// least 200 closed daily bars and 30 days of hourly bars before them.
pub fn decision_indices(daily: &[Candle], hourly: &[Candle]) -> Vec<usize> {
    let min_hourly = MIN_HOURLY_DAYS * 24;
    (0..hourly.len())
        .filter(|&i| {
            let c = &hourly[i];
            let on_grid = (c.open_time.timestamp() / 3600).rem_euclid(STRIDE_HOURS) == 0;
            on_grid
                && i + 1 >= min_hourly
                && daily.partition_point(|d| d.close_time <= c.close_time) >= MIN_DAILY_BARS
        })
        .collect()
}

/// The scoring context a live run would have had at hourly candle `idx`'s
/// close: only candles closed by then, proxy books stamped fresh.
pub fn context_at(pair: &PairData, idx: usize) -> SymbolContext {
    let t = pair.hourly[idx].close_time;
    let now = t + chrono::Duration::seconds(TELEMETRY_GRACE_SECONDS);
    let fresh = |book: &BookLiquidity| BookLiquidity {
        updated_at: Some(now),
        ..book.clone()
    };
    let futures = pair.futures.as_ref().map(|f| FuturesSnapshot {
        futures_symbol: f.futures_symbol.clone(),
        mark_price: None,
        funding_rate: funding_rate_at(&f.funding, t),
        open_interest_usdt: None,
        open_interest_usdt_24h_ago: None,
        max_leverage: None,
        book: fresh(&f.book),
        updated_at: now,
    });
    SymbolContext {
        symbol: pair.symbol.clone(),
        coin_class: pair.coin_class,
        now,
        daily: window(&pair.daily, t, DAILY_BARS as usize).to_vec(),
        hourly: window(&pair.hourly[..=idx], t, HOURLY_BARS as usize).to_vec(),
        listing_complete: pair.listing_complete,
        atr_1d: None,
        atr_1d_percentile: None,
        spot_book: fresh(&pair.spot_book),
        futures,
    }
}

/// While a simulated trade of a key is still open, the live publisher would
/// refresh it instead of publishing another; the replay skips likewise. A
/// trade that never resolves in the data blocks its key for good.
#[derive(Default)]
struct OpenTrades(HashMap<(&'static str, &'static str, &'static str), DateTime<Utc>>);

type DedupKey = (&'static str, &'static str, &'static str);

impl OpenTrades {
    fn is_open(&self, key: &DedupKey, t: DateTime<Utc>) -> bool {
        self.0.get(key).is_some_and(|exit| *exit > t)
    }

    fn record(&mut self, key: DedupKey, exit: Option<DateTime<Utc>>) {
        self.0.insert(key, exit.unwrap_or(DateTime::<Utc>::MAX_UTC));
    }
}

/// A simulated, resolved trade with its identity.
#[derive(Debug, Clone)]
pub struct SimTrade {
    pub market: AccountMarket,
    pub strategy_id: &'static str,
    pub published_at: DateTime<Utc>,
    pub trade: Trade,
}

/// What the resolve hook returns (walk plus costs).
#[derive(Debug, Clone, Copy)]
pub struct Resolved {
    pub outcome: resolver::Outcome,
    pub exit_time: DateTime<Utc>,
    pub net_r: Decimal,
    pub mfe_r: Decimal,
    pub mae_r: Decimal,
}

/// The costs a simulated trade faced.
pub struct CostSpec<'a> {
    pub market: AccountMarket,
    pub spread_bps: Option<Decimal>,
    pub slippage_bps: Option<Decimal>,
    pub funding: &'a [(DateTime<Utc>, Decimal)],
}

pub type ResolveFn = dyn Fn(&Barrier, &[Candle], &CostSpec<'_>) -> Option<Resolved> + Sync;

/// Live rules: [`resolver::walk`] then [`resolver::net_r`].
pub fn resolve_live(
    barrier: &Barrier,
    candles: &[Candle],
    spec: &CostSpec<'_>,
) -> Option<Resolved> {
    let res = resolver::walk(barrier, candles)?;
    let funding_rates = match spec.market {
        AccountMarket::Spot => Vec::new(),
        AccountMarket::Futures => {
            funding_between(spec.funding, barrier.published_at, res.exit_time)
        }
    };
    let costs = CostInputs {
        market: spec.market,
        spread_bps: spec.spread_bps,
        slippage_bps: spec.slippage_bps,
        funding_rates,
    };
    let net = resolver::net_r(barrier, &res, &costs);
    Some(Resolved {
        outcome: res.outcome,
        exit_time: res.exit_time,
        net_r: net.net_r,
        mfe_r: res.mfe_r,
        mae_r: res.mae_r,
    })
}

/// BTC context at a decision time, for the shared backdrop.
fn backdrop_at(btc: &PairData, t: DateTime<Utc>) -> Backdrop {
    let end = btc.hourly.partition_point(|c| c.close_time <= t);
    if end == 0 {
        return Backdrop::default();
    }
    features::backdrop(&context_at(btc, end - 1))
}

/// Replays every model over one pair's history.
fn replay_pair(
    pair: &PairData,
    decisions: &[usize],
    backdrops: &BTreeMap<i64, Backdrop>,
    models: &[Box<dyn SignalModel>],
    resolve: &ResolveFn,
) -> Vec<SimTrade> {
    let mut open = OpenTrades::default();
    let mut out = Vec::new();
    let combos: &[(AccountMarket, Side)] = if pair.futures.is_some() {
        &[
            (AccountMarket::Spot, Side::Long),
            (AccountMarket::Futures, Side::Long),
            (AccountMarket::Futures, Side::Short),
        ]
    } else {
        &[(AccountMarket::Spot, Side::Long)]
    };
    for &idx in decisions {
        let t = pair.hourly[idx].close_time;
        let ctx = context_at(pair, idx);
        let backdrop = backdrops
            .get(&t.timestamp_millis())
            .cloned()
            .unwrap_or_default();
        let Some(feat) = features::compute(&ctx, &backdrop) else {
            continue;
        };
        let regime = regime::classify(&feat);
        let after = &pair.hourly[idx + 1..];
        for &(market, side) in combos {
            let candidate = Candidate {
                ctx: &ctx,
                features: &feat,
                backdrop: &backdrop,
                regime,
                market,
                side,
            };
            if !vetoes::evaluate(&candidate, &[]).is_empty() {
                continue;
            }
            for model in models {
                let key = (market.as_str(), side.as_str(), model.id());
                if open.is_open(&key, t) {
                    continue;
                }
                let Some(signal) = model.evaluate(&candidate) else {
                    continue;
                };
                if signal.raw_score < PUBLICATION_THRESHOLD {
                    continue;
                }
                let Some(atr) = feat.atr_1d else { continue };
                let Some(b) = publisher::barriers(feat.close_1h, atr, pair.coin_class, side) else {
                    continue;
                };
                let barrier = Barrier {
                    side,
                    entry: feat.close_1h,
                    stop: b.stop,
                    target: b.target,
                    published_at: t,
                    expires_at: t + chrono::Duration::hours(IDEA_LIFETIME_HOURS),
                };
                let (book, funding): (&BookLiquidity, &[(DateTime<Utc>, Decimal)]) = match market {
                    AccountMarket::Spot => (&pair.spot_book, &[]),
                    AccountMarket::Futures => match &pair.futures {
                        Some(f) => (&f.book, &f.funding),
                        None => continue,
                    },
                };
                let spec = CostSpec {
                    market,
                    spread_bps: book.spread_bps,
                    slippage_bps: book.slippage_10k_bps,
                    funding,
                };
                let resolved = resolve(&barrier, after, &spec);
                open.record(key, resolved.map(|r| r.exit_time));
                let Some(r) = resolved else { continue };
                out.push(SimTrade {
                    market,
                    strategy_id: model.id(),
                    published_at: t,
                    trade: Trade {
                        outcome: r.outcome,
                        net_r: r.net_r,
                        mfe_r: r.mfe_r,
                        mae_r: r.mae_r,
                        raw_score: signal.raw_score,
                        coin_class: pair.coin_class.as_str().to_owned(),
                        resolved_at: r.exit_time,
                    },
                });
            }
        }
    }
    out
}

/// Maps `items` on scoped threads, keeping input order.
fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(items.len().max(1));
    let next = AtomicUsize::new(0);
    let results: StdMutex<Vec<(usize, R)>> = StdMutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    results
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((i, r));
                }
            });
        }
    });
    let mut v = results.into_inner().unwrap_or_else(|e| e.into_inner());
    v.sort_by_key(|(i, _)| *i);
    v.into_iter().map(|(_, r)| r).collect()
}

/// Builds one (strategy, market) result from its simulated trades.
fn model_report(
    strategy_id: &str,
    market: AccountMarket,
    folds: &[FoldWindow],
    trades: &[&SimTrade],
) -> ModelReport {
    let mut per_fold: Vec<Vec<Trade>> = vec![Vec::new(); folds.len()];
    for t in trades {
        if let Some(i) = fold_of(folds, t.published_at) {
            per_fold[i].push(t.trade.clone());
        }
    }
    let mut fold_reports = Vec::with_capacity(folds.len());
    let mut oos: Vec<Trade> = Vec::new();
    let mut active_folds = 0;
    for (fold, mut fold_trades) in folds.iter().zip(per_fold) {
        fold_trades.sort_by_key(|t| t.resolved_at);
        if !fold_trades.is_empty() {
            active_folds += 1;
        }
        fold_reports.push(FoldReport {
            index: fold.index,
            stats: (&calibration::stats_to_pb(&calibration::summarize(&fold_trades))).into(),
        });
        oos.extend(fold_trades);
    }
    oos.sort_by_key(|t| t.resolved_at);
    let oos_stats = calibration::summarize(&oos);
    let (status, failed) = promote(active_folds, &oos_stats);
    ModelReport {
        strategy_id: strategy_id.to_owned(),
        market: market.as_str().to_owned(),
        folds: fold_reports,
        out_of_sample: (&calibration::stats_to_pb(&oos_stats)).into(),
        status: status.to_owned(),
        failed_criteria: failed.into_iter().map(str::to_owned).collect(),
        tiers: calibration::tiers(&oos)
            .iter()
            .map(|t| TierRecord {
                tier: t.tier.clone(),
                confidence_tier: t.confidence_tier.clone(),
                stats: t.stats.as_ref().map(StatsRecord::from).unwrap_or_default(),
            })
            .collect(),
    }
}

/// The CPU-bound part: replay all pairs, fold, summarize, promote.
fn compute_report(
    pairs: &[PairData],
    btc: Option<&PairData>,
    models: &[Box<dyn SignalModel>],
    resolve: &ResolveFn,
) -> Report {
    let decisions: Vec<Vec<usize>> = pairs
        .iter()
        .map(|p| decision_indices(&p.daily, &p.hourly))
        .collect();
    let first = pairs
        .iter()
        .zip(&decisions)
        .filter_map(|(p, d)| d.first().map(|&i| p.hourly[i].close_time))
        .min();
    let last = pairs
        .iter()
        .filter_map(|p| p.hourly.last().map(|c| c.close_time))
        .max();
    let (Some(first), Some(last)) = (first, last) else {
        return Report::default();
    };
    let folds = fold_windows(first, last);

    // One BTC backdrop per distinct decision time, shared by every pair.
    let mut times: Vec<DateTime<Utc>> = pairs
        .iter()
        .zip(&decisions)
        .flat_map(|(p, d)| d.iter().map(|&i| p.hourly[i].close_time))
        .collect();
    times.sort();
    times.dedup();
    let backdrops: BTreeMap<i64, Backdrop> = match btc {
        Some(btc) => {
            let computed = par_map(&times, |t| backdrop_at(btc, *t));
            times
                .iter()
                .map(|t| t.timestamp_millis())
                .zip(computed)
                .collect()
        }
        None => BTreeMap::new(),
    };

    let indexed: Vec<(&PairData, &Vec<usize>)> = pairs.iter().zip(&decisions).collect();
    let started = Instant::now();
    let per_pair = par_map(&indexed, |(pair, idxs)| {
        let trades = replay_pair(pair, idxs, &backdrops, models, resolve);
        info!(
            symbol = pair.symbol,
            decisions = idxs.len(),
            trades = trades.len(),
            elapsed_s = started.elapsed().as_secs(),
            "backtest replay done"
        );
        trades
    });
    let all: Vec<SimTrade> = per_pair.into_iter().flatten().collect();

    let has_futures = pairs.iter().any(|p| p.futures.is_some());
    let mut results = Vec::new();
    for model in models {
        for market in [AccountMarket::Spot, AccountMarket::Futures] {
            if market == AccountMarket::Futures && !has_futures {
                continue;
            }
            let mine: Vec<&SimTrade> = all
                .iter()
                .filter(|t| t.strategy_id == model.id() && t.market == market)
                .collect();
            results.push(model_report(model.id(), market, &folds, &mine));
        }
    }
    Report {
        folds,
        models: results,
    }
}

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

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

/// Every stored candle of the pair and interval, oldest first.
async fn load_all_candles(
    pool: &PgPool,
    symbol: &str,
    interval: Interval,
) -> sqlx::Result<Vec<Candle>> {
    let rows: Vec<CandleRow> = sqlx::query_as(
        "SELECT open_time, close_time, open, high, low, close, volume, quote_volume, trades
         FROM market.candles WHERE symbol = $1 AND interval = $2
         ORDER BY open_time",
    )
    .bind(symbol)
    .bind(interval.as_str())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Candle {
            open_time: r.0,
            close_time: r.1,
            open: r.2,
            high: r.3,
            low: r.4,
            close: r.5,
            volume: r.6,
            quote_volume: r.7,
            trades: r.8,
        })
        .collect())
}

#[derive(sqlx::FromRow)]
struct SymbolRow {
    coin_class: String,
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
    tick_size: Option<Decimal>,
    spread_bps: Option<Decimal>,
    slippage_10k_bps: Option<Decimal>,
    depth_covers_10k: Option<bool>,
    updated_at: DateTime<Utc>,
}

/// None when the pair has no `market.symbols` row.
async fn load_pair(pool: &PgPool, symbol: &str) -> anyhow::Result<Option<PairData>> {
    let row: Option<SymbolRow> = sqlx::query_as(
        "SELECT coin_class, spot_spread_bps, spot_slippage_10k_bps, spot_depth_covers_10k,
                depth_updated_at, spot_tick_size
         FROM market.symbols WHERE symbol = $1 AND quote_asset = 'USDT'",
    )
    .bind(symbol)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let Some(coin_class) = store::parse_class(&row.coin_class) else {
        anyhow::bail!("unknown coin class {:?} for {symbol}", row.coin_class);
    };
    let daily = load_all_candles(pool, symbol, Interval::Day).await?;
    let hourly = load_all_candles(pool, symbol, Interval::Hour).await?;
    let listing_complete = crate::market::store::is_backfilled(pool, symbol, Interval::Day).await?;
    let frow: Option<FuturesRow> = sqlx::query_as(
        "SELECT futures_symbol, contract_multiplier, tick_size, spread_bps, slippage_10k_bps,
                depth_covers_10k, updated_at
         FROM market.futures_metrics WHERE symbol = $1",
    )
    .bind(symbol)
    .fetch_optional(pool)
    .await?;
    let futures = match frow {
        Some(f) => {
            let funding: Vec<(DateTime<Utc>, Decimal)> = sqlx::query_as(
                "SELECT funding_time, funding_rate FROM market.funding_rates
                 WHERE futures_symbol = $1 ORDER BY funding_time",
            )
            .bind(&f.futures_symbol)
            .fetch_all(pool)
            .await?;
            Some(FuturesInfo {
                book: BookLiquidity {
                    spread_bps: f.spread_bps,
                    slippage_10k_bps: f.slippage_10k_bps,
                    depth_covers_10k: f.depth_covers_10k,
                    tick_size: f
                        .tick_size
                        .and_then(|t| t.checked_div(f.contract_multiplier)),
                    updated_at: Some(f.updated_at),
                },
                futures_symbol: f.futures_symbol,
                funding,
            })
        }
        None => None,
    };
    Ok(Some(PairData {
        symbol: symbol.to_owned(),
        coin_class,
        listing_complete,
        daily,
        hourly,
        spot_book: BookLiquidity {
            spread_bps: row.spot_spread_bps,
            slippage_10k_bps: row.spot_slippage_10k_bps,
            depth_covers_10k: row.spot_depth_covers_10k,
            tick_size: row.spot_tick_size,
            updated_at: row.depth_updated_at,
        },
        futures,
    }))
}

type RunRow = (
    i64,
    DateTime<Utc>,
    DateTime<Utc>,
    String,
    Vec<String>,
    String,
);

/// Latest stored run, converted for `GetScorecard`; None before the first.
pub async fn latest_run(pool: &PgPool) -> sqlx::Result<Option<pb::BacktestRun>> {
    let row: Option<RunRow> = sqlx::query_as(
        "SELECT id, started_at, finished_at, trigger, symbols, report::text
         FROM market.backtest_runs ORDER BY finished_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(
        |(id, started, finished, trigger, symbols, report)| match serde_json::from_str::<Report>(
            &report,
        ) {
            Ok(report) => Some(run_to_pb(
                id, started, finished, &trigger, &symbols, &report,
            )),
            Err(e) => {
                warn!(id, error = %e, "stored backtest report is unreadable");
                None
            }
        },
    ))
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

async fn execute(
    pool: &PgPool,
    trigger: &'static str,
    strategy_ids: Vec<String>,
    symbols: Vec<String>,
) -> anyhow::Result<pb::BacktestRun> {
    let _guard = RUN_LOCK.lock().await;
    let started_at = Utc::now();
    let clock = Instant::now();

    let mut pairs = Vec::new();
    for symbol in &symbols {
        match load_pair(pool, symbol).await? {
            Some(pair) => {
                info!(
                    symbol,
                    daily = pair.daily.len(),
                    hourly = pair.hourly.len(),
                    "backtest data loaded"
                );
                pairs.push(pair);
            }
            None => warn!(symbol, "no market row; skipped in backtest"),
        }
    }
    let btc = load_pair(pool, BACKDROP_SYMBOL).await?;

    let report = tokio::task::spawn_blocking(move || {
        let mut models = scorer::comparison_models();
        if !strategy_ids.is_empty() {
            models.retain(|m| strategy_ids.iter().any(|id| id == m.id()));
        }
        compute_report(&pairs, btc.as_ref(), &models, &resolve_live)
    })
    .await
    .context("backtest replay aborted")?;

    let finished_at = Utc::now();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO market.backtest_runs (started_at, finished_at, trigger, symbols, report)
         VALUES ($1, $2, $3, $4, $5::jsonb) RETURNING id",
    )
    .bind(started_at)
    .bind(finished_at)
    .bind(trigger)
    .bind(&symbols)
    .bind(serde_json::to_string(&report)?)
    .fetch_one(pool)
    .await?;
    info!(
        id,
        trigger,
        folds = report.folds.len(),
        duration_s = clock.elapsed().as_secs(),
        "backtest finished"
    );
    for m in &report.models {
        info!(
            strategy = m.strategy_id,
            market = m.market,
            status = m.status,
            failed = m.failed_criteria.join(","),
            oos_trades = m.out_of_sample.resolved,
            expectancy_r = m.out_of_sample.expectancy_r,
            profit_factor = m.out_of_sample.profit_factor,
            max_drawdown_r = m.out_of_sample.max_drawdown_r,
            "backtest out-of-sample"
        );
    }
    Ok(run_to_pb(
        id,
        started_at,
        finished_at,
        trigger,
        &symbols,
        &report,
    ))
}

/// `IdeasService/RunBacktest`: runs now, stores and returns the run.
pub async fn run_manual(
    config: &Config,
    pool: &PgPool,
    request: pb::RunBacktestRequest,
) -> Result<pb::BacktestRun, Status> {
    let known: Vec<&'static str> = scorer::comparison_models().iter().map(|m| m.id()).collect();
    if request
        .strategy_ids
        .iter()
        .any(|id| !known.contains(&id.as_str()))
    {
        return Err(Status::invalid_argument("unknown_strategy"));
    }
    let watched = config.symbols();
    let symbols = if request.symbols.is_empty() {
        watched
    } else {
        let wanted: Vec<String> = request.symbols.iter().map(|s| s.to_uppercase()).collect();
        if wanted.iter().any(|s| !watched.contains(s)) {
            return Err(Status::invalid_argument("unknown_symbol"));
        }
        wanted
    };
    execute(pool, "manual", request.strategy_ids, symbols)
        .await
        .map_err(|e| {
            warn!(error = format!("{e:#}"), "manual backtest failed");
            Status::unavailable("backtest_unavailable")
        })
}

/// Runs forever: a backtest shortly after start-up when none ran in the last
/// day, then once a day. Never panics; failures are logged.
pub async fn run_scheduled(config: Config, pool: PgPool) {
    tokio::time::sleep(SCHEDULE_DELAY).await;
    loop {
        let wait = match last_finished(&pool).await {
            Ok(Some(finished)) => {
                let due =
                    finished + chrono::Duration::from_std(SCHEDULE_PERIOD).unwrap_or_default();
                (due - Utc::now()).to_std().ok()
            }
            Ok(None) => None,
            Err(e) => {
                warn!(error = %e, "backtest schedule check failed");
                Some(Duration::from_secs(60 * 60))
            }
        };
        if let Some(wait) = wait {
            tokio::time::sleep(wait).await;
            continue;
        }
        // A separate task so a panic inside a model cannot kill the loop.
        let task_pool = pool.clone();
        let symbols = config.symbols();
        let task =
            tokio::spawn(async move { execute(&task_pool, "schedule", Vec::new(), symbols).await });
        match task.await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => warn!(error = format!("{e:#}"), "scheduled backtest failed"),
            Err(e) => warn!(error = %e, "scheduled backtest aborted"),
        }
        // Failed runs retry in an hour rather than hammering the database.
        if last_finished(&pool)
            .await
            .ok()
            .flatten()
            .is_none_or(|f| Utc::now() - f > chrono::Duration::hours(24))
        {
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
    }
}

async fn last_finished(pool: &PgPool) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar("SELECT max(finished_at) FROM market.backtest_runs")
        .fetch_one(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: i64, hour: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap()
            + chrono::Duration::days(day)
            + chrono::Duration::hours(hour)
    }

    fn candle(open: DateTime<Utc>, hours: i64) -> Candle {
        Candle {
            open_time: open,
            close_time: open + chrono::Duration::hours(hours) - chrono::Duration::milliseconds(1),
            open: dec!(1),
            high: dec!(1),
            low: dec!(1),
            close: dec!(1),
            volume: dec!(1),
            quote_volume: dec!(1),
            trades: 1,
        }
    }

    #[test]
    fn folds_follow_the_boundaries_and_step() {
        // Test window starts 60d + 72h in, ends 30d later: 93d minimum.
        let first = at(0, 0);
        let folds = fold_windows(first, at(93, 0));
        assert_eq!(folds.len(), 1);
        let f = &folds[0];
        assert_eq!(f.train_start, first);
        assert_eq!(f.train_end, at(60, 0));
        assert_eq!(f.test_start, at(63, 0));
        assert_eq!(f.test_end, at(93, 0));

        // One hour short of a full test window: no fold.
        assert!(fold_windows(first, at(92, 23)).is_empty());

        // 30 days more data adds exactly one fold, stepped by 30 days.
        let folds = fold_windows(first, at(123, 0));
        assert_eq!(folds.len(), 2);
        assert_eq!(folds[1].index, 1);
        assert_eq!(folds[1].train_start, at(30, 0));
        assert_eq!(folds[1].test_start, at(93, 0));
        assert_eq!(folds[1].test_end, at(123, 0));
    }

    #[test]
    fn too_short_data_gives_zero_folds() {
        assert!(fold_windows(at(0, 0), at(10, 0)).is_empty());
        assert!(fold_windows(at(10, 0), at(5, 0)).is_empty());
    }

    #[test]
    fn trades_belong_to_the_fold_containing_their_publication() {
        let folds = fold_windows(at(0, 0), at(130, 0));
        assert_eq!(folds.len(), 2);
        assert_eq!(fold_of(&folds, at(62, 23)), None);
        assert_eq!(fold_of(&folds, at(63, 0)), Some(0));
        // Test windows are contiguous (30d test, 30d step): the boundary
        // belongs to the later fold.
        assert_eq!(fold_of(&folds, at(92, 23)), Some(0));
        assert_eq!(fold_of(&folds, at(93, 0)), Some(1));
        assert_eq!(fold_of(&folds, at(123, 0)), None);
    }

    #[test]
    fn window_never_includes_candles_after_t() {
        let candles: Vec<Candle> = (0..10).map(|h| candle(at(0, h), 1)).collect();
        let t = candles[4].close_time;
        let w = window(&candles, t, 100);
        assert_eq!(w.len(), 5);
        assert!(w.iter().all(|c| c.close_time <= t));
        // The cap keeps only the latest bars.
        let w = window(&candles, t, 2);
        assert_eq!(w.len(), 2);
        assert_eq!(w[1].close_time, t);
        // Before the first close: empty.
        assert!(window(&candles, candles[0].open_time, 5).is_empty());
    }

    #[test]
    fn context_slices_both_timeframes_at_t() {
        let hourly: Vec<Candle> = (0..48).map(|h| candle(at(0, h), 1)).collect();
        let daily: Vec<Candle> = (0..4).map(|d| candle(at(d, 0), 24)).collect();
        let pair = PairData {
            symbol: "XUSDT".into(),
            coin_class: CoinClass::Large,
            listing_complete: true,
            daily,
            hourly,
            spot_book: BookLiquidity::default(),
            futures: Some(FuturesInfo {
                futures_symbol: "XUSDT".into(),
                book: BookLiquidity::default(),
                funding: vec![(at(0, 8), dec!(0.0001)), (at(0, 16), dec!(0.0002))],
            }),
        };
        // Candle 30 opens day 1 06:00 and closes 06:59:59.999.
        let ctx = context_at(&pair, 30);
        let t = pair.hourly[30].close_time;
        assert!(ctx.hourly.iter().all(|c| c.close_time <= t));
        assert_eq!(ctx.hourly.last().unwrap().close_time, t);
        // Day 0 closed at day 0 23:59:59.999; day 1 is still open at t.
        assert_eq!(ctx.daily.len(), 1);
        assert!(ctx.daily.iter().all(|c| c.close_time <= t));
        assert_eq!(ctx.now, t + chrono::Duration::seconds(90));
        assert!(ctx.atr_1d.is_none() && ctx.atr_1d_percentile.is_none());
        assert_eq!(ctx.spot_book.updated_at, Some(ctx.now));
        let f = ctx.futures.unwrap();
        assert_eq!(f.funding_rate, Some(dec!(0.0002)));
        assert!(f.mark_price.is_none() && f.open_interest_usdt.is_none());
        assert_eq!(f.updated_at, ctx.now);
    }

    #[test]
    fn funding_lookup_uses_settled_rates_only() {
        let funding = vec![
            (at(0, 0), dec!(0.0001)),
            (at(0, 8), dec!(0.0002)),
            (at(0, 16), dec!(-0.0003)),
        ];
        assert_eq!(funding_rate_at(&funding, at(0, -1)), None);
        assert_eq!(funding_rate_at(&funding, at(0, 0)), Some(dec!(0.0001)));
        assert_eq!(funding_rate_at(&funding, at(0, 15)), Some(dec!(0.0002)));
        assert_eq!(funding_rate_at(&funding, at(5, 0)), Some(dec!(-0.0003)));
        // (from, to]: excludes the start, includes the end.
        assert_eq!(
            funding_between(&funding, at(0, 0), at(0, 16)),
            vec![dec!(0.0002), dec!(-0.0003)]
        );
        assert!(funding_between(&funding, at(0, 16), at(1, 0)).is_empty());
    }

    #[test]
    fn decisions_sit_on_the_grid_after_warm_up() {
        let hourly: Vec<Candle> = (0..24 * 40).map(|h| candle(at(0, h), 1)).collect();
        let daily: Vec<Candle> = (0..210).map(|d| candle(at(d - 200, 0), 24)).collect();
        let idx = decision_indices(&daily, &hourly);
        assert!(!idx.is_empty());
        // 30 days of hourly bars before the first decision.
        assert!(idx[0] + 1 >= 720);
        for &i in &idx {
            assert_eq!((hourly[i].open_time.timestamp() / 3600) % STRIDE_HOURS, 0);
        }
        assert!(idx.windows(2).all(|w| w[1] - w[0] == STRIDE_HOURS as usize));
        // Too few daily bars: nothing.
        assert!(decision_indices(&daily[..100], &hourly).is_empty());
    }

    #[test]
    fn open_trade_blocks_its_key_until_exit() {
        let mut open = OpenTrades::default();
        let key = ("futures", "long", "mtf_structural_v1");
        let other = ("futures", "short", "mtf_structural_v1");
        assert!(!open.is_open(&key, at(0, 0)));
        open.record(key, Some(at(1, 0)));
        assert!(open.is_open(&key, at(0, 12)));
        assert!(!open.is_open(&other, at(0, 12)));
        // Free again at the exit time itself.
        assert!(!open.is_open(&key, at(1, 0)));
        // A trade that never resolved blocks for good.
        open.record(other, None);
        assert!(open.is_open(&other, at(1000, 0)));
    }

    fn stats(n: u32, exp: Option<Decimal>, pf: Option<Decimal>, dd: Decimal) -> Stats {
        Stats {
            resolved: n,
            expectancy_r: exp,
            profit_factor: pf,
            max_drawdown_r: dd,
            ..Stats::default()
        }
    }

    #[test]
    fn promotion_needs_every_criterion() {
        let good = stats(80, Some(dec!(0.2)), Some(dec!(1.4)), dec!(8));
        assert_eq!(promote(5, &good), ("validated", vec![]));
        // Exactly on every bar still validates.
        let edge = stats(60, Some(dec!(0.15)), Some(dec!(1.25)), dec!(12));
        assert_eq!(promote(4, &edge).0, "validated");

        let (status, failed) = promote(3, &good);
        assert_eq!(status, "experimental_unproven");
        assert_eq!(failed, vec!["min_folds"]);

        let bad = stats(59, Some(dec!(0.14)), Some(dec!(1.24)), dec!(12.1));
        let (status, failed) = promote(4, &bad);
        assert_eq!(status, "experimental_unproven");
        assert_eq!(
            failed,
            vec!["min_trades", "expectancy", "profit_factor", "max_drawdown"]
        );
    }

    #[test]
    fn missing_profit_factor_passes_only_with_enough_trades() {
        let no_losses = stats(60, Some(dec!(1)), None, dec!(0));
        assert_eq!(promote(4, &no_losses).0, "validated");
        let few = stats(10, Some(dec!(1)), None, dec!(0));
        let (_, failed) = promote(4, &few);
        assert_eq!(failed, vec!["min_trades", "profit_factor"]);
        let no_expectancy = stats(0, None, None, dec!(0));
        assert!(promote(0, &no_expectancy).1.contains(&"expectancy"));
    }

    fn record(n: u32) -> StatsRecord {
        StatsRecord {
            resolved: n,
            expectancy_r: "0.2".into(),
            ..StatsRecord::default()
        }
    }

    fn sample_report() -> Report {
        Report {
            folds: fold_windows(at(0, 0), at(130, 0)),
            models: vec![ModelReport {
                strategy_id: "mtf_structural_v1".into(),
                market: "spot".into(),
                folds: vec![
                    FoldReport {
                        index: 0,
                        stats: record(3),
                    },
                    // A fold missing from the windows is dropped, not invented.
                    FoldReport {
                        index: 9,
                        stats: record(1),
                    },
                ],
                out_of_sample: record(4),
                status: "experimental_unproven".into(),
                failed_criteria: vec!["min_folds".into()],
                tiers: vec![TierRecord {
                    tier: "68-74".into(),
                    confidence_tier: "unverified".into(),
                    stats: record(4),
                }],
            }],
        }
    }

    #[test]
    fn report_round_trips_and_converts_to_pb() {
        let report = sample_report();
        let json = serde_json::to_string(&report).unwrap();
        let back: Report = serde_json::from_str(&json).unwrap();
        assert_eq!(back, report);

        let run = run_to_pb(
            7,
            at(1, 0),
            at(1, 2),
            "manual",
            &["BTCUSDT".to_owned()],
            &back,
        );
        assert_eq!(run.id, 7);
        assert_eq!(run.started_at, "2025-01-02T00:00:00Z");
        assert_eq!(run.finished_at, "2025-01-02T02:00:00Z");
        assert_eq!(run.trigger, "manual");
        assert_eq!(run.symbols, ["BTCUSDT"]);
        let m = &run.models[0];
        assert_eq!(m.strategy_id, "mtf_structural_v1");
        assert_eq!(m.status, "experimental_unproven");
        assert_eq!(m.failed_criteria, ["min_folds"]);
        assert_eq!(m.out_of_sample.as_ref().unwrap().resolved, 4);
        assert_eq!(m.folds.len(), 1);
        assert_eq!(m.folds[0].train_end, "2025-03-02T00:00:00Z");
        assert_eq!(m.folds[0].test_start, "2025-03-05T00:00:00Z");
        assert_eq!(m.folds[0].stats.as_ref().unwrap().resolved, 3);
        assert_eq!(m.tiers[0].tier, "68-74");
        assert_eq!(m.tiers[0].stats.as_ref().unwrap().expectancy_r, "0.2");
    }

    /// Depends on lane B (`calibration::summarize`, `tiers`, `stats_to_pb`).
    #[test]
    fn model_report_assigns_trades_to_folds_and_sorts_oos() {
        let folds = fold_windows(at(0, 0), at(130, 0));
        let mk = |published: DateTime<Utc>, net: Decimal| SimTrade {
            market: AccountMarket::Spot,
            strategy_id: "mtf_structural_v1",
            published_at: published,
            trade: Trade {
                outcome: resolver::Outcome::HitTarget,
                net_r: net,
                mfe_r: dec!(2),
                mae_r: dec!(0),
                raw_score: 70,
                coin_class: "core".into(),
                resolved_at: published + chrono::Duration::hours(5),
            },
        };
        let trades = [
            mk(at(10, 0), dec!(1)),   // before every test window
            mk(at(70, 0), dec!(2)),   // fold 0
            mk(at(100, 0), dec!(-1)), // fold 1
        ];
        let refs: Vec<&SimTrade> = trades.iter().collect();
        let report = model_report("mtf_structural_v1", AccountMarket::Spot, &folds, &refs);
        assert_eq!(report.folds.len(), 2);
        assert_eq!(report.folds[0].stats.resolved, 1);
        assert_eq!(report.folds[1].stats.resolved, 1);
        assert_eq!(report.out_of_sample.resolved, 2);
        assert_eq!(report.status, "experimental_unproven");
    }
}
