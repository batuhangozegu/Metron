//! `mtf_structural_v1`: the four-factor orthogonal scoring model (section 4.3).
//!
//! Four buckets worth 30 + 30 + 20 + 20 = 100 points: multi-timeframe trend,
//! entry timing (pullback or squeeze), regime efficiency and
//! volume / relative strength / positioning. Shorts are the exact mirror of
//! longs. Every bucket stores a bilingual sentence and the metrics it used.

use std::collections::BTreeMap;

use rust_decimal::{Decimal, RoundingStrategy, dec};

use super::{
    AccountMarket, Candidate, CandidateSignal, Features, Reason, Regime, Side, SignalModel,
    decimal_string,
};

pub struct MtfStructuralV1;

impl SignalModel for MtfStructuralV1 {
    fn id(&self) -> &'static str {
        "mtf_structural_v1"
    }

    fn evaluate(&self, candidate: &Candidate<'_>) -> Option<CandidateSignal> {
        if candidate.regime.suppresses_ideas() {
            return None;
        }
        if candidate.market == AccountMarket::Spot && candidate.side == Side::Short {
            return None;
        }
        let long = candidate.side == Side::Long;
        let f = candidate.features;

        let trend = trend_reason(f, long);
        let (entry, setup) = entry_reason(f, long, candidate.regime);
        let efficiency = efficiency_reason(f, long);
        let volume = volume_reason(candidate, long, setup);

        let reasons = vec![trend, entry, efficiency, volume];
        let raw_score = reasons.iter().map(|r| r.score).sum();
        Some(CandidateSignal {
            strategy_id: self.id(),
            raw_score,
            setup,
            reasons,
        })
    }
}

/// Every model the publisher runs live.
pub fn registry() -> Vec<Box<dyn SignalModel>> {
    vec![Box::new(MtfStructuralV1)]
}

/// Every model the walk-forward backtester compares: the live model plus the
/// forecasting baselines.
pub fn comparison_models() -> Vec<Box<dyn SignalModel>> {
    vec![
        Box::new(MtfStructuralV1),
        Box::new(super::baselines::RidgeArxV1),
        Box::new(super::baselines::HoltDampedV1),
    ]
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// `a` is beyond `b` in the trade direction (above for long, below for short).
fn beyond(long: bool, a: Decimal, b: Decimal) -> bool {
    if long { a > b } else { a < b }
}

fn put(map: &mut BTreeMap<String, String>, key: &str, value: Option<Decimal>) {
    if let Some(v) = value {
        put_d(map, key, v);
    }
}

fn put_d(map: &mut BTreeMap<String, String>, key: &str, value: Decimal) {
    map.insert(
        key.to_string(),
        decimal_string(value.round_dp_with_strategy(4, RoundingStrategy::MidpointNearestEven)),
    );
}

fn en_num(value: Decimal, dp: u32) -> String {
    value
        .round_dp_with_strategy(dp, RoundingStrategy::MidpointNearestEven)
        .to_string()
}

fn tr_num(value: Decimal, dp: u32) -> String {
    en_num(value, dp).replace('.', ",")
}

fn en_opt(value: Option<Decimal>, dp: u32) -> String {
    value.map_or_else(|| "n/a".to_string(), |v| en_num(v, dp))
}

fn tr_opt(value: Option<Decimal>, dp: u32) -> String {
    value.map_or_else(|| "yok".to_string(), |v| tr_num(v, dp))
}

/// Joins clauses into one sentence: first letter capitalised, clauses
/// separated by "; ", closed with a period.
fn sentence(parts: &[String]) -> String {
    let joined = parts.join("; ");
    let mut chars = joined.chars();
    let mut out = match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    };
    out.push('.');
    out
}

fn reason(
    factor_id: &'static str,
    score: u32,
    max_score: u32,
    metrics: BTreeMap<String, String>,
    en: &[String],
    tr: &[String],
) -> Reason {
    Reason {
        factor_id,
        score: score.min(max_score),
        max_score,
        metrics,
        message_en: sentence(en),
        message_tr: sentence(tr),
    }
}

// ---------------------------------------------------------------------------
// Factor 1: multi-timeframe trend (30)
// ---------------------------------------------------------------------------

fn slope_points(s: Decimal) -> u32 {
    if s <= dec!(0.05) {
        0
    } else if s >= dec!(0.25) {
        10
    } else {
        let raw = (dec!(10) * (s - dec!(0.05)) / dec!(0.20)).floor();
        u32::try_from(raw.mantissa().clamp(0, 10)).unwrap_or(0)
    }
}

