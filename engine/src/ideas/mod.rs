//! Experimental trade ideas (docs/INTELLIGENCE.md sections 4 and 5).
//!
//! Each scoring run loads a [`SymbolContext`] per watched pair, derives its
//! [`Features`], classifies the [`Regime`], applies the hard [`vetoes`], and
//! lets every registered [`SignalModel`] score the pair per market and side.
//! Candidates scoring at least [`PUBLICATION_THRESHOLD`] with no veto are
//! published to `market.signal_ideas` by [`publisher`]; [`grpc`] serves them.
//!
//! Decimal boundary (section 2.2): everything here is `rust_decimal` except
//! the quarantined log estimators in [`volatility`], which quantize to six
//! fractional digits before returning.

pub mod backtest;
pub mod baselines;
pub mod calibration;
pub mod features;
pub mod grpc;
pub mod indicators;
pub mod leverage;
pub mod publisher;
pub mod regime;
pub mod resolver;
pub mod scorer;
pub mod store;
pub mod vetoes;
pub mod volatility;

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;

use crate::market::Candle;
use crate::market::classify::CoinClass;
pub use crate::risk::{AccountMarket, Side};

/// Only candidates scoring at least this, with zero vetoes, are published.
pub const PUBLICATION_THRESHOLD: u32 = 68;
/// Vertical barrier: ideas expire this many hours after publication.
pub const IDEA_LIFETIME_HOURS: i64 = 48;
/// Target barrier in R multiples.
pub const TARGET_R: Decimal = Decimal::TWO;

/// Daily bars loaded per pair: 200 for EMA(200) plus warm-up and 180 for
/// percentile ranks.
pub const DAILY_BARS: i64 = 420;
/// Hourly bars loaded per pair: 90 days for the Bollinger bandwidth rank
/// plus warm-up.
pub const HOURLY_BARS: i64 = 2_250;

/// Order-book liquidity for one market of one pair (phase 1 telemetry).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BookLiquidity {
    pub spread_bps: Option<Decimal>,
    /// None when 20 levels do not hold 10,000 USDT on a side.
    pub slippage_10k_bps: Option<Decimal>,
    pub depth_covers_10k: Option<bool>,
    /// Price tick in the same units as the candles (spot units).
    pub tick_size: Option<Decimal>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// USDT-M perpetual telemetry for a spot pair, prices in spot units
/// (already divided by the contract multiplier).
#[derive(Debug, Clone, PartialEq)]
pub struct FuturesSnapshot {
    pub futures_symbol: String,
    pub mark_price: Option<Decimal>,
    /// Last 8h rate as a fraction: 0.0001 = 0.01%.
    pub funding_rate: Option<Decimal>,
    pub open_interest_usdt: Option<Decimal>,
    pub open_interest_usdt_24h_ago: Option<Decimal>,
    /// Exchange leverage cap; NULL from keyless endpoints, so usually None.
    pub max_leverage: Option<u32>,
    pub book: BookLiquidity,
    pub updated_at: DateTime<Utc>,
}

/// Everything the engine knows about one watched pair at scoring time.
/// Indicators for futures ideas use the spot candles too.
#[derive(Debug, Clone)]
pub struct SymbolContext {
    pub symbol: String,
    pub coin_class: CoinClass,
    pub now: DateTime<Utc>,
    /// Closed daily candles, oldest first (at most [`DAILY_BARS`]).
    pub daily: Vec<Candle>,
    /// Closed hourly candles, oldest first (at most [`HOURLY_BARS`]).
    pub hourly: Vec<Candle>,
    /// True when the daily backfill reached the pair's listing date, so a
    /// short history means a young listing rather than missing data.
    pub listing_complete: bool,
    /// Stored daily Wilder ATR (market.symbols.atr_1d).
    pub atr_1d: Option<Decimal>,
    /// Stored 180-day ATR% percentile, 0-100 (market.symbols.atr_1d_percentile).
    pub atr_1d_percentile: Option<Decimal>,
    pub spot_book: BookLiquidity,
    /// None when the pair has no USDT-M perpetual.
    pub futures: Option<FuturesSnapshot>,
}

/// BTC state shared by every pair in a run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Backdrop {
    pub btc_atr_percentile: Option<Decimal>,
    pub btc_close: Option<Decimal>,
    pub btc_ema50: Option<Decimal>,
    /// EMA(50)_1d below its value 5 daily bars earlier.
    pub btc_ema50_falling: bool,
    /// Gate 2: BTC ATR% percentile > 92 and close < falling EMA(50)_1d.
    pub spot_longs_halted: bool,
    /// BTC 7-day return over its daily ATR%, for relative strength.
    pub btc_return_7d: Option<Decimal>,
    pub btc_natr_1d: Option<Decimal>,
}

