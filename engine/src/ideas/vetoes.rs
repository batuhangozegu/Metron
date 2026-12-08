//! The six hard veto gates (section 4.1). Any veto suppresses the
//! candidate, whatever its score.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use rust_decimal::dec;

use super::{AccountMarket, Candidate, Hazard, Side, Veto, decimal_string};
use crate::market::classify::CoinClass;

/// The last closed hourly candle may be at most this old.
const MAX_CANDLE_AGE_MINUTES: i64 = 65;
/// Telemetry rows older than this are treated as missing.
const MAX_TELEMETRY_AGE_HOURS: i64 = 2;
const MIN_DAILY_BARS: usize = 200;
const MIN_DAILY_BARS_YOUNG_LISTING: usize = 60;
const MIN_HOURLY_BARS: usize = 500;
const MAX_SLIPPAGE_BPS: Decimal = dec!(35);
const MAX_SPREAD_BPS: Decimal = dec!(25);
/// A spread within this factor of one tick counts as tick-limited.
const TICK_TOLERANCE: Decimal = dec!(1.05);
const FUNDING_CROWDING: Decimal = dec!(0.0005);
const OVEREXTENSION_ATR: Decimal = dec!(2.2);
const MACRO_WINDOW_MINUTES: i64 = 120;

/// Every gate the candidate fails, in gate order. Empty means it may be
/// published if its score clears the threshold.
pub fn evaluate(candidate: &Candidate<'_>, hazards: &[Hazard]) -> Vec<Veto> {
    let mut vetoes = Vec::new();
    vetoes.extend(data_freshness(candidate));
    vetoes.extend(btc_panic(candidate));
    vetoes.extend(liquidity(candidate));
    vetoes.extend(funding_crowding(candidate));
    vetoes.extend(overextension(candidate));
    vetoes.extend(event_hazard(candidate, hazards));
    vetoes
}

/// Collects the failed conditions of one gate before it becomes a [`Veto`].
#[derive(Default)]
struct Failures {
    metrics: BTreeMap<String, String>,
    en: Vec<String>,
    tr: Vec<String>,
}

impl Failures {
    fn metric(&mut self, key: &str, value: impl Into<String>) {
        self.metrics.insert(key.to_owned(), value.into());
    }

    fn fail(&mut self, en: impl Into<String>, tr: impl Into<String>) {
        self.en.push(en.into());
        self.tr.push(tr.into());
    }

    fn into_veto(self, gate: &'static str) -> Option<Veto> {
        if self.en.is_empty() {
            return None;
        }
        Some(Veto {
            gate,
            metrics: self.metrics,
            message_en: self.en.join(" "),
            message_tr: self.tr.join(" "),
        })
    }
}

fn single(gate: &'static str, metrics: &[(&str, String)], en: String, tr: String) -> Option<Veto> {
    Some(Veto {
        gate,
        metrics: metrics
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
        message_en: en,
        message_tr: tr,
    })
}

fn older_than(now: DateTime<Utc>, at: DateTime<Utc>, age: Duration) -> bool {
    now - at > age
}