fn trend_reason(f: &Features, long: bool) -> Reason {
    let mut score = 0;
    let mut en = Vec::new();
    let mut tr = Vec::new();

    // a) daily EMA stack
    let (e_dir, t_dir) = if long {
        ("above", "üzerinde")
    } else {
        ("below", "altında")
    };
    let stack_full = match (f.ema50_1d, f.ema200_1d) {
        (Some(e50), Some(e200)) => beyond(long, f.close_1d, e50) && beyond(long, e50, e200),
        _ => false,
    };
    let stack_young = match (f.ema20_1d, f.ema50_1d, f.ema200_1d) {
        (Some(e20), Some(e50), None) => beyond(long, f.close_1d, e20) && beyond(long, e20, e50),
        _ => false,
    };
    if stack_full {
        score += 12;
        en.push(format!("Daily close {e_dir} EMA50 {e_dir} EMA200"));
        tr.push(format!(
            "Günlük kapanış EMA50'nin, EMA50 de EMA200'ün {t_dir}"
        ));
    } else if stack_young {
        score += 8;
        en.push(format!(
            "Daily close {e_dir} EMA20 {e_dir} EMA50 (young listing, no EMA200)"
        ));
        tr.push(format!(
            "Günlük kapanış EMA20'nin, EMA20 de EMA50'nin {t_dir} (yeni listeleme, EMA200 yok)"
        ));
    } else {
        en.push("Daily EMA stack is not aligned".to_string());
        tr.push("Günlük EMA dizilimi uyumlu değil".to_string());
    }

    // b) 5-day EMA20 slope in ATR units
    let signed_slope = f.slope_1d.map(|s| if long { s } else { -s });
    let slope_score = signed_slope.map_or(0, slope_points);
    score += slope_score;
    en.push(format!(
        "5-day EMA20 slope {} ATR ({slope_score} of 10 points)",
        en_opt(f.slope_1d, 2)
    ));
    tr.push(format!(
        "5 günlük EMA20 eğimi {} ATR (10 puanın {slope_score}'i)",
        tr_opt(f.slope_1d, 2)
    ));

    // c) hourly alignment
    let hourly_ok = match (f.ema50_1h, f.ema21_1h, f.ema21_1h_prev) {
        (Some(e50), Some(e21), Some(prev)) => {
            beyond(long, f.close_1h, e50) && beyond(long, e21, prev)
        }
        _ => false,
    };
    if hourly_ok {
        score += 8;
        if long {
            en.push("hourly close above a rising EMA21".to_string());
            tr.push("saatlik kapanış yükselen EMA21'in üzerinde".to_string());
        } else {
            en.push("hourly close below a falling EMA21".to_string());
            tr.push("saatlik kapanış düşen EMA21'in altında".to_string());
        }
    } else {
        en.push("hourly trend is not aligned".to_string());
        tr.push("saatlik trend uyumlu değil".to_string());
    }

    let mut m = BTreeMap::new();
    put_d(&mut m, "close_1d", f.close_1d);
    put(&mut m, "ema20_1d", f.ema20_1d);
    put(&mut m, "ema50_1d", f.ema50_1d);
    put(&mut m, "ema200_1d", f.ema200_1d);
    put(&mut m, "slope_1d", f.slope_1d);
    put_d(&mut m, "close_1h", f.close_1h);
    put(&mut m, "ema50_1h", f.ema50_1h);
    put(&mut m, "ema21_1h", f.ema21_1h);
    put(&mut m, "ema21_1h_prev", f.ema21_1h_prev);

    reason("mtf_trend", score, 30, m, &en, &tr)
}

// ---------------------------------------------------------------------------
// Factor 2: entry timing (30)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct Trigger {
    met: u32,
    total: u32,
    confirmed: bool,
    score: u32,
}

fn count(conditions: &[bool]) -> u32 {
    conditions.iter().filter(|c| **c).count() as u32
}

fn pullback(f: &Features, long: bool) -> Trigger {
    let (lo, hi, rsi_lo, rsi_hi) = if long {
        (dec!(-0.5), dec!(0.6), dec!(42), dec!(56))
    } else {
        (dec!(-0.6), dec!(0.5), dec!(44), dec!(58))
    };
    let diff = f.ema21_1h.map(|e| f.close_1h - e);
    let near = match (diff, f.atr_1h) {
        (Some(d), Some(a)) => d >= lo * a && d <= hi * a,
        _ => false,
    };
    let rsi_ok = f.rsi14_1h.is_some_and(|r| r >= rsi_lo && r <= rsi_hi);
    let hist_ok = match (f.macd_hist_1h, f.macd_hist_1h_prev) {
        (Some(h), Some(p)) => beyond(long, h, p),
        _ => false,
    };
    let break_ok = if long {
        f.prev_high_1h.is_some_and(|p| f.close_1h > p)
    } else {
        f.prev_low_1h.is_some_and(|p| f.close_1h < p)
    };
    let met = count(&[near, rsi_ok, hist_ok, break_ok]);
    let confirmed = met == 4;
    let score = if confirmed {
        let tight = match (diff, f.atr_1h) {
            (Some(d), Some(a)) => d.abs() <= dec!(0.25) * a,
            _ => false,
        };
        let fresh = match (f.macd_hist_1h, f.macd_hist_1h_prev) {
            (Some(h), Some(p)) => {
                if long {
                    p <= Decimal::ZERO && h > Decimal::ZERO
                } else {
                    p >= Decimal::ZERO && h < Decimal::ZERO
                }
            }
            _ => false,
        };
        22 + if tight { 4 } else { 0 } + if fresh { 4 } else { 0 }
    } else {
        (2 * met).min(6)
    };
    Trigger {
        met,
        total: 4,
        confirmed,
        score,
    }
}