/// Indicator snapshot for one pair. `None` means not enough bars for that
/// indicator. Prices in USDT, ratios as plain decimals (0.3 = 0.3, not 30%),
/// percentiles 0-100.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Features {
    pub daily_bars: usize,
    pub hourly_bars: usize,
    pub last_hour_close_time: Option<DateTime<Utc>>,

    // --- Daily structure ---
    pub close_1d: Decimal,
    pub ema20_1d: Option<Decimal>,
    pub ema50_1d: Option<Decimal>,
    pub ema200_1d: Option<Decimal>,
    /// (EMA20_1d[t] - EMA20_1d[t-5]) / ATR14_1d.
    pub slope_1d: Option<Decimal>,
    pub atr_1d: Option<Decimal>,
    /// ATR% percentile over 180 days, 0-100 (P_ATR).
    pub atr_percentile: Option<Decimal>,
    /// Yang-Zhang daily volatility (20 bars) and its 180-day percentile.
    pub yz_vol_1d: Option<Decimal>,
    pub yz_percentile: Option<Decimal>,
    pub adx_1d: Option<Decimal>,
    pub di_plus_1d: Option<Decimal>,
    pub di_minus_1d: Option<Decimal>,
    pub er14_1d: Option<Decimal>,
    /// close_1d / close_1d 7 bars earlier - 1.
    pub return_7d: Option<Decimal>,
    /// Daily ATR as a fraction of close (atr_1d / close_1d).
    pub natr_1d: Option<Decimal>,

    // --- Hourly execution ---
    pub open_1h: Decimal,
    pub high_1h: Decimal,
    pub low_1h: Decimal,
    pub close_1h: Decimal,
    pub prev_high_1h: Option<Decimal>,
    pub prev_low_1h: Option<Decimal>,
    /// Close 24 hourly bars earlier.
    pub close_24h_ago: Option<Decimal>,
    pub ema21_1h: Option<Decimal>,
    pub ema21_1h_prev: Option<Decimal>,
    pub ema50_1h: Option<Decimal>,
    pub atr_1h: Option<Decimal>,
    pub rsi14_1h: Option<Decimal>,
    pub macd_hist_1h: Option<Decimal>,
    pub macd_hist_1h_prev: Option<Decimal>,
    pub adx_1h: Option<Decimal>,
    pub er14_1h: Option<Decimal>,
    /// Highest high / lowest low of the 20 bars before the latest one.
    pub donchian_high_20_1h: Option<Decimal>,
    pub donchian_low_20_1h: Option<Decimal>,
    /// 20-bar Bollinger bandwidth ((upper-lower)/middle) of the latest bar,
    /// and its percentile over the last 90 days of hourly bandwidths.
    pub bb_width_1h: Option<Decimal>,
    pub bb_width_percentile_90d: Option<Decimal>,
    /// |close - open| / (high - low) of the latest hourly bar; None if flat.
    pub body_ratio_1h: Option<Decimal>,
    /// Latest hourly quote volume over the median of the previous 20 bars
    /// at the same UTC hour.
    pub rvol_1h: Option<Decimal>,

    // --- Cross-asset ---
    /// return_7d / natr_1d minus BTC's; None for BTC itself.
    pub rs_btc: Option<Decimal>,
}

/// Volatility / efficiency regime (section 4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regime {
    /// P_ATR < 15: only volume-confirmed squeeze breakouts are eligible.
    Compression,
    /// 15 <= P_ATR <= 80 and ER14 >= 0.28.
    HealthyTrend,
    /// 15 <= P_ATR <= 80, ER14 < 0.22 and ADX14 < 18: no ideas.
    ChoppyRange,
    /// P_ATR > 88: no new directional ideas.
    ExhaustionPanic,
    /// Anything between the bands above, scored normally.
    Transitional,
    /// No ATR percentile yet.
    Unknown,
}

impl Regime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compression => "compression",
            Self::HealthyTrend => "healthy_trend",
            Self::ChoppyRange => "choppy_range",
            Self::ExhaustionPanic => "exhaustion_panic",
            Self::Transitional => "transitional",
            Self::Unknown => "unknown",
        }
    }

    /// Regimes where no idea is published at all.
    pub fn suppresses_ideas(self) -> bool {
        matches!(
            self,
            Self::ChoppyRange | Self::ExhaustionPanic | Self::Unknown
        )
    }
}

/// A failed hard gate (section 4.1).
#[derive(Debug, Clone, PartialEq)]
pub struct Veto {
    /// "data_freshness", "btc_panic", "liquidity", "funding_crowding",
    /// "overextension" or "event_hazard".
    pub gate: &'static str,
    pub metrics: BTreeMap<String, String>,
    pub message_en: String,
    pub message_tr: String,
}

/// A corroborated hazard on an asset or a scheduled macro release. Filled by
/// the news pipeline in phase 5; empty until then.
#[derive(Debug, Clone, PartialEq)]
pub struct Hazard {
    /// None for market-wide macro events.
    pub symbol: Option<String>,
    /// "hack_exploit", "delisting", "depeg" or "macro_release".
    pub category: String,
    pub starts_at: DateTime<Utc>,
}

/// One scored factor bucket, stored with the idea so nobody invents a
/// rationale afterwards.
#[derive(Debug, Clone, PartialEq)]
pub struct Reason {
    pub factor_id: &'static str,
    pub score: u32,
    pub max_score: u32,
    pub metrics: BTreeMap<String, String>,
    pub message_en: String,
    pub message_tr: String,
}

/// What a model says about one pair, market and side.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateSignal {
    pub strategy_id: &'static str,
    /// 0-100, the sum of the reason scores.
    pub raw_score: u32,
    /// "pullback", "squeeze" or "none".
    pub setup: &'static str,
    pub reasons: Vec<Reason>,
}

/// The inputs a model sees for one candidate.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub ctx: &'a SymbolContext,
    pub features: &'a Features,
    pub backdrop: &'a Backdrop,
    pub regime: Regime,
    pub market: AccountMarket,
    pub side: Side,
}

/// A pluggable signal model (section 4.4): `mtf_structural_v1` publishes
/// live; the [`baselines`] are compared against it in backtests.
pub trait SignalModel: Send + Sync {
    fn id(&self) -> &'static str;
    /// None when the model abstains (for example, a suppressed regime).
    fn evaluate(&self, candidate: &Candidate<'_>) -> Option<CandidateSignal>;
}

/// Plain decimal string for metrics and the wire: no trailing zeros.
pub fn decimal_string(value: Decimal) -> String {
    value.normalize().to_string()
}