fn data_freshness(c: &Candidate<'_>) -> Option<Veto> {
    let (ctx, f) = (c.ctx, c.features);
    let mut out = Failures::default();

    match f.last_hour_close_time {
        None => {
            out.metric("last_hour_close_time", "none");
            out.fail(
                "No closed hourly candle is available.",
                "Kapanmış saatlik mum yok.",
            );
        }
        Some(t) if older_than(ctx.now, t, Duration::minutes(MAX_CANDLE_AGE_MINUTES)) => {
            let minutes = (ctx.now - t).num_minutes();
            out.metric("last_hour_close_age_minutes", minutes.to_string());
            out.fail(
                format!(
                    "The latest hourly candle closed {minutes} minutes ago (limit {MAX_CANDLE_AGE_MINUTES}); candle sync is stale."
                ),
                format!(
                    "Son saatlik mum {minutes} dakika önce kapandı (sınır {MAX_CANDLE_AGE_MINUTES}); mum senkronu eski."
                ),
            );
        }
        Some(_) => {}
    }

    if ctx.coin_class == CoinClass::Stable {
        out.metric("coin_class", "stable");
        out.fail(
            "Stablecoins are not traded for directional ideas.",
            "Stabil coinler yönlü fikirler için işlem görmez.",
        );
    }

    let daily_ok = f.daily_bars >= MIN_DAILY_BARS
        || (ctx.listing_complete && f.daily_bars >= MIN_DAILY_BARS_YOUNG_LISTING);
    if !daily_ok {
        out.metric("daily_bars", f.daily_bars.to_string());
        out.metric("listing_complete", ctx.listing_complete.to_string());
        out.fail(
            format!(
                "Only {} daily bars; {MIN_DAILY_BARS} are needed (or {MIN_DAILY_BARS_YOUNG_LISTING} for a fully backfilled young listing).",
                f.daily_bars
            ),
            format!(
                "Yalnızca {} günlük mum var; {MIN_DAILY_BARS} gerekir (ya da tamamen geriye doldurulmuş yeni listelemelerde {MIN_DAILY_BARS_YOUNG_LISTING}).",
                f.daily_bars
            ),
        );
    }

    if f.hourly_bars < MIN_HOURLY_BARS {
        out.metric("hourly_bars", f.hourly_bars.to_string());
        out.fail(
            format!(
                "Only {} hourly bars; {MIN_HOURLY_BARS} are needed.",
                f.hourly_bars
            ),
            format!(
                "Yalnızca {} saatlik mum var; {MIN_HOURLY_BARS} gerekir.",
                f.hourly_bars
            ),
        );
    }

    if c.market == AccountMarket::Futures {
        match &ctx.futures {
            None => {
                out.metric("futures", "none");
                out.fail(
                    "This pair has no USDT-M perpetual.",
                    "Bu paritenin USDT-M vadeli kontratı yok.",
                );
            }
            Some(fut) => {
                if older_than(
                    ctx.now,
                    fut.updated_at,
                    Duration::hours(MAX_TELEMETRY_AGE_HOURS),
                ) {
                    let minutes = (ctx.now - fut.updated_at).num_minutes();
                    out.metric("futures_age_minutes", minutes.to_string());
                    out.fail(
                        format!(
                            "Futures telemetry is {minutes} minutes old (limit {} minutes).",
                            MAX_TELEMETRY_AGE_HOURS * 60
                        ),
                        format!(
                            "Vadeli telemetri {minutes} dakikalık (sınır {} dakika).",
                            MAX_TELEMETRY_AGE_HOURS * 60
                        ),
                    );
                }
                if fut.funding_rate.is_none() {
                    out.metric("funding_rate", "none");
                    out.fail("The funding rate is missing.", "Fonlama oranı eksik.");
                }
            }
        }
    }

    out.into_veto("data_freshness")
}

fn btc_panic(c: &Candidate<'_>) -> Option<Veto> {
    if c.market == AccountMarket::Spot && c.side == Side::Long && c.backdrop.spot_longs_halted {
        let mut metrics = vec![("spot_longs_halted", "true".to_owned())];
        if let Some(p) = c.backdrop.btc_atr_percentile {
            metrics.push(("btc_atr_percentile", decimal_string(p)));
        }
        return single(
            "btc_panic",
            &metrics,
            "BTC is in a panic regime (volatility extreme and price below a falling EMA50); spot longs are halted: Retreat-to-Cash.".into(),
            "BTC panik rejiminde (aşırı oynaklık ve düşen EMA50 altında fiyat); spot alımlar durduruldu: Nakite Çekil.".into(),
        );
    }
    None
}