fn squeeze(f: &Features, long: bool) -> Trigger {
    let narrow = f.bb_width_percentile_90d.is_some_and(|p| p <= dec!(25));
    let breakout = if long {
        f.donchian_high_20_1h.is_some_and(|d| f.close_1h > d)
    } else {
        f.donchian_low_20_1h.is_some_and(|d| f.close_1h < d)
    };
    let body =
        f.body_ratio_1h.is_some_and(|b| b >= dec!(0.65)) && beyond(long, f.close_1h, f.open_1h);
    let met = count(&[narrow, breakout, body]);
    let confirmed = met == 3;
    let score = if confirmed {
        let volume = f.rvol_1h.is_some_and(|r| r >= dec!(1.35));
        let tight = f.bb_width_percentile_90d.is_some_and(|p| p <= dec!(10));
        22 + if volume { 4 } else { 0 } + if tight { 4 } else { 0 }
    } else {
        (3 * met).min(6)
    };
    Trigger {
        met,
        total: 3,
        confirmed,
        score,
    }
}

fn entry_reason(f: &Features, long: bool, regime: Regime) -> (Reason, &'static str) {
    let compression = regime == Regime::Compression;
    let pb = if compression {
        Trigger {
            total: 4,
            ..Trigger::default()
        }
    } else {
        pullback(f, long)
    };
    let sq = squeeze(f, long);

    let setup = if pb.confirmed && (!sq.confirmed || pb.score >= sq.score) {
        "pullback"
    } else if sq.confirmed {
        "squeeze"
    } else {
        "none"
    };
    let score = pb.score.max(sq.score);

    let atr_dist = match (f.ema21_1h, f.atr_1h) {
        (Some(e), Some(a)) if !a.is_zero() => Some(((f.close_1h - e) / a).abs()),
        _ => None,
    };
    let (en, tr) = match setup {
        "pullback" => {
            let rising = if long { "rising" } else { "falling" };
            let rising_tr = if long { "yükseliyor" } else { "düşüyor" };
            let brk = if long {
                "above the previous hourly high"
            } else {
                "below the previous hourly low"
            };
            let brk_tr = if long {
                "önceki saatlik zirvenin üzerinde"
            } else {
                "önceki saatlik dibin altında"
            };
            (
                format!(
                    "Confirmed pullback: close {} ATR from the hourly EMA21, RSI {}, MACD histogram {rising}, close {brk} ({score} of 30 points)",
                    en_opt(atr_dist, 2),
                    en_opt(f.rsi14_1h, 0)
                ),
                format!(
                    "Doğrulanmış geri çekilme: kapanış saatlik EMA21'e {} ATR uzaklıkta, RSI {}, MACD histogramı {rising_tr}, kapanış {brk_tr} ({score}/30 puan)",
                    tr_opt(atr_dist, 2),
                    tr_opt(f.rsi14_1h, 0)
                ),
            )
        }
        "squeeze" => {
            let brk = if long {
                "above the 20-bar high"
            } else {
                "below the 20-bar low"
            };
            let brk_tr = if long {
                "20 saatlik zirvenin üzerinde"
            } else {
                "20 saatlik dibin altında"
            };
            (
                format!(
                    "Confirmed squeeze breakout: Bollinger bandwidth at the {}th 90-day percentile, close {brk}, body {} of the range, relative volume {} ({score} of 30 points)",
                    en_opt(f.bb_width_percentile_90d, 0),
                    en_opt(f.body_ratio_1h, 2),
                    en_opt(f.rvol_1h, 2)
                ),
                format!(
                    "Doğrulanmış sıkışma kırılımı: Bollinger bant genişliği 90 günlük yüzdelikte {}, kapanış {brk_tr}, gövde oranı {}, göreli hacim {} ({score}/30 puan)",
                    tr_opt(f.bb_width_percentile_90d, 0),
                    tr_opt(f.body_ratio_1h, 2),
                    tr_opt(f.rvol_1h, 2)
                ),
            )
        }
        _ if compression => (
            format!(
                "No confirmed setup: compression regime disables pullbacks and {} of {} squeeze conditions are met ({score} of 30 points)",
                sq.met, sq.total
            ),
            format!(
                "Doğrulanmış kurulum yok: sıkışma rejimi geri çekilmeyi devre dışı bırakır ve {} / {} sıkışma koşulu sağlanıyor ({score}/30 puan)",
                sq.met, sq.total
            ),
        ),
        _ => (
            format!(
                "No confirmed setup: {} of {} pullback and {} of {} squeeze conditions are met ({score} of 30 points)",
                pb.met, pb.total, sq.met, sq.total
            ),
            format!(
                "Doğrulanmış kurulum yok: {} / {} geri çekilme ve {} / {} sıkışma koşulu sağlanıyor ({score}/30 puan)",
                pb.met, pb.total, sq.met, sq.total
            ),
        ),
    };

    let mut m = BTreeMap::new();
    put_d(&mut m, "close_1h", f.close_1h);
    put_d(&mut m, "open_1h", f.open_1h);
    put(&mut m, "ema21_1h", f.ema21_1h);
    put(&mut m, "atr_1h", f.atr_1h);
    put(&mut m, "rsi14_1h", f.rsi14_1h);
    put(&mut m, "macd_hist_1h", f.macd_hist_1h);
    put(&mut m, "macd_hist_1h_prev", f.macd_hist_1h_prev);
    put(&mut m, "prev_high_1h", f.prev_high_1h);
    put(&mut m, "prev_low_1h", f.prev_low_1h);
    put(&mut m, "donchian_high_20_1h", f.donchian_high_20_1h);
    put(&mut m, "donchian_low_20_1h", f.donchian_low_20_1h);
    put(&mut m, "bb_width_percentile_90d", f.bb_width_percentile_90d);
    put(&mut m, "body_ratio_1h", f.body_ratio_1h);
    put(&mut m, "rvol_1h", f.rvol_1h);
    m.insert("pullback_score".to_string(), pb.score.to_string());
    m.insert("squeeze_score".to_string(), sq.score.to_string());
    m.insert("setup".to_string(), setup.to_string());

    (reason("entry_timing", score, 30, m, &[en], &[tr]), setup)
}