fn liquidity(c: &Candidate<'_>) -> Option<Veto> {
    let (ctx, f) = (c.ctx, c.features);
    let (book, label) = match c.market {
        AccountMarket::Spot => (&ctx.spot_book, "spot"),
        AccountMarket::Futures => (&ctx.futures.as_ref()?.book, "futures"),
    };
    let mut out = Failures::default();
    out.metric("market", label);

    let fresh_at = book
        .updated_at
        .filter(|t| !older_than(ctx.now, *t, Duration::hours(MAX_TELEMETRY_AGE_HOURS)));
    if fresh_at.is_none() {
        out.metric(
            "book_updated_at",
            book.updated_at
                .map_or("none".to_owned(), |t| t.to_rfc3339()),
        );
        out.fail(
            format!("The {label} order book snapshot is missing or older than {MAX_TELEMETRY_AGE_HOURS} hours."),
            format!("{label} emir defteri görüntüsü eksik ya da {MAX_TELEMETRY_AGE_HOURS} saatten eski."),
        );
    }

    match book.spread_bps {
        None => {
            out.metric("spread_bps", "none");
            out.fail(
                format!("The {label} spread is unknown."),
                format!("{label} spread bilinmiyor."),
            );
        }
        Some(spread) if spread > MAX_SPREAD_BPS => {
            let tick_bps = book
                .tick_size
                .filter(|_| f.close_1h > Decimal::ZERO)
                .and_then(|tick| tick.checked_mul(Decimal::from(10_000)))
                .and_then(|x| x.checked_div(f.close_1h));
            let tick_limited = tick_bps.is_some_and(|t| spread <= t * TICK_TOLERANCE);
            if !tick_limited {
                out.metric("spread_bps", decimal_string(spread));
                if let Some(t) = tick_bps {
                    out.metric("tick_bps", decimal_string(t.round_dp(4)));
                }
                out.fail(
                    format!(
                        "The {label} spread is {} bps (limit {MAX_SPREAD_BPS}) and is wider than one tick.",
                        decimal_string(spread.round_dp(2))
                    ),
                    format!(
                        "{label} spread {} bps (sınır {MAX_SPREAD_BPS}) ve tek bir tick'ten geniş.",
                        decimal_string(spread.round_dp(2))
                    ),
                );
            }
        }
        Some(_) => {}
    }

    if book.depth_covers_10k == Some(false) || book.slippage_10k_bps.is_none() {
        out.metric(
            "depth_covers_10k",
            book.depth_covers_10k
                .map_or("none".to_owned(), |b| b.to_string()),
        );
        out.fail(
            format!("The {label} book cannot absorb 10,000 USDT within 20 levels."),
            format!("{label} defteri 20 kademede 10.000 USDT'yi karşılayamıyor."),
        );
    } else if let Some(slip) = book.slippage_10k_bps.filter(|s| *s > MAX_SLIPPAGE_BPS) {
        out.metric("slippage_10k_bps", decimal_string(slip));
        out.fail(
            format!(
                "Slippage for 10,000 USDT is {} bps on {label} (limit {MAX_SLIPPAGE_BPS}).",
                decimal_string(slip.round_dp(2))
            ),
            format!(
                "{label} piyasasında 10.000 USDT için kayma {} bps (sınır {MAX_SLIPPAGE_BPS}).",
                decimal_string(slip.round_dp(2))
            ),
        );
    }

    out.into_veto("liquidity")
}

fn funding_crowding(c: &Candidate<'_>) -> Option<Veto> {
    if c.market != AccountMarket::Futures {
        return None;
    }
    let rate = c.ctx.futures.as_ref()?.funding_rate?;
    let crowded = match c.side {
        Side::Long => rate > FUNDING_CROWDING,
        Side::Short => rate < -FUNDING_CROWDING,
    };
    if !crowded {
        return None;
    }
    let pct = decimal_string((rate * Decimal::ONE_HUNDRED).round_dp(4));
    let (side_en, side_tr) = match c.side {
        Side::Long => ("longs", "uzun pozisyonlar"),
        Side::Short => ("shorts", "kısa pozisyonlar"),
    };
    single(
        "funding_crowding",
        &[
            ("funding_rate", decimal_string(rate)),
            ("side", c.side.as_str().to_owned()),
        ],
        format!(
            "Funding is {pct}% per 8h: {side_en} are crowded (limit 0.05%), so this side pays a heavy premium."
        ),
        format!(
            "Fonlama 8 saatte %{pct}: {side_tr} kalabalık (sınır %0,05); bu yön yüksek prim öder."
        ),
    )
}