// ---------------------------------------------------------------------------
// Factor 3: regime efficiency (20)
// ---------------------------------------------------------------------------

fn efficiency_reason(f: &Features, long: bool) -> Reason {
    let mut score = 0;
    let mut en = Vec::new();
    let mut tr = Vec::new();

    let band = f
        .atr_percentile
        .is_some_and(|p| p >= dec!(20) && p <= dec!(78));
    if band {
        score += 8;
    }
    en.push(format!(
        "ATR percentile {} {} the 20-78 band",
        en_opt(f.atr_percentile, 0),
        if band { "inside" } else { "outside" }
    ));
    tr.push(format!(
        "ATR yüzdeliği {} 20-78 bandının {}",
        tr_opt(f.atr_percentile, 0),
        if band { "içinde" } else { "dışında" }
    ));

    let efficient = f.er14_1h.is_some_and(|e| e >= dec!(0.30));
    if efficient {
        score += 6;
    }
    en.push(format!(
        "hourly efficiency ratio {} {} 0.30",
        en_opt(f.er14_1h, 2),
        if efficient { "at or above" } else { "below" }
    ));
    tr.push(format!(
        "saatlik verimlilik oranı {}, 0,30 eşiği {}",
        tr_opt(f.er14_1h, 2),
        if efficient {
            "sağlandı"
        } else {
            "sağlanmadı"
        }
    ));

    let directional = match (f.adx_1d, f.di_plus_1d, f.di_minus_1d) {
        (Some(adx), Some(p), Some(m)) => {
            adx >= dec!(22)
                && if long {
                    p - m > Decimal::ZERO
                } else {
                    p - m < Decimal::ZERO
                }
        }
        _ => false,
    };
    if directional {
        score += 6;
    }
    let (di_en, di_tr) = if long {
        ("+DI above -DI", "+DI, -DI'nin üzerinde")
    } else {
        ("-DI above +DI", "-DI, +DI'nin üzerinde")
    };
    en.push(format!(
        "daily ADX {} {}",
        en_opt(f.adx_1d, 1),
        if directional {
            format!("with {di_en}")
        } else {
            "without a trend-aligned directional edge (needs ADX 22 and the right DI lead)"
                .to_string()
        }
    ));
    tr.push(format!(
        "günlük ADX {} {}",
        tr_opt(f.adx_1d, 1),
        if directional {
            format!("ve {di_tr}")
        } else {
            "ve yönle uyumlu DI üstünlüğü yok (ADX 22 ve doğru DI farkı gerekir)".to_string()
        }
    ));

    let mut m = BTreeMap::new();
    put(&mut m, "atr_percentile", f.atr_percentile);
    put(&mut m, "er14_1h", f.er14_1h);
    put(&mut m, "adx_1d", f.adx_1d);
    put(&mut m, "di_plus_1d", f.di_plus_1d);
    put(&mut m, "di_minus_1d", f.di_minus_1d);

    reason("regime_efficiency", score, 20, m, &en, &tr)
}

// ---------------------------------------------------------------------------
// Factor 4: volume, relative strength, positioning (20)
// ---------------------------------------------------------------------------