fn overextension(c: &Candidate<'_>) -> Option<Veto> {
    let f = c.features;
    let (ema, atr) = (f.ema21_1h?, f.atr_1h?);
    let stretch = match c.side {
        Side::Long => f.close_1h - ema,
        Side::Short => ema - f.close_1h,
    };
    if stretch <= OVEREXTENSION_ATR * atr {
        return None;
    }
    let mut metrics = vec![
        ("close_1h", decimal_string(f.close_1h)),
        ("ema21_1h", decimal_string(ema)),
        ("atr_1h", decimal_string(atr)),
    ];
    let multiple = stretch
        .checked_div(atr)
        .map(|m| decimal_string(m.round_dp(2)));
    if let Some(m) = &multiple {
        metrics.push(("stretch_atr", m.clone()));
    }
    let shown = multiple.unwrap_or_else(|| decimal_string(stretch));
    single(
        "overextension",
        &metrics,
        format!(
            "Price is {shown} hourly ATR beyond the 21-hour EMA (limit {OVEREXTENSION_ATR}); entering now would chase the move."
        ),
        format!(
            "Fiyat 21 saatlik EMA'nın {shown} saatlik ATR ötesinde (sınır {OVEREXTENSION_ATR}); şimdi girmek hareketi kovalamak olur."
        ),
    )
}

fn event_hazard(c: &Candidate<'_>, hazards: &[Hazard]) -> Option<Veto> {
    let now = c.ctx.now;
    let window_end = now + Duration::minutes(MACRO_WINDOW_MINUTES);
    for h in hazards {
        let asset_hazard = h.symbol.as_deref() == Some(c.ctx.symbol.as_str())
            && matches!(h.category.as_str(), "hack_exploit" | "delisting" | "depeg");
        let macro_hazard = h.symbol.is_none()
            && h.category == "macro_release"
            && h.starts_at >= now
            && h.starts_at <= window_end;
        if asset_hazard {
            return single(
                "event_hazard",
                &[
                    ("category", h.category.clone()),
                    ("starts_at", h.starts_at.to_rfc3339()),
                ],
                format!(
                    "A {} event is flagged for {}; no new ideas while it stands.",
                    h.category.replace('_', " "),
                    c.ctx.symbol
                ),
                format!(
                    "{} için {} olayı işaretlendi; bu sürerken yeni fikir yok.",
                    c.ctx.symbol,
                    category_tr(&h.category)
                ),
            );
        }
        if macro_hazard {
            let minutes = (h.starts_at - now).num_minutes();
            return single(
                "event_hazard",
                &[
                    ("category", h.category.clone()),
                    ("starts_at", h.starts_at.to_rfc3339()),
                    ("minutes_until", minutes.to_string()),
                ],
                format!(
                    "A macro release is due in {minutes} minutes (window {MACRO_WINDOW_MINUTES}); volatility spikes are likely."
                ),
                format!(
                    "{minutes} dakika içinde makro veri açıklanacak (pencere {MACRO_WINDOW_MINUTES}); ani oynaklık beklenir."
                ),
            );
        }
    }
    None
}

fn category_tr(category: &str) -> &'static str {
    match category {
        "hack_exploit" => "hack/istismar",
        "delisting" => "listeden çıkarma",
        "depeg" => "depeg",
        _ => "olay",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ideas::{Backdrop, BookLiquidity, Features, FuturesSnapshot, Regime, SymbolContext};
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, 1, 12, 30, 0).unwrap()
    }

    fn good_book() -> BookLiquidity {
        BookLiquidity {
            spread_bps: Some(dec!(2)),
            slippage_10k_bps: Some(dec!(4)),
            depth_covers_10k: Some(true),
            tick_size: Some(dec!(0.01)),
            updated_at: Some(now() - Duration::minutes(10)),
        }
    }

    fn ctx() -> SymbolContext {
        SymbolContext {
            symbol: "ETHUSDT".into(),
            coin_class: CoinClass::Core,
            now: now(),
            daily: Vec::new(),
            hourly: Vec::new(),
            listing_complete: false,
            atr_1d: None,
            atr_1d_percent: None,
            atr_1d_percentile: None,
            spot_book: good_book(),
            futures: Some(FuturesSnapshot {
                futures_symbol: "ETHUSDT".into(),
                mark_price: Some(dec!(3000)),
                funding_rate: Some(dec!(0.0001)),
                open_interest_usdt: None,
                open_interest_usdt_24h_ago: None,
                max_leverage: None,
                book: good_book(),
                updated_at: now() - Duration::minutes(10),
            }),
        }
    }

    fn features() -> Features {
        Features {
            daily_bars: 300,
            hourly_bars: 2000,
            last_hour_close_time: Some(now() - Duration::minutes(30)),
            close_1h: dec!(3000),
            ema21_1h: Some(dec!(2990)),
            atr_1h: Some(dec!(10)),
            ..Features::default()
        }
    }

    fn run(
        ctx: &SymbolContext,
        features: &Features,
        backdrop: &Backdrop,
        market: AccountMarket,
        side: Side,
        hazards: &[Hazard],
    ) -> Vec<Veto> {
        let candidate = Candidate {
            ctx,
            features,
            backdrop,
            regime: Regime::HealthyTrend,
            market,
            side,
        };
        evaluate(&candidate, hazards)
    }

    fn gates(vetoes: &[Veto]) -> Vec<&'static str> {
        vetoes.iter().map(|v| v.gate).collect()
    }

    #[test]
    fn clean_candidate_has_no_vetoes() {
        let (c, f, b) = (ctx(), features(), Backdrop::default());
        for market in [AccountMarket::Spot, AccountMarket::Futures] {
            for side in [Side::Long, Side::Short] {
                assert!(run(&c, &f, &b, market, side, &[]).is_empty());
            }
        }
    }

    #[test]
    fn stale_candle_and_missing_close_time() {
        let (c, b) = (ctx(), Backdrop::default());
        let mut f = features();
        f.last_hour_close_time = Some(now() - Duration::minutes(66));
        let v = run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]);
        assert_eq!(gates(&v), ["data_freshness"]);
        assert_eq!(v[0].metrics["last_hour_close_age_minutes"], "66");
        f.last_hour_close_time = Some(now() - Duration::minutes(65));
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());
        f.last_hour_close_time = None;
        let v = run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]);
        assert_eq!(gates(&v), ["data_freshness"]);
    }

    #[test]
    fn stablecoin_is_vetoed() {
        let mut c = ctx();
        c.coin_class = CoinClass::Stable;
        let v = run(
            &c,
            &features(),
            &Backdrop::default(),
            AccountMarket::Spot,
            Side::Long,
            &[],
        );
        assert_eq!(gates(&v), ["data_freshness"]);
        assert_eq!(v[0].metrics["coin_class"], "stable");
    }

    #[test]
    fn history_requirements() {
        let (mut c, mut f, b) = (ctx(), features(), Backdrop::default());
        f.daily_bars = 199;
        assert_eq!(
            gates(&run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[])),
            ["data_freshness"]
        );
        f.daily_bars = 60;
        assert_eq!(
            gates(&run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[])),
            ["data_freshness"]
        );
        c.listing_complete = true;
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());
        f.daily_bars = 59;
        assert_eq!(
            gates(&run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[])),
            ["data_freshness"]
        );
        f.daily_bars = 300;
        f.hourly_bars = 499;
        let v = run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]);
        assert_eq!(v[0].metrics["hourly_bars"], "499");
    }

    #[test]
    fn futures_data_requirements() {
        let (mut c, f, b) = (ctx(), features(), Backdrop::default());
        c.futures.as_mut().unwrap().updated_at = now() - Duration::minutes(121);
        let v = run(&c, &f, &b, AccountMarket::Futures, Side::Long, &[]);
        assert_eq!(gates(&v), ["data_freshness"]);
        // The same stale row does not matter for spot.
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());

        let mut c = ctx();
        c.futures.as_mut().unwrap().funding_rate = None;
        let v = run(&c, &f, &b, AccountMarket::Futures, Side::Short, &[]);
        assert_eq!(gates(&v), ["data_freshness"]);
        assert_eq!(v[0].metrics["funding_rate"], "none");

        // No perpetual: only gate 1 fires; liquidity is skipped.
        let mut c = ctx();
        c.futures = None;
        let v = run(&c, &f, &b, AccountMarket::Futures, Side::Long, &[]);
        assert_eq!(gates(&v), ["data_freshness"]);
        assert_eq!(v[0].metrics["futures"], "none");
    }

    #[test]
    fn btc_panic_halts_spot_longs_only() {
        let (c, f) = (ctx(), features());
        let b = Backdrop {
            spot_longs_halted: true,
            btc_atr_percentile: Some(dec!(95)),
            ..Backdrop::default()
        };
        let v = run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]);
        assert_eq!(gates(&v), ["btc_panic"]);
        assert!(v[0].message_en.contains("Retreat-to-Cash"));
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Short, &[]).is_empty());
        assert!(run(&c, &f, &b, AccountMarket::Futures, Side::Long, &[]).is_empty());
    }

    #[test]
    fn liquidity_thresholds() {
        let (f, b) = (features(), Backdrop::default());
        let spot = |edit: &dyn Fn(&mut BookLiquidity)| {
            let mut c = ctx();
            edit(&mut c.spot_book);
            run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[])
        };
        assert!(spot(&|_| {}).is_empty());
        assert_eq!(gates(&spot(&|k| k.spread_bps = None)), ["liquidity"]);
        assert_eq!(gates(&spot(&|k| k.updated_at = None)), ["liquidity"]);
        assert_eq!(
            gates(&spot(
                &|k| k.updated_at = Some(now() - Duration::minutes(121))
            )),
            ["liquidity"]
        );
        assert_eq!(
            gates(&spot(&|k| k.depth_covers_10k = Some(false))),
            ["liquidity"]
        );
        assert_eq!(gates(&spot(&|k| k.slippage_10k_bps = None)), ["liquidity"]);
        assert_eq!(
            gates(&spot(&|k| k.slippage_10k_bps = Some(dec!(35.5)))),
            ["liquidity"]
        );
        assert!(spot(&|k| k.slippage_10k_bps = Some(dec!(35))).is_empty());
        // Wide spread beyond one tick (0.01 on 3000 is 0.033 bps).
        let v = spot(&|k| k.spread_bps = Some(dec!(26)));
        assert_eq!(gates(&v), ["liquidity"]);
        assert_eq!(v[0].metrics["spread_bps"], "26");
        assert!(spot(&|k| k.spread_bps = Some(dec!(25))).is_empty());
    }

    #[test]
    fn pepe_tick_limited_spread_passes() {
        // PEPE: tick 1e-8 on a price of 3.7e-6 is about 27 bps by itself.
        let mut c = ctx();
        c.symbol = "PEPEUSDT".into();
        c.spot_book.tick_size = Some(dec!(0.00000001));
        c.spot_book.spread_bps = Some(dec!(27.03));
        let mut f = features();
        f.close_1h = dec!(0.0000037);
        f.ema21_1h = Some(dec!(0.0000037));
        f.atr_1h = Some(dec!(0.0000001));
        let b = Backdrop::default();
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());
        // Two ticks wide is a genuinely wide spread.
        c.spot_book.spread_bps = Some(dec!(54.06));
        assert_eq!(
            gates(&run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[])),
            ["liquidity"]
        );
        // Without a known tick the wide spread stands.
        c.spot_book.spread_bps = Some(dec!(27.03));
        c.spot_book.tick_size = None;
        assert_eq!(
            gates(&run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[])),
            ["liquidity"]
        );
    }

    #[test]
    fn futures_liquidity_uses_the_futures_book() {
        let (mut c, f, b) = (ctx(), features(), Backdrop::default());
        c.futures.as_mut().unwrap().book.slippage_10k_bps = Some(dec!(80));
        let v = run(&c, &f, &b, AccountMarket::Futures, Side::Long, &[]);
        assert_eq!(gates(&v), ["liquidity"]);
        assert_eq!(v[0].metrics["market"], "futures");
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());
    }

    #[test]
    fn funding_crowding_by_side() {
        let (f, b) = (features(), Backdrop::default());
        let with_rate = |rate: Decimal, side: Side| {
            let mut c = ctx();
            c.futures.as_mut().unwrap().funding_rate = Some(rate);
            run(&c, &f, &b, AccountMarket::Futures, side, &[])
        };
        assert_eq!(
            gates(&with_rate(dec!(0.0006), Side::Long)),
            ["funding_crowding"]
        );
        assert!(with_rate(dec!(0.0005), Side::Long).is_empty());
        assert!(with_rate(dec!(0.0006), Side::Short).is_empty());
        assert_eq!(
            gates(&with_rate(dec!(-0.0006), Side::Short)),
            ["funding_crowding"]
        );
        assert!(with_rate(dec!(-0.0005), Side::Short).is_empty());
        assert!(with_rate(dec!(-0.0006), Side::Long).is_empty());
        // Spot ignores funding entirely.
        let mut c = ctx();
        c.futures.as_mut().unwrap().funding_rate = Some(dec!(0.01));
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());
    }

    #[test]
    fn overextension_by_side() {
        let (c, b) = (ctx(), Backdrop::default());
        let mut f = features();
        // atr 10: limit is 22 away from the EMA.
        f.close_1h = dec!(3012);
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());
        f.close_1h = dec!(3012.5);
        assert_eq!(
            gates(&run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[])),
            ["overextension"]
        );
        let v = run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]);
        assert_eq!(v[0].metrics["stretch_atr"], "2.25");
        // Price far above the EMA is no problem for a short.
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Short, &[]).is_empty());
        f.close_1h = dec!(2967);
        assert_eq!(
            gates(&run(&c, &f, &b, AccountMarket::Spot, Side::Short, &[])),
            ["overextension"]
        );
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[]).is_empty());
        // Missing indicators skip the gate.
        f.atr_1h = None;
        assert!(run(&c, &f, &b, AccountMarket::Spot, Side::Short, &[]).is_empty());
    }

    #[test]
    fn event_hazards() {
        let (c, f, b) = (ctx(), features(), Backdrop::default());
        let hazard = |symbol: Option<&str>, category: &str, offset: Duration| Hazard {
            symbol: symbol.map(str::to_owned),
            category: category.to_owned(),
            starts_at: now() + offset,
        };
        let eval = |h: Hazard| run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[h]);

        // Asset hazards apply whenever they exist, even long past.
        for category in ["hack_exploit", "delisting", "depeg"] {
            let v = eval(hazard(Some("ETHUSDT"), category, Duration::days(-3)));
            assert_eq!(gates(&v), ["event_hazard"], "{category}");
        }
        assert!(eval(hazard(Some("BTCUSDT"), "hack_exploit", Duration::zero())).is_empty());
        assert!(eval(hazard(Some("ETHUSDT"), "macro_release", Duration::zero())).is_empty());

        // Macro releases: [now, now + 120 min].
        assert_eq!(
            gates(&eval(hazard(None, "macro_release", Duration::minutes(120)))),
            ["event_hazard"]
        );
        assert_eq!(
            gates(&eval(hazard(None, "macro_release", Duration::zero()))),
            ["event_hazard"]
        );
        assert!(eval(hazard(None, "macro_release", Duration::minutes(121))).is_empty());
        assert!(eval(hazard(None, "macro_release", Duration::minutes(-1))).is_empty());
        assert!(eval(hazard(None, "hack_exploit", Duration::minutes(10))).is_empty());
    }

    #[test]
    fn vetoes_come_in_gate_order_with_turkish_text() {
        let mut c = ctx();
        c.coin_class = CoinClass::Small;
        c.spot_book.slippage_10k_bps = Some(dec!(90));
        let mut f = features();
        f.hourly_bars = 10;
        f.close_1h = dec!(3100);
        let b = Backdrop {
            spot_longs_halted: true,
            ..Backdrop::default()
        };
        let h = Hazard {
            symbol: Some("ETHUSDT".into()),
            category: "delisting".into(),
            starts_at: now(),
        };
        let v = run(&c, &f, &b, AccountMarket::Spot, Side::Long, &[h]);
        assert_eq!(
            gates(&v),
            [
                "data_freshness",
                "btc_panic",
                "liquidity",
                "overextension",
                "event_hazard"
            ]
        );
        for veto in &v {
            assert!(!veto.message_en.is_empty());
            assert!(!veto.message_tr.is_empty());
            assert!(!veto.message_tr.contains('?'));
        }
        assert!(v[4].message_tr.contains("listeden çıkarma"));
    }
}