fn volume_reason(c: &Candidate<'_>, long: bool, setup: &str) -> Reason {
    let f = c.features;
    let mut score = 0;
    let mut en = Vec::new();
    let mut tr = Vec::new();
    let mut m = BTreeMap::new();

    // a) relative volume
    let expansion = f.rvol_1h.is_some_and(|r| r >= dec!(1.35));
    let quiet_pullback = setup == "pullback" && f.rvol_1h.is_some_and(|r| r <= dec!(0.80));
    if expansion || quiet_pullback {
        score += 8;
    }
    let (v_en, v_tr) = if expansion {
        ("volume expansion", "hacim genişlemesi")
    } else if quiet_pullback {
        ("quiet pullback volume", "sakin geri çekilme hacmi")
    } else {
        ("no volume edge", "hacim avantajı yok")
    };
    en.push(format!("relative volume {} ({v_en})", en_opt(f.rvol_1h, 2)));
    tr.push(format!("göreli hacim {} ({v_tr})", tr_opt(f.rvol_1h, 2)));
    put(&mut m, "rvol_1h", f.rvol_1h);

    // b) relative strength against BTC
    let btc_self = f.rs_btc.is_none() && c.ctx.symbol == "BTCUSDT";
    let (rs_value, rs_name_en, rs_name_tr) = if btc_self {
        (f.return_7d, "BTC 7-day return", "BTC 7 günlük getirisi")
    } else {
        (
            f.rs_btc,
            "relative strength vs BTC",
            "BTC'ye göre göreli güç",
        )
    };
    let rs_ok = rs_value.is_some_and(|v| {
        if long {
            v > Decimal::ZERO
        } else {
            v < Decimal::ZERO
        }
    });
    if rs_ok {
        score += 7;
    }
    en.push(format!(
        "{rs_name_en} {} ({})",
        en_opt(rs_value, 2),
        if rs_ok {
            "supportive"
        } else {
            "not supportive"
        }
    ));
    tr.push(format!(
        "{rs_name_tr} {} ({})",
        tr_opt(rs_value, 2),
        if rs_ok {
            "destekliyor"
        } else {
            "desteklemiyor"
        }
    ));
    put(&mut m, "rs_btc", f.rs_btc);
    if btc_self {
        put(&mut m, "return_7d", f.return_7d);
    }

    // c) funding and open interest
    match c.ctx.futures.as_ref() {
        None => {
            en.push("no perpetual data".to_string());
            tr.push("vadeli işlem verisi yok".to_string());
        }
        Some(fut) => {
            let funding = fut.funding_rate;
            let funding_ok = funding.is_some_and(|r| {
                if long {
                    r <= dec!(0.0003)
                } else {
                    r >= dec!(-0.0001)
                }
            });
            if funding_ok {
                score += 3;
            }
            put(&mut m, "funding_rate", funding);
            put(&mut m, "open_interest_usdt", fut.open_interest_usdt);
            put(
                &mut m,
                "open_interest_usdt_24h_ago",
                fut.open_interest_usdt_24h_ago,
            );
            put(&mut m, "close_24h_ago", f.close_24h_ago);

            let oi_change = match (fut.open_interest_usdt, fut.open_interest_usdt_24h_ago) {
                (Some(now), Some(then)) if !then.is_zero() => Some(now / then - Decimal::ONE),
                _ => None,
            };
            let price_change = match f.close_24h_ago {
                Some(then) if !then.is_zero() => Some(f.close_1h / then - Decimal::ONE),
                _ => None,
            };
            put(&mut m, "oi_change", oi_change);
            put(&mut m, "price_change_24h", price_change);

            let oi_state = match (oi_change, price_change) {
                (Some(oi), Some(px)) => {
                    let limit = dec!(0.05);
                    let divergent = if long {
                        (px > Decimal::ZERO && oi < -limit) || (px < Decimal::ZERO && oi > limit)
                    } else {
                        (px < Decimal::ZERO && oi < -limit) || (px > Decimal::ZERO && oi > limit)
                    };
                    Some(!divergent)
                }
                _ => None,
            };
            if oi_state == Some(true) {
                score += 2;
            }

            en.push(format!(
                "funding {} ({}), open interest {}",
                en_opt(funding, 4),
                if funding_ok {
                    "favourable"
                } else {
                    "unfavourable"
                },
                match oi_state {
                    Some(true) => "not diverging from price",
                    Some(false) => "diverging from price",
                    None => "unavailable",
                }
            ));
            tr.push(format!(
                "fonlama {} ({}), açık pozisyon {}",
                tr_opt(funding, 4),
                if funding_ok {
                    "elverişli"
                } else {
                    "elverişsiz"
                },
                match oi_state {
                    Some(true) => "fiyatla ıraksamıyor",
                    Some(false) => "fiyatla ıraksıyor",
                    None => "verisi yok",
                }
            ));
        }
    }

    reason("volume_positioning", score, 20, m, &en, &tr)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::ideas::{Backdrop, FuturesSnapshot, SymbolContext};
    use crate::market::classify::CoinClass;

    fn futures(funding: Decimal, oi: Decimal, oi_prev: Decimal) -> FuturesSnapshot {
        FuturesSnapshot {
            futures_symbol: "SOLUSDT".into(),
            mark_price: None,
            funding_rate: Some(funding),
            open_interest_usdt: Some(oi),
            open_interest_usdt_24h_ago: Some(oi_prev),
            max_leverage: None,
            book: Default::default(),
            updated_at: Utc::now(),
        }
    }

    fn ctx(symbol: &str, fut: Option<FuturesSnapshot>) -> SymbolContext {
        SymbolContext {
            symbol: symbol.into(),
            coin_class: CoinClass::Large,
            now: Utc::now(),
            daily: vec![],
            hourly: vec![],
            listing_complete: true,
            atr_1d: None,
            atr_1d_percentile: None,
            spot_book: Default::default(),
            futures: fut,
        }
    }

    fn long_features() -> Features {
        Features {
            close_1d: dec!(100),
            ema20_1d: Some(dec!(98)),
            ema50_1d: Some(dec!(95)),
            ema200_1d: Some(dec!(90)),
            slope_1d: Some(dec!(0.15)),
            atr_percentile: Some(dec!(50)),
            adx_1d: Some(dec!(25)),
            di_plus_1d: Some(dec!(30)),
            di_minus_1d: Some(dec!(15)),
            open_1h: dec!(99.6),
            close_1h: dec!(100),
            prev_high_1h: Some(dec!(99.9)),
            prev_low_1h: Some(dec!(99)),
            close_24h_ago: Some(dec!(98)),
            ema21_1h: Some(dec!(99.8)),
            ema21_1h_prev: Some(dec!(99.5)),
            ema50_1h: Some(dec!(98)),
            atr_1h: Some(dec!(1)),
            rsi14_1h: Some(dec!(50)),
            macd_hist_1h: Some(dec!(0.1)),
            macd_hist_1h_prev: Some(dec!(-0.05)),
            er14_1h: Some(dec!(0.35)),
            rvol_1h: Some(dec!(0.7)),
            rs_btc: Some(dec!(1)),
            ..Features::default()
        }
    }

    fn short_features() -> Features {
        Features {
            close_1d: dec!(100),
            ema20_1d: Some(dec!(102)),
            ema50_1d: Some(dec!(105)),
            ema200_1d: Some(dec!(110)),
            slope_1d: Some(dec!(-0.15)),
            atr_percentile: Some(dec!(50)),
            adx_1d: Some(dec!(25)),
            di_plus_1d: Some(dec!(15)),
            di_minus_1d: Some(dec!(30)),
            open_1h: dec!(100.4),
            close_1h: dec!(100),
            prev_high_1h: Some(dec!(101)),
            prev_low_1h: Some(dec!(100.1)),
            close_24h_ago: Some(dec!(102)),
            ema21_1h: Some(dec!(100.2)),
            ema21_1h_prev: Some(dec!(100.5)),
            ema50_1h: Some(dec!(102)),
            atr_1h: Some(dec!(1)),
            rsi14_1h: Some(dec!(50)),
            macd_hist_1h: Some(dec!(-0.1)),
            macd_hist_1h_prev: Some(dec!(0.05)),
            er14_1h: Some(dec!(0.35)),
            rvol_1h: Some(dec!(0.7)),
            rs_btc: Some(dec!(-1)),
            ..Features::default()
        }
    }

    fn run(
        features: &Features,
        context: &SymbolContext,
        regime: Regime,
        market: AccountMarket,
        side: Side,
    ) -> Option<CandidateSignal> {
        let backdrop = Backdrop::default();
        MtfStructuralV1.evaluate(&Candidate {
            ctx: context,
            features,
            backdrop: &backdrop,
            regime,
            market,
            side,
        })
    }

    fn assert_consistent(signal: &CandidateSignal) {
        assert_eq!(signal.reasons.len(), 4);
        let ids: Vec<_> = signal.reasons.iter().map(|r| r.factor_id).collect();
        assert_eq!(
            ids,
            [
                "mtf_trend",
                "entry_timing",
                "regime_efficiency",
                "volume_positioning"
            ]
        );
        let sum: u32 = signal.reasons.iter().map(|r| r.score).sum();
        assert_eq!(sum, signal.raw_score);
        for r in &signal.reasons {
            assert!(r.score <= r.max_score, "{} over max", r.factor_id);
            assert!(!r.message_en.is_empty() && !r.message_tr.is_empty());
            assert!(!r.message_tr.contains('?'));
        }
    }

    fn score_of(signal: &CandidateSignal, id: &str) -> u32 {
        signal
            .reasons
            .iter()
            .find(|r| r.factor_id == id)
            .map(|r| r.score)
            .unwrap_or(u32::MAX)
    }

    #[test]
    fn strong_long_pullback() {
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(0.0001), dec!(1020000), dec!(1000000))),
        );
        let s = run(
            &long_features(),
            &c,
            Regime::HealthyTrend,
            AccountMarket::Futures,
            Side::Long,
        )
        .unwrap();
        assert_consistent(&s);
        assert_eq!(s.setup, "pullback");
        assert_eq!(score_of(&s, "mtf_trend"), 25);
        assert_eq!(score_of(&s, "entry_timing"), 30);
        assert_eq!(score_of(&s, "regime_efficiency"), 20);
        assert_eq!(score_of(&s, "volume_positioning"), 20);
        assert_eq!(s.raw_score, 95);
        assert!(s.raw_score >= 68);
        let trend = &s.reasons[0];
        assert_eq!(trend.metrics["slope_1d"], "0.15");
        assert!(trend.message_en.contains("above EMA50 above EMA200"));
        assert!(trend.message_tr.contains("0,15 ATR"));
        assert!(trend.message_tr.contains("üzerinde"));
    }

    #[test]
    fn short_mirror_scores_the_same() {
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(0.0001), dec!(1020000), dec!(1000000))),
        );
        let s = run(
            &short_features(),
            &c,
            Regime::HealthyTrend,
            AccountMarket::Futures,
            Side::Short,
        )
        .unwrap();
        assert_consistent(&s);
        assert_eq!(s.setup, "pullback");
        assert_eq!(s.raw_score, 95);
        assert!(s.reasons[0].message_tr.contains("altında"));
        assert!(s.reasons[0].message_en.contains("below a falling EMA21"));
    }

    #[test]
    fn squeeze_in_compression() {
        let mut f = long_features();
        f.atr_percentile = Some(dec!(10));
        f.bb_width_percentile_90d = Some(dec!(8));
        f.donchian_high_20_1h = Some(dec!(99));
        f.body_ratio_1h = Some(dec!(0.8));
        f.open_1h = dec!(99.2);
        f.rvol_1h = Some(dec!(1.5));
        let c = ctx("SOLUSDT", None);
        let s = run(&f, &c, Regime::Compression, AccountMarket::Spot, Side::Long).unwrap();
        assert_consistent(&s);
        assert_eq!(s.setup, "squeeze");
        assert_eq!(score_of(&s, "entry_timing"), 30);
        assert_eq!(score_of(&s, "regime_efficiency"), 12);
        // Volume expansion 8 + relative strength 7, no perpetual data.
        assert_eq!(score_of(&s, "volume_positioning"), 15);
        assert!(s.reasons[3].message_en.contains("no perpetual data"));

        // The same pullback inputs score nothing for pullback in compression.
        let mut g = long_features();
        g.atr_percentile = Some(dec!(10));
        let s = run(&g, &c, Regime::Compression, AccountMarket::Spot, Side::Long).unwrap();
        assert_eq!(s.setup, "none");
        assert_eq!(score_of(&s, "entry_timing"), 0);
    }

    #[test]
    fn abstains() {
        let c = ctx("SOLUSDT", None);
        let f = long_features();
        for regime in [
            Regime::ChoppyRange,
            Regime::ExhaustionPanic,
            Regime::Unknown,
        ] {
            assert!(run(&f, &c, regime, AccountMarket::Futures, Side::Long).is_none());
        }
        assert!(
            run(
                &short_features(),
                &c,
                Regime::HealthyTrend,
                AccountMarket::Spot,
                Side::Short
            )
            .is_none()
        );
    }

    #[test]
    fn slope_ramp_boundaries() {
        assert_eq!(slope_points(dec!(0.05)), 0);
        assert_eq!(slope_points(dec!(0.06)), 0);
        assert_eq!(slope_points(dec!(0.07)), 1);
        assert_eq!(slope_points(dec!(0.15)), 5);
        assert_eq!(slope_points(dec!(0.249)), 9);
        assert_eq!(slope_points(dec!(0.25)), 10);
        assert_eq!(slope_points(dec!(3)), 10);
        assert_eq!(slope_points(dec!(-1)), 0);

        // Through the scorer: daily stack 12 + ramp, hourly not aligned.
        let c = ctx("SOLUSDT", None);
        for (slope, expected) in [(dec!(0.30), 22), (dec!(0.05), 12), (dec!(0.15), 17)] {
            let mut f = long_features();
            f.slope_1d = Some(slope);
            f.ema50_1h = None;
            let s = run(
                &f,
                &c,
                Regime::HealthyTrend,
                AccountMarket::Spot,
                Side::Long,
            )
            .unwrap();
            assert_eq!(score_of(&s, "mtf_trend"), expected);
        }
        // Shorts use the negated slope.
        let mut f = short_features();
        f.slope_1d = Some(dec!(-0.25));
        f.ema50_1h = None;
        let s = run(
            &f,
            &c,
            Regime::HealthyTrend,
            AccountMarket::Futures,
            Side::Short,
        )
        .unwrap();
        assert_eq!(score_of(&s, "mtf_trend"), 22);
    }

    #[test]
    fn young_listing_stack() {
        let mut f = long_features();
        f.ema200_1d = None;
        f.slope_1d = None;
        f.ema50_1h = None;
        let c = ctx("NEWUSDT", None);
        let s = run(
            &f,
            &c,
            Regime::HealthyTrend,
            AccountMarket::Spot,
            Side::Long,
        )
        .unwrap();
        assert_eq!(score_of(&s, "mtf_trend"), 8);
    }

    #[test]
    fn funding_and_oi() {
        let f = long_features();
        let long = |c: &SymbolContext, f: &Features| {
            run(
                f,
                c,
                Regime::HealthyTrend,
                AccountMarket::Futures,
                Side::Long,
            )
            .unwrap()
        };
        let short = |c: &SymbolContext, f: &Features| {
            run(
                f,
                c,
                Regime::HealthyTrend,
                AccountMarket::Futures,
                Side::Short,
            )
            .unwrap()
        };

        // Price rose 2%; OI fell 10%: divergent, no OI points. Funding ok: +3.
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(0.0003), dec!(900000), dec!(1000000))),
        );
        let s = long(&c, &f);
        assert_eq!(score_of(&s, "volume_positioning"), 8 + 7 + 3);
        assert!(s.reasons[3].message_en.contains("diverging from price"));
        assert_eq!(s.reasons[3].metrics["oi_change"], "-0.1");

        // Funding too hot for a long: no funding points, OI fine.
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(0.00031), dec!(1000000), dec!(1000000))),
        );
        assert_eq!(score_of(&long(&c, &f), "volume_positioning"), 8 + 7 + 2);

        // Price fell while OI rose 6%: divergent for a long.
        let mut g = long_features();
        g.close_24h_ago = Some(dec!(101));
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(0), dec!(1060000), dec!(1000000))),
        );
        assert_eq!(score_of(&long(&c, &g), "volume_positioning"), 8 + 7 + 3);

        // Short: price falling with OI falling more than 5% is divergent.
        let h = short_features();
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(-0.0001), dec!(900000), dec!(1000000))),
        );
        assert_eq!(score_of(&short(&c, &h), "volume_positioning"), 8 + 7 + 3);
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(-0.00011), dec!(1000000), dec!(1000000))),
        );
        assert_eq!(score_of(&short(&c, &h), "volume_positioning"), 8 + 7 + 2);

        // Missing OI history: no OI points.
        let mut fut = futures(dec!(0), dec!(1), dec!(1));
        fut.open_interest_usdt_24h_ago = None;
        let c = ctx("SOLUSDT", Some(fut));
        assert_eq!(score_of(&long(&c, &f), "volume_positioning"), 8 + 7 + 3);
    }

    #[test]
    fn btc_relative_strength_fallback() {
        let mut f = long_features();
        f.rs_btc = None;
        f.return_7d = Some(dec!(0.05));
        f.rvol_1h = Some(dec!(1));
        let btc = ctx("BTCUSDT", None);
        let s = run(
            &f,
            &btc,
            Regime::HealthyTrend,
            AccountMarket::Spot,
            Side::Long,
        )
        .unwrap();
        assert_eq!(score_of(&s, "volume_positioning"), 7);
        assert_eq!(s.reasons[3].metrics["return_7d"], "0.05");
        // Another symbol without rs_btc gets nothing.
        let other = ctx("SOLUSDT", None);
        let s = run(
            &f,
            &other,
            Regime::HealthyTrend,
            AccountMarket::Spot,
            Side::Long,
        )
        .unwrap();
        assert_eq!(score_of(&s, "volume_positioning"), 0);
        // Negative BTC return supports a short.
        let mut g = short_features();
        g.rs_btc = None;
        g.return_7d = Some(dec!(-0.05));
        g.rvol_1h = Some(dec!(1));
        let s = run(
            &g,
            &btc,
            Regime::HealthyTrend,
            AccountMarket::Futures,
            Side::Short,
        )
        .unwrap();
        assert_eq!(score_of(&s, "volume_positioning"), 7);
    }

    #[test]
    fn unconfirmed_triggers_cap_at_six() {
        let mut f = long_features();
        f.prev_high_1h = Some(dec!(101)); // pullback break condition fails
        f.bb_width_percentile_90d = Some(dec!(20)); // narrow
        f.donchian_high_20_1h = Some(dec!(99)); // breakout
        f.body_ratio_1h = Some(dec!(0.2)); // weak body
        let c = ctx("SOLUSDT", None);
        let s = run(
            &f,
            &c,
            Regime::HealthyTrend,
            AccountMarket::Spot,
            Side::Long,
        )
        .unwrap();
        // Pullback 3 conditions = 6; squeeze 2 conditions = 6.
        assert_eq!(score_of(&s, "entry_timing"), 6);
        assert_eq!(s.setup, "none");
        // Missing data scores zero rather than panicking.
        let empty = Features::default();
        let s = run(
            &empty,
            &c,
            Regime::HealthyTrend,
            AccountMarket::Spot,
            Side::Long,
        )
        .unwrap();
        assert_consistent(&s);
    }

    #[test]
    fn reasons_always_sum_and_stay_in_bounds() {
        let c = ctx(
            "SOLUSDT",
            Some(futures(dec!(0.0001), dec!(1020000), dec!(1000000))),
        );
        for regime in [
            Regime::HealthyTrend,
            Regime::Transitional,
            Regime::Compression,
        ] {
            for (f, side) in [
                (long_features(), Side::Long),
                (short_features(), Side::Short),
            ] {
                let s = run(&f, &c, regime, AccountMarket::Futures, side).unwrap();
                assert_consistent(&s);
                assert!(s.raw_score <= 100);
            }
        }
    }
}
