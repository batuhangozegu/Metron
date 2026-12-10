# Metron Intelligence — Experimental Trade Ideas & Decision-Support Architecture

6 December 2026

Status: **Experimental specification. Phase 1 (deep history and futures telemetry) and phase 2 (signal engine, veto gates, safe leverage, `IdeasService` and `GET /v1/ideas`) are built; phase 3 (Triple-Barrier resolver, Wilson calibration, walk-forward backtester, forecasting baselines and `GET /v1/ideas/scorecard`) is built; phase 4 (web `/ideas` desk, `/check` idea prefill and the paper graduation lock, section 10.1) is built; phases 5–8 are planned.** Follows completion of first-release roadmap steps 0–8 in [ROADMAP.md](ROADMAP.md).

This document specifies **Metron Intelligence**: the architecture, mathematical models, security boundaries, data contracts and eight-phase implementation plan that unify the experimental trade-ideas outline in [README.md](../README.md#experimental-trade-ideas-planned-not-built) with the portfolio regime, correlation and trade-history commentary goals in [FEATURES.md](FEATURES.md).

---

## 1. Motivation and Design Philosophy

Today Metron answers **"how much can I lose, where should the stop sit, and how large should the position be?"** once the user has already chosen a pair and a direction. It does not yet answer:

1. **What looks structurally tradable right now** across watched spot and USDT-M perpetual pairs, and why?
2. **What leverage is mathematically safe** on a futures idea given the stop distance, maintenance margin and the account's saved limits?
3. **What is happening in the broader market and news flow**, which reports are corroborated across independent sources versus conflicting rumors, and how much has price already moved since the news broke?
4. **How would a macro shock or Bitcoin drawdown hit this specific portfolio**, its open stops and its daily/weekly loss brakes?
5. **Where is the user leaking performance** in their own settled trade journal relative to market regimes and trading hours?

Modern financial decision-support systems combine **live market microstructure, multi-source verified news, and the user's personal portfolio and trade history simultaneously**, rendering answers as **interactive analytical cards, scenario tables, and human-confirmed order tickets** rather than plain chat text.

Metron builds this workflow directly on top of its deterministic risk engine: rather than optimizing for order volume or trading excitement, every generated view prioritizes **capital survival, exact-decimal risk accounting, and honest post-hoc measurement**.

> [!IMPORTANT]
> **Core Engineering Invariant — Zero Hallucinated Math:**
> Large language models never compute stops, position sizes, leverage, liquidation buffers, portfolio PnL, beta shocks or hit rates. Every numerical signal, risk check, scenario simulation and backtest runs deterministically in Rust (`rust_decimal`) and Go (`shopspring/decimal`). The language model, when enabled, acts strictly as a tool-calling orchestrator and synthesizer that mounts pre-validated, typed UI cards. Phases 1–6 require **no LLM at all**, and Phase 7 degrades cleanly to deterministic views when no model key is configured.

---

## 2. Architectural Invariants and Service Ownership

The two ground rules in [ARCHITECTURE.md](ARCHITECTURE.md#4-services-and-communication) remain intact:

1. **Two services, no microservice sprawl.** Quantitative feature extraction, signal scoring, safe leverage derivation, Triple-Barrier outcome resolution, walk-forward backtesting and portfolio shock math live inside the **Rust `engine`**. News ingestion, syndication-aware verification, journal behavioral diagnostics, vendor-neutral LLM tool orchestration and order-draft persistence live inside the **Go `api`**.
2. **One PostgreSQL database, two schemas, strict single-writer ownership.** Only the Rust engine writes to `market.*`; only the Go API writes to `app.*`. Cross-schema access is strictly read-only.

### 2.1 System Topology

```mermaid
flowchart TB
    subgraph Clients["Clients (War-Room Design System)"]
        Web["Next.js Web (/ideas, /intelligence, /check, /portfolio)"]
        Mobile["Flutter Mobile (Ideas, MI Copilot, Quick Pre-Trade Check)"]
    end

    subgraph GoAPI["Go API (api/) — Exclusive Writer of app.*"]
        IdeasAPI["internal/ideas (Account-Sized Ideas + Paper Graduation Gate)"]
        NewsPipe["internal/news (RSS/Macro Collector + SimHash + >=2 Source Verifier)"]
        Insights["internal/intelligence/insights (Journal & Regime Diagnostics)"]
        Agent["internal/intelligence/agent (Vendor-Neutral Tool Loop + SSE Stream)"]
        RiskTrade["internal/risk & internal/trading (Authoritative Check & Execution)"]
    end

    subgraph RustEngine["Rust Engine (engine/) — Exclusive Writer of market.*"]
        Sync["market/sync + fapi (1d/1h Candles, ATR, Funding, OI, Book Depth)"]
        Scorer["ideas/scorer (MTF Trend, Pullback/Squeeze, KER, YZ Vol, RVOL)"]
        Lev["ideas/leverage (Liquidation-Safe & Margin-Efficient Leverage)"]
        Resolver["ideas/resolver (Triple-Barrier Honest Hit-Rate & Net-R Tracker)"]
        Scenario["scenario/sim (Conditional Downside Beta & Reverse Stress Test)"]
        Backtest["ideas/backtest (Purged & Embargoed Walk-Forward Evaluator)"]
        RiskCore["risk/mod.rs (Exact-Decimal RiskService)"]
    end

    subgraph Data["Persistence & Live State"]
        PGM[("PostgreSQL: market.*")]
        PGA[("PostgreSQL: app.*")]
        Redis[("Redis: Live Mini-Tickers & Events")]
    end

    Web <-->|"REST + Typed SSE Cards"| Agent
    Web <-->|"REST JSON"| IdeasAPI
    Mobile <-->|"REST + Typed SSE Cards"| GoAPI

    Agent -->|"Read-Only & Draft Tools"| IdeasAPI
    Agent -->|"Verified Story Clusters"| NewsPipe
    Agent -->|"Behavioral Summary"| Insights
    Agent -->|"Authoritative Preview"| RiskTrade

    IdeasAPI -->|"gRPC: IdeasService"| Scorer
    Agent -->|"gRPC: ScenarioService"| Scenario
    RiskTrade -->|"gRPC: RiskService/Check"| RiskCore

    Sync --> PGM
    Sync --> Redis
    Scorer --> PGM
    Resolver --> PGM
    Backtest --> PGM
    NewsPipe --> PGA
    IdeasAPI --> PGA
    RiskTrade --> PGA
```

### 2.2 The Decimal Boundary Rule

Metron forbids floating-point representations for money, prices, risk percentages and rule thresholds ([RISK.md](RISK.md)). Time-series analysis introduces secondary statistical estimators (such as log-range volatility or regularized linear regression) that involve logarithms or matrix inversions. To keep both worlds clean:

- **Primary execution and risk path (`100% rust_decimal`):** Candle OHLCV storage, Wilder ATR, EMA, RSI, MACD, Donchian channels, Kaufman Efficiency Ratio, stop levels, target prices, safe leverage bounds, fee/slippage deductions, R-multiples and all `RiskService/Check` rules use exact `Decimal` arithmetic with explicit rounding strategies.
- **Quarantined statistical estimators:** Log-based estimators (such as Yang-Zhang volatility or `ridge_arx_v1` regression weights) compute dimensionless ratios internally, reject `NaN`/`Inf`, and immediately quantize outputs to `Decimal` rounded to 6 fractional digits before participating in any score threshold, database write or gRPC message.

---

## 3. Codebase Audit and Market-Data Prerequisites

Inspecting the current first-release implementation reveals four concrete data gaps that Phase 1 resolves before any signal is scored:

| Area | Current Implementation | Required Upgrade for Trade Ideas & Intelligence |
| --- | --- | --- |
| **Candle history depth** ([engine/src/market/sync.rs](../engine/src/market/sync.rs)) | Fetches `DAILY_LIMIT = 61` closed daily bars and `HOURLY_LIMIT = 169` (7 days) closed hourly bars every 15 minutes. | **Insufficient for 200-bar trend baselines, 180-day volatility percentiles and walk-forward backtests.** Add one-time startup backfill to `1,000` daily bars (~2.7 years, 1 REST call/pair) and `4,320` hourly bars (180 days, 5 paginated calls/pair), followed by lightweight incremental sync (`5` daily, `24` hourly bars per cycle). Total footprint for 35 pairs is ~186,200 rows (~25 MB in PostgreSQL). |
| **USDT-M futures market metrics** ([docs/RISK.md](RISK.md)) | Futures risk checks currently reuse spot-derived daily ATR and lack perpetual funding rates, mark-index basis and open interest. | Query public, keyless Binance Futures endpoints (`fapi/v1/premiumIndex`, `fapi/v1/openInterest`, `fapi/v1/exchangeInfo`) during market sync into `market.futures_metrics`: `mark_price`, `index_price`, `funding_rate`, `open_interest_usdt`, `tick_size` and `step_size`. Exchange `max_leverage` is not in the keyless endpoints (only the signed `leverageBracket` call has it), so it stays `NULL` and the class ceilings in section 5.1 bound leverage. Contracts quoted per 1,000 units (`1000PEPEUSDT`) store a `contract_multiplier`. |
| **Order-book liquidity & spread** ([FEATURES.md](FEATURES.md#2-per-coin-stop-loss-priority-1)) | Coin class is assigned by 30-day USDT quote volume, without live top-of-book spread or depth slippage. | Fetch top-20 order-book depth snapshot (`api/v3/depth?limit=20` and `fapi/v1/depth?limit=20`) per sync to record `spread_bps` and estimated round-trip impact in bps for a `10,000 USDT` notional slice. |
| **Pre-trade check handoff** ([web/src/app/check/_components/check-screen.tsx](../web/src/app/check/_components/check-screen.tsx)) | `/check` initializes local React state with default pair/side/leverage and has no link to originating trade ideas. | Accept query/draft prefill (`?account=...&idea=...` or `?draft=...`), display originating idea rationale alongside the `CheckResult`, and pass optional `idea_id` to `POST /v1/orders` for audit and graduation tracking. |

---

## 4. Quantitative Trade-Idea Engine (`engine/src/ideas/`)

### 4.1 Hard Veto Filters (Pre-Scoring Gates)

Before a watched symbol receives a score, it must pass six binary safety gates. Failing any gate suppresses new idea generation on that pair/direction:

1. **Data freshness & asset eligibility:** Latest closed `1h` candle must be at most 65 minutes old; `coin_class != stable`; minimum history of `200` daily bars (or full listing history if newer, minimum `60` daily bars) and `500` hourly bars must exist.
2. **BTC systemic panic gate:** When `BTCUSDT` daily normalized ATR (`atr_1d_percent`) exceeds its trailing 180-day **92nd percentile** *and* `BTCUSDT` daily close sits below a falling `EMA(50)_1d`, **all Spot Buy (`long`) ideas are halted** across every altcoin, surfacing a *Retreat-to-Cash Regime* banner ([FEATURES.md](FEATURES.md#52-stablecoin-cash-role)).
3. **Microstructure liquidity gate:** Top-of-book `spread_bps > 25` or `10,000 USDT` depth slippage `> 35 bps` vetoes the symbol to prevent stop cascades on thin books. A spread of one price tick (within 5%) is exempt: it is the narrowest quote the book allows, not thinness (PEPE spot sits at ~27 bps purely from its tick). Missing or stale (> 2h) depth data also vetoes.
4. **Perpetual funding crowding gate (USDT-M futures only):** Long ideas are vetoed when 8-hour `funding_rate > +0.05%` (overcrowded longs paying ~55%+ annualized carry); short ideas are vetoed when `funding_rate < -0.05%` (acute short-squeeze risk).
5. **Overextension (anti-FOMO) gate:** If the latest `1h` close is already stretched more than `2.2 * ATR_1h` beyond `EMA(21)_1h` in the proposed direction, entry is vetoed until price mean-reverts or consolidates—preventing late entries with degraded reward-to-risk.
6. **Event & corroborated hazard gate:** Active corroborated `hack_exploit`, `delisting`, `depeg` alerts on the asset, or scheduled Tier-1 macro releases (FOMC rate decision, US CPI print) within the next `120` minutes, pause fresh entries or cap verdict status at `caution`. The gate is built in phase 2 but receives no hazards until the phase 5 news pipeline feeds it.

### 4.2 Volatility and Trend-Efficiency Estimators

Standard close-to-close indicators fail in 24/7 crypto markets due to intrabar wicks and sideways chop. The engine pairs Wilder ATR with two institutional estimators:

1. **Kaufman Efficiency Ratio ($\text{ER}_n$, pure `rust_decimal`):**
   Measures directional smoothness versus path noise over $n = 14$ bars:

   $$
   \text{ER}_{n,t} = \frac{\lvert C_t - C_{t-n} \rvert}{\sum_{i=t-n+1}^{t} \lvert C_i - C_{i-1} \rvert} \in [0, 1]
   $$

   Values near `1` indicate clean directional progression; values below `0.22` indicate whip-saw chop where trend-following breakouts fail.

2. **Yang-Zhang OHLC Volatility ($\sigma_{\text{YZ}}$) & ATR Percentile ($P_{\text{ATR}}$):**
   Combines close-to-open variance ($\sigma_o^2$), open-to-close variance ($\sigma_c^2$), and drift-independent Rogers-Satchell range variance ($\sigma_{\text{RS}}^2$) over window $N$:

   $$
   \sigma_{\text{YZ}}^2 = \sigma_o^2 + k \sigma_c^2 + (1 - k) \sigma_{\text{RS}}^2, \qquad k = \frac{0.34}{1.34 + \frac{N + 1}{N - 1}}
   $$

   Both `atr_1d_percent` and $\sigma_{\text{YZ},1d}$ are ranked against their trailing 180-day empirical distributions ($P_{\text{ATR}} \in [0, 100]$) to classify each symbol into one of four regimes:
   - `compression` ($P_{\text{ATR}} < 15$): Low volatility coil; pullback entries disabled, only volume-confirmed squeeze breakouts eligible.
   - `healthy_trend` ($15 \le P_{\text{ATR}} \le 80$ and $\text{ER}_{14} \ge 0.28$): Full trend-continuation scoring enabled.
   - `choppy_range` ($15 \le P_{\text{ATR}} \le 80$ and $\text{ER}_{14} < 0.22$, `ADX(14) < 18`): Trend signals suppressed.
   - `exhaustion_panic` ($P_{\text{ATR}} > 88$): Extreme volatility tail; new directional entries suppressed or penalized.

### 4.3 Four-Factor Orthogonal Scoring Model (`mtf_structural_v1`)

To avoid double-counting collinear oscillators, the baseline model aggregates **four orthogonal factor buckets** into a raw score $S_{\text{raw}} \in [0, 100]$. Spot accounts evaluate `long` only; USDT-M futures accounts evaluate `long` and `short` symmetrically.

| Factor Bucket | Max Points | Inputs (`1d` Structural Bias + `1h` Execution Trigger) | Scoring Logic (Long shown; Short is symmetric) |
| --- | --- | --- | --- |
| **1. Multi-Timeframe Trend** | **30** | `EMA(20)_1d`, `EMA(50)_1d`, `EMA(200)_1d`, `EMA(50)_1h`, ATR-normalized 5-day slope $S_{1d} = \frac{\text{EMA}_{20,1d}[t] - \text{EMA}_{20,1d}[t-5]}{\text{ATR}_{14,1d}}$ | `Close_1d > EMA50_1d > EMA200_1d` (`+12`), $S_{1d} \ge +0.20$ (`+10`, linear ramp from `0.05` to `0.25`), `Close_1h > EMA50_1h` and rising `EMA21_1h` (`+8`). |
| **2. Structural Entry Timing** | **30** | Evaluates `max(PullbackSetup, SqueezeBreakoutSetup)`:<br>• **Setup A (Trend Pullback):** Price retraced within `[-0.5, +0.6] * ATR_1h` of `EMA(21)_1h`, `RSI(14)_1h` reset into `[42, 56]`, and `MACD_hist_1h` turned upward with a close above prior bar's high.<br>• **Setup B (Volatility Squeeze Breakout):** 20-bar Bollinger Bandwidth in bottom `25th` percentile (90d lookback), `Close_1h > DonchianHigh(20)`, and candle body-to-range ratio $\frac{\lvert C - O \rvert}{H - L} \ge 0.65$. | Confirmed Setup A or Setup B awards `22–30` points based on trigger cleanliness; unconfirmed mid-air entries score `0–10`. |
| **3. Regime & Path Efficiency** | **20** | 180-day $P_{\text{ATR}}$, daily/hourly `ADX(14)`, Kaufman $\text{ER}_{14,1d}$ and $\text{ER}_{14,1h}$ | $P_{\text{ATR}} \in [20, 78]$ (`+8`), $\text{ER}_{14,1h} \ge 0.30$ (`+6`), `ADX(14)_1d >= 22` with positive `DI+ - DI-` spread (`+6`). |
| **4. Volume, Relative Strength & Positioning** | **20** | UTC hour-of-day normalized Relative Volume $\text{RVOL}_{1h} = \frac{QVol_{t}}{\text{Median}_{20}(QVol_{\text{hour}})}$, 7-day volatility-adjusted excess return vs BTC ($\text{RS}_{\text{BTC}}$), perpetual `funding_rate` & 24h `OI` delta | Impulse bar $\text{RVOL}_{1h} \ge 1.35$ (or quiet pullback $\le 0.80$ before turn) (`+8`), $\text{RS}_{\text{BTC}} > 0$ for longs / $< 0$ for shorts (`+7`), neutral-to-favorable funding & non-divergent OI (`+5`). |

- **Publication threshold:** Only candidates with **$S_{\text{raw}} \ge 68$** and zero hard vetoes become active trade ideas.
- **Structured bilingual explanations:** Every published idea stores an array of `Reason` objects (`factor_id`, `score`, `max_score`, `metric_snapshot`, `message_en`, `message_tr`) so neither the UI nor an LLM ever invents post-hoc technical rationales.

### 4.4 Pluggable `SignalModel` Trait and Simple Forecasting Baselines

To satisfy [README.md](../README.md#experimental-trade-ideas-planned-not-built) (*"Other methods, such as simple forecasting models, can be compared later through backtests"*), signal generation sits behind a Rust trait:

```rust
pub trait SignalModel: Send + Sync {
    fn id(&self) -> &'static str;
    fn evaluate(&self, ctx: &SymbolContext) -> Option<CandidateSignal>;
}
```

Alongside `mtf_structural_v1`, Phase 3 implements two lightweight, pure-Rust forecasting baselines for head-to-head walk-forward comparison (requiring no Python runtime or external ML serving):

1. **`ridge_arx_v1` ($L_2$-Regularized Linear Autoregression with Exogenous Factors):**
   Fits closed-form Ridge weights $w = (X^\top X + \lambda I)^{-1} X^\top y$ on rolling training windows to forecast 24-hour ATR-standardized return $\hat{y}_{t+24} = \frac{C_{t+24} - C_t}{\text{ATR}_{1d,t}}$ from lagged standardized `1h`/`4h`/`24h` returns, Kaufman $\text{ER}_{14}$, $\ln(\text{RVOL})$, lagged BTC standardized return, and perpetual funding rate. Emits an idea only when $\lvert \hat{y}_{t+24} \rvert$ exceeds a walk-forward validated threshold (e.g. $+0.85 \cdot \text{ATR}_{1d}$).
2. **`holt_damped_v1` (Damped-Trend Exponential Smoothing with Empirical Quantile Cones):**
   Applies Gardner-McKenzie damped linear exponential smoothing ($\phi \in [0.85, 0.96]$) on log-prices and estimates empirical residual quantiles ($P_{10}, P_{50}, P_{90}$) scaled by $\sigma_{\text{YZ}}$ to test whether directional skew exceeds `-1R / +2R` barriers.

### 4.5 Empirical Confidence Calibration (Wilson Lower Bound)

A raw heuristic score of `82/100` is an **ordinal rank**, not an 82% probability of winning. Presenting uncalibrated numbers misleads users.

Once a `strategy_id` accumulates resolved Triple-Barrier outcomes, the engine buckets raw scores into deciles/tiers (`68–74`, `75–82`, `83–100`) and computes the **Wilson 95% lower confidence bound** on empirical hit rate alongside net expectancy $E[R]$:

$$
p_{\text{Wilson}}^{-}(k, n) = \frac{\hat{p} + \frac{z^2}{2n} - z \sqrt{\frac{\hat{p}(1 - \hat{p})}{n} + \frac{z^2}{4n^2}}}{1 + \frac{z^2}{n}}, \qquad \hat{p} = \frac{k}{n}, \quad z = 1.96
$$

- Until a score bucket has at least $n = 30$ out-of-sample resolved ideas, the UI labels its confidence tier **`Unverified / Calibrating`** alongside the raw factor score (`78 / 100`) rather than claiming statistical confidence.

### 4.6 Phase 2 As Built

- `engine/src/ideas/publisher.rs` scores every watched pair 90 seconds after each market sync (so futures telemetry is fresh): spot `long`, and futures `long`/`short` for pairs with a perpetual. Vetoes run first; a vetoed candidate is not scored.
- Regimes `choppy_range`, `exhaustion_panic` and `unknown` (no ATR percentile yet) publish nothing; `transitional` (the gaps between the bands in 4.2) is scored normally.
- Unconfirmed entry setups score at most `6` of the `0–10` band. Futures funding/OI points use the perpetual's data for spot ideas too; pairs without a perpetual get `0` for that part.
- Stops round outward to 8 decimals so the stored barrier is always accepted by `RiskService/Check`; targets are exactly `2R`.
- Every run writes a `market.idea_runs` row (evaluated, published, refreshed, below threshold, suppressed by regime, vetoes per gate, BTC backdrop) that `GET /v1/ideas` returns as `last_run`, so an empty idea list is explained.
- `IdeasService/ListIdeas` previews each idea at the live price (Go supplies prices), selects $L^*$ (section 5) for futures and returns the same `CheckResponse` as `/v1/risk/check`; ideas whose live price is already past the stop or target come back with `actionable: false`.

---

## 5. Safe Futures Leverage Derivation (`engine/src/ideas/leverage.rs`)

In [engine/src/risk/mod.rs](../engine/src/risk/mod.rs), position notional on both spot and futures is fixed by account equity $Q$, effective trade risk fraction $r = \frac{\min(\text{profile risk}, \text{class cap})}{100}$, and fractional stop distance $d = \frac{\lvert E - S \rvert}{E}$ (with rounded base quantity $q$):

$$
\text{Notional} = q \times E \le Q \cdot \frac{r}{d}
$$

Crucially, **increasing integer leverage $L$ never increases position size or dollar profit on a winning trade**—it only shrinks `initial_margin = Notional / L` while pulling isolated `liquidation_price` closer to `stop`.

### 5.1 Exact Liquidation-Safe Upper Bound

In [engine/src/risk/mod.rs](../engine/src/risk/mod.rs) (`MAINTENANCE_MARGIN_RATE` $m = 0.005$, `LIQUIDATION_BUFFER_RATE` $b = 0.01$), the `liquidation_stop` rule requires the stop to clear estimated isolated liquidation by strictly more than $b \cdot E$ to achieve `Status::Pass`:

- **Long** ($\text{stop} = E(1 - d)$, $\text{liq} = \frac{E(L - 1)}{L(1 - m)}$):

  $$
  E(1 - d) - \frac{E(L - 1)}{L(1 - m)} > b \cdot E \implies L < \frac{1}{d + b + m(1 - d - b)}
  $$

- **Short** ($\text{stop} = E(1 + d)$, $\text{liq} = \frac{E(L + 1)}{L(1 + m)}$):

  $$
  \frac{E(L + 1)}{L(1 + m)} - E(1 + d) > b \cdot E \implies L < \frac{1}{d + b + m(1 + d + b)}
  $$

Let $L_{\text{liq}}(d, \text{side})$ be the largest integer strictly satisfying the inequality above (verified with exact `Decimal` cross-products, never float division). Because live perpetual markets experience mark-vs-last basis spikes, funding deductions and tiered maintenance rates, Metron applies a **safety haircut $\gamma = 0.65$** and hard **coin-class ceilings** ($L_{\text{class}}$: `core = 10`, `large = 5`, `small = 3`) well below Binance's `125x`:

$$
L_{\text{safe}} = \min\Big(L_{\text{class}}, \quad L_{\text{exch}}, \quad \max\big(1, \lfloor \gamma \cdot L_{\text{liq}}(d, \text{side}) \rfloor\big)\Big)
$$

### 5.2 Capital-Efficiency Lower Bound and Optimal Selection

To allow `max_open_positions` ($N_{\max}$, default `5`) to coexist while keeping `20%` of equity as unencumbered fee/drawdown reserve, each position slot targets a maximum initial-margin lock of $m_{\text{slot}} = \frac{0.80}{N_{\max}}$ (e.g. `16%` of equity when $N_{\max} = 5$):

$$
L_{\min} = \max\left(1, \left\lceil \frac{\text{Notional}}{m_{\text{slot}} \cdot Q} \right\rceil\right)
$$

**Deterministic Selection Rule:**
1. **Normal case ($L_{\min} \le L_{\text{safe}}$):** Choose **$L^* = L_{\min}$**. This selects the **lowest integer leverage** that keeps margin usage within the account's per-position slot while maximizing distance to liquidation.
2. **Wide-stop / high-risk conflict ($L_{\min} > L_{\text{safe}}$):** Set $L^* = L_{\text{safe}}$. If `Notional / L*` still fits free cash, keep full size with a margin-share note; if `Notional / L*` exceeds available cash, recommend capping `quantity` to fit available margin rather than raising leverage into liquidation danger.

**Worked Verification (`BTCUSDT` Short, `core` class):**
- Equity $Q = 10,000\text{ USDT}$, $N_{\max} = 5$ ($m_{\text{slot}} = 0.16$), effective risk $r = 0.015$ ($150\text{ USDT}$), daily ATR `2.5%` $\times 1.5 \implies d = 0.0375$ (`3.75%`).
- $\text{Notional} = 10,000 \times (0.015 / 0.0375) = 4,000\text{ USDT}$ (`40%` of equity).
- $L_{\text{liq}}(\text{short}) = \lfloor 1 / (0.0375 + 0.01 + 0.005 \times 1.0475) \rfloor = 18\text{x}$.
- $L_{\text{safe}} = \min(10, 125, \lfloor 18 \times 0.65 \rfloor) = \mathbf{10\text{x}}$.
- $L_{\min} = \lceil 4,000 / 1,600 \rceil = \mathbf{3\text{x}}$.
- **Selected Leverage $L^* = 3\text{x}$** (`initial_margin = 1,333.33 USDT`, estimated liquidation `+32.67%` above entry vs stop `+3.75%` above entry — passes every rule in `RiskService/Check` with zero cautions).

---

## 6. Honest Hit-Rate Accounting and Purged Walk-Forward Backtesting

### 6.1 Triple-Barrier Idea Lifecycle (`engine/src/ideas/resolver.rs`)

Every published idea is persisted immutably in `market.signal_ideas` at generation time (`published_at`) with three objective barriers (Marcos López de Prado's *Triple-Barrier Method*):

1. **Lower / Loss Barrier (`-1R`):** `stop_price` = `reference_entry ∓ ATR_1d * class_atr_multiplier`.
2. **Upper / Benchmark Target Barrier (`+2R`):** `target_price` = `reference_entry ± 2.0 * |reference_entry - stop_price|`.
3. **Vertical / Time Barrier (`expires_at`):** `published_at + 48 hours` for `1d/1h` swing ideas.

**Anti-Bias Resolution Rules:**
- **No deletion or retroactive editing:** Once written, an idea row cannot be deleted; superseding signals only close or mark expiry explicitly.
- **Cooldown deduplication:** While an `active` idea already exists for `(symbol, market, side, strategy_id)`, duplicate emissions on subsequent hourly syncs update telemetry rather than inflating sample count $N$.
- **Pessimistic intrabar tie-breaking:** If a single closed candle's `[low, high]` crosses *both* `stop_price` and `target_price`, the resolver unconditionally records **`hit_stop` (`-1R`)** rather than guessing intrabar tick order favorably.
- **Net-of-cost R-multiple (`net_r`):** Realized outcome deducts round-trip taker fees (`20 bps` spot, `10 bps` futures), observed `spread_bps / 2 + slippage_bps`, and cumulative 8-hour `funding_rate` payments over the holding window. Both **MFE** (*Maximum Favorable Excursion* in R) and **MAE** (*Maximum Adverse Excursion* in R) are stored to diagnose whether stops or targets are systematically too tight or wide.

### 6.2 Purged and Embargoed Walk-Forward Backtester (`engine/src/ideas/backtest.rs`)

Standard train/test splits leak future information when trade labels span `48` hours across the split boundary. Metron's backtester enforces **Purged & Embargoed Walk-Forward Cross-Validation**:

```text
|<--- In-Sample Train (60d) --->|<- Purge (48h) ->|<- Embargo (24h) ->|<--- Out-of-Sample Test (30d) --->|
```

- **Purge (`48h`):** Drops training candidates near the end of the In-Sample window whose `48h` Triple-Barrier horizon overlaps the test window.
- **Embargo (`24h`):** Inserts a buffer after the test boundary before the next rolling fold so serially correlated volatility spikes cannot bleed across folds.
- **Promotion Criteria:** A `SignalModel` is marked `experimental_unproven` in the UI unless its concatenated Out-of-Sample walk-forward run across at least `4` rolling folds achieves:
  - Sample size $N_{\text{OOS}} \ge 60$ trades,
  - Net after-cost expectancy $E[R]_{\text{OOS}} \ge +0.15R$,
  - Profit Factor $\ge 1.25$, and maximum cumulative R-drawdown $\le 12R$.

### 6.3 Phase 3 As Built

- **Resolver** (`engine/src/ideas/resolver.rs`): after every market sync it walks each `active` idea over the closed hourly candles opened since `published_at`. A candle touching both barriers is a stop; a gap through the stop fills at the candle open, a target fills at the target exactly; the vertical barrier expires at the close of the candle ending at `expires_at`. Only the outcome columns (`status`, `resolved_at`, `exit_price`, `net_r`, `mfe_r`, `mae_r`, `costs`) are written, and only while the row is still `active`.
- **Costs:** round trip = taker fee (`20` bps spot, `10` bps futures) + `spread_bps` + `2 × slippage_bps`, using the liquidity stored on the idea at publication (`entry_spread_bps`, `entry_slippage_bps`; `10` bps each when unknown). Futures pay the settled funding rates in `(published_at, exit]` from `market.funding_rates` (keyless `fapi/v1/fundingRate`, one year backfilled). The breakdown is stored in `costs`.
- **History:** the hourly backfill target is `8,760` bars (one year); existing installs extend backwards once (`market.history_backfills.target_bars`).
- **Calibration:** a win is `net_r > 0`. Tiers are `68–74`, `75–82`, `83–100`; a tier is `calibrated` once it has `30` resolved **live** ideas of the same strategy and market, and new ideas then store `calibrated_win_prob_low` (Wilson 95% lower bound). Backtest tiers are reported separately and never feed live calibration.
- **Baselines** (`engine/src/ideas/baselines.rs`) run only in backtests (`scorer::comparison_models`); live publishing stays `mtf_structural_v1`. `ridge_arx_v1` omits the lagged BTC return and funding regressors (no history in `SymbolContext`) and refits on the last 60 days of labelled hours at each evaluation. `holt_damped_v1` scales one-step residual quantiles by $\sqrt{24}$ instead of $\sigma_{\text{YZ}}$; because damping caps the trend forecast, it fires mainly on accelerations and therefore rarely. Both map their own threshold to a raw score of exactly `68`.
- **Backtester** (`engine/src/ideas/backtest.rs`): decisions every 4 hours on a shared UTC grid, the same features, regimes, vetoes, barriers, live-style dedup and resolver rules. All models are causal, so the train window is the history a fold could have used; folds roll every 30 days. Historical order books are not stored, so today's spread and slippage stand in for the whole history, and open interest is absent. Runs ~15 minutes after start-up when none finished in the last day, then daily, one at a time; `IdeasService/RunBacktest` runs one on demand (not exposed by the public API). `min_folds` counts folds that contain at least one test trade.
- **API:** `GET /v1/ideas/scorecard[?market=spot|futures][&strategy_id=…]` (same session policy as `/v1/ideas`) returns live scorecards per strategy, market and window (`30d`, `90d`, `all`) with tiers and coin-class breakdowns, plus `latest_backtest` (`null` before the first run).

---

## 7. Multi-Source News Verification and Event-Study Pipeline (`api/internal/news/`)

### 7.1 Ingestion Without Paid Terminal Dependencies

A background Go worker polls curated, keyless RSS/Atom and official regulatory feeds every 5 minutes (with HTTP `ETag` / `If-Modified-Since` caching and per-host rate limits):

- **Official Primary Sources (Tier-0):** Federal Reserve Press Releases (`federalreserve.gov`), US Bureau of Labor Statistics CPI/PPI releases (`bls.gov`), SEC Press Releases (`sec.gov`), and Binance Official Support Announcements (listings, delistings, margin/leverage changes, network halts).
- **Independent Crypto Editorial Desks (Tier-1):** CoinDesk, CoinTelegraph, The Block, Decrypt, Blockworks, CryptoSlate.

### 7.2 Syndication-Aware Deduplication (`SimHash` + Publisher Graph)

Counting raw URLs creates an **echo-chamber bug**: if one outlet publishes an unverified rumor and five aggregator sites syndicate or lightly rewrite it, naive counting marks the rumor "confirmed by 6 sources."

Metron prevents false corroboration in three deterministic steps:
1. **Publisher Ownership & Attribution Mapping:** Each feed domain maps to an `origin_publisher_group`. Furthermore, regex attribution scanning (`"according to CoinDesk"`, `"via Reuters"`, `"The Block reported"`) credits the cited primary origin group rather than the downstream re-blogger.
2. **64-bit Locality-Sensitive `SimHash`:** Normalized headline + lead tokens produce a 64-bit `SimHash`. Articles within a 12-hour window with Hamming distance $\le 3$ collapse into the same syndicate fingerprint under a single `origin_publisher_group`.
3. **Two-Source Verification State Machine (`app.news_clusters`):**
   - `official_primary`: Originated directly from a Tier-0 regulator or exchange announcement endpoint.
   - `single_source`: Reported by only **1** `origin_publisher_group` (`caution` badge: *"Single source — uncorroborated"*).
   - `corroborated`: Reported by **$\ge 2$ distinct `origin_publisher_group`s** with aligned event category and directional polarity (`safe` badge: *"Corroborated across N independent sources"*).
   - `conflicting`: Reported by $\ge 2$ groups with opposing factual claims or polarities (e.g., rumor versus official denial), surfaced with `limit`/`caution` styling and side-by-side source claims.

### 7.3 Event-Study Abnormal Return (`AR`) and "Priced-In" Detection

When a story cluster first appears at $t_0$ (`first_seen_at`), Go snapshots the live Redis price $P_{i,t_0}$ of each tagged asset alongside $P_{\text{BTC},t_0}$. On read, Metron computes the **Market-Adjusted Abnormal Return** and **ATR Excursion Ratio**:

$$
\text{AR}_i(t) = \frac{P_{i,t} - P_{i,t_0}}{P_{i,t_0}} - \beta_i \frac{P_{\text{BTC},t} - P_{\text{BTC},t_0}}{P_{\text{BTC},t_0}}, \qquad Z_{\text{move}} = \frac{\lvert \text{AR}_i(t) \rvert}{\text{NATR}_{1h}}
$$

When $Z_{\text{move}} \ge 2.0$, the news card flags **`Largely Priced In (>2.0x 1h ATR move since first report)`**, warning the user against chasing headline momentum late.

---

## 8. Portfolio Stress Testing and Journal Diagnostics

### 8.1 Asymmetric Conditional Downside Beta ($\beta^-$) & Reverse Stress Testing

Linear correlation underestimates crypto crash risk: altcoins that exhibit $\beta \approx 0.8$ on quiet days routinely exhibit $\beta^- \in [1.4, 2.2]$ during liquidation cascades as cross-asset correlations converge toward `1.0`.

`ScenarioService` in the Rust engine computes **Conditional Downside Beta** from trailing 60-day hourly returns conditioned on negative Bitcoin tail bars ($r_{\text{BTC}} < -\sigma_{\text{BTC}}$):

$$
\beta_i^- = \frac{\text{Cov}(r_i, r_{\text{BTC}} \mid r_{\text{BTC}} < -\sigma_{\text{BTC}})}{\text{Var}(r_{\text{BTC}} \mid r_{\text{BTC}} < -\sigma_{\text{BTC}})}
$$

For any preset macro scenario (**Optimistic**, **Base**, **Pessimistic**—e.g. dovish/neutral/hawkish FOMC or ETF inflow/outflow shock) or custom user shock (e.g. *"BTC -12%"*), the engine deterministically evaluates every open position in the account:
- Projected mark price using $\beta_i^-$ for downside shocks and $\beta_i^+$ for upside shocks,
- Exact **stop-hit simulation**: if projected price crosses `position.stop`, loss is capped at the stop *plus* a stress-slippage haircut (`2x` normal `slippage_bps` for spot/core, `4x` for small-cap),
- **Futures liquidation proximity**: flags any isolated position whose post-shock mark price breaches or enters the `1%` liquidation buffer before its stop,
- Post-shock account equity, realized + unrealized drawdown, and whether `daily_loss` or `weekly_loss` discipline brakes lock the account,
- **Reverse Stress Test:** Solves directly for the smallest percentage drop in `BTCUSDT` that (a) triggers the first open stop, (b) triggers the account's `daily_loss` brake, or (c) threatens any futures liquidation boundary.

### 8.2 Behavioral Journal & Historical Context Analyzer (`api/internal/intelligence/insights.go`)

Joining `app.positions`, `app.orders`, `app.risk_checks` and historical `market.candles` at `opened_at` produces deterministic behavioral diagnostics without sending raw ledgers to an LLM:
- **Session / UTC-hour breakdown:** Net R and win rate across 4-hour time blocks (e.g. catching late-night overtrading leaks).
- **Coin-class & side breakdown:** Expectancy in `core` vs `large` vs `small`, and `long` vs `short`.
- **Caution-override penalty:** Average `net_r` on trades opened with `cautions > 0` in `app.risk_checks` versus clean `pass` entries.
- **Post-loss revenge window:** Win rate and average R on orders opened within `60` minutes of a `stop` settlement.
- **Historical market context per trade:** Tags each past trade with the active BTC volatility regime, RSI extension and corroborated news clusters at the time `opened_at` occurred.

---

## 9. Vendor-Neutral Copilot, Prompt-Injection Isolation and Generative UI

### 9.1 Deferred LLM Selection (`api/internal/intelligence/llm/`)

No specific model vendor is hardcoded or required to start building Metron Intelligence. Go defines a minimal transport-agnostic interface:

```go
type Provider interface {
    Name() string
    StreamTurn(ctx context.Context, req TurnRequest) (TurnStream, error)
}
```

Configuration is entirely environment-driven at runtime:
- `AI_PROVIDER=disabled` (default when unset: `/ideas`, `/news`, `/portfolio` stress tests and journal diagnostics work 100% deterministically; `/intelligence` shows structured quick-actions instead of free-text chat).
- `AI_PROVIDER=openai_compat` with `AI_BASE_URL`, `AI_API_KEY` and `AI_MODEL`: connects with zero code changes to **Google Gemini** (`/v1beta/openai/`), **OpenAI**, **OpenRouter**, **DeepSeek**, **Groq**, or a local self-hosted **Ollama / vLLM** instance.
- Optional native adapters (`gemini`, `anthropic`) implement the same `Provider` interface if provider-specific caching or reasoning blocks are desired later.

### 9.2 Indirect Prompt-Injection Defense (Quarantined Data Boundary)

External RSS headlines and article bodies are **Untrusted Input**. Feeding raw scraped text into an agent that also holds order-drafting tools exposes the system to **Indirect Prompt Injection** (e.g. malicious text hidden in a blog feed instructing the model to draft a trade).

Metron enforces a strict **CaMeL-style capability separation**:
1. **No raw external text in the Privileged Copilot:** The conversational orchestrator (`agent.go`) *never* receives raw RSS descriptions or HTML. `get_verified_news` returns only sanitized enum fields (`category`, `verification_status`, `polarity`, `source_count`, `symbols`), exact `Decimal` price/AR metrics, and truncated plain-text headlines stripped of control/instruction patterns.
2. **Quarantined Ingestion:** If an optional LLM summarizer is ever used during news clustering, it runs in a **zero-tool Quarantined Context** constrained to a fixed JSON enum/fact schema, incapable of invoking account or trading tools.
3. **Inert Draft Capability:** Even the Privileged Copilot has **zero execution tools**. Its highest-privilege tool (`create_order_draft`) runs `RiskService/Check`, writes a `pending` row to `app.order_drafts` (expiring in 15 minutes), and returns a UI card. Only a direct, cookie-authenticated user click on `POST /v1/orders` can execute a trade.

### 9.3 Deterministic Tool Suite & Controlled Generative UI Cards

The Copilot orchestrator exposes seven strictly typed backend tools:
1. `get_account_risk_status(account_id)`
2. `list_ranked_trade_ideas(account_id, market?, symbol?, min_score?)`
3. `inspect_symbol_structure(symbol)`
4. `get_verified_news_clusters(symbol?, macro_only?, lookback_hours?)`
5. `get_journal_diagnostics(account_id, period)`
6. `simulate_portfolio_shock(account_id, btc_shock_percent | preset)`
7. `create_order_draft(account_id, symbol, side, manual_stop?, leverage?, idea_id?)`

Responses stream over Server-Sent Events (`POST /v1/intelligence/chat`) as typed envelopes (`text_delta`, `trade_idea_card`, `scenario_table_card`, `news_verification_card`, `journal_diagnostic_card`, `order_draft_card`). Both Next.js and Flutter render these payloads exclusively with hardened War-Room components from `design/tokens.json` (`JetBrains Mono` tabular numerals, 10-tick `Measure` rulers, `safe`/`caution`/`limit` badges, bilingual `en`/`tr` copy).

---

## 10. Guard Rails and the Market-Matched Paper Graduation Rule

Every guard rail in [README.md](../README.md#experimental-trade-ideas-planned-not-built) is enforced in Go and PostgreSQL—never only in client UI:

1. **Never automatic:** No background worker, webhook or AI tool can call `Exchange.Open`.
2. **Mandatory authoritative pre-trade check:** Every idea card previews against the user's saved `app.risk_profiles` via `RiskService/Check`, and `POST /v1/orders` re-evaluates under the account transaction lock. Any failed rule returns HTTP 422 `risk_blocked`.
3. **Market-Matched Paper Graduation Policy (Anti-Gaming):**
   An order referencing an `idea_id` (or originating from an `order_draft` tied to an idea) on a **live account (`type = 'live'`)** is rejected with HTTP 422 `paper_graduation_required` unless the authenticated user satisfies **all four** graduation conditions in the **matching market (`spot` for live spot; `futures` for live futures)**:
   - **Volume of settled trials:** At least **5 closed paper positions** linked to **5 distinct `idea_id`s** in that market (`app.positions.idea_id IS NOT NULL AND status = 'closed'`).
   - **Minimum holding / genuine resolution (anti-gaming):** Instant open-and-close clicks do not count; each qualifying paper position must either have closed via `stop`, reached at least `±0.5R`, or been held open for **at least 15 minutes** (`closed_at - opened_at >= interval '15 minutes'`).
   - **Multi-day discipline span:** Qualifying paper idea trades must span **at least 3 distinct UTC calendar days**, preventing rushed single-session bypasses.
   - **Clean active brakes & explicit opt-in:** Zero active `daily_loss` or `weekly_loss` brake blocks at order time, plus a recorded one-time acknowledgement (`ideas_live_unlocked_at` on `app.accounts`) alongside the existing mainnet confirmation (`confirm_live: true`).

### 10.1 Phase 4 Contract

Migration `db/app/00008_trade_ideas_tracking.sql`. All endpoints need a full session and return `Cache-Control: no-store`; errors keep each package's existing shape (`/v1/orders` uses the trading error object with `code`, `error_tr`).

**Qualifying paper idea trade** (per user and market): a row of `app.positions` on one of the user's `paper` accounts whose `market` matches, with `idea_id IS NOT NULL`, `status = 'closed'`, and at least one of `close_reason = 'stop'`, `closed_at - opened_at >= interval '15 minutes'`, `abs(realized_pnl) >= 0.5 * initial_risk`. `qualifying_trades` counts distinct `idea_id`s among them; `distinct_days` counts distinct UTC dates of their `opened_at`. `criteria_met` = `qualifying_trades >= 5 AND distinct_days >= 3`. `brakes_clear` = the account's daily and weekly realized loss are both below the saved profile's limits (the numbers `GET /v1/accounts/{id}/risk-status` shows).

`GET /v1/ideas/{id}` (no account; any status) → `200 {"idea": IdeaDetail}`, 400 `invalid_input` for a malformed id, 404 `idea_not_found`:

```json
{"idea": {"id": "…", "symbol": "BTCUSDT", "market": "futures", "side": "long", "strategy_id": "mtf_structural_v1",
  "raw_score": 77, "calibrated_win_prob_low": null, "regime": "trend", "setup": "pullback", "coin_class": "core",
  "reference_entry": "97000.5", "atr": "2100", "stop_price": "94900", "target_price": "101200", "max_safe_leverage": 6,
  "reasons": [{"factor_id": "mtf_trend", "score": 30, "max_score": 35, "metrics": {}, "message_en": "…", "message_tr": "…"}],
  "status": "active", "published_at": "2026-12-10T08:00:00Z", "expires_at": "2026-12-12T08:00:00Z",
  "resolved_at": null, "exit_price": null, "net_r": null}}
```

`GET /v1/accounts/{id}/idea-graduation` → `200 GraduationStatus` (404 `account_not_found` like risk-status):

```json
{"account_id": "…", "account_type": "live", "market": "spot",
 "required": {"trades": 5, "days": 3, "min_hold_minutes": 15, "min_abs_r": "0.5"},
 "qualifying_trades": 3, "distinct_days": 2, "criteria_met": false, "brakes_clear": true,
 "unlocked_at": null, "eligible": false}
```

`unlocked_at` is always `null` on paper accounts. `eligible` is `true` on paper accounts (no lock) and on live accounts only when `criteria_met && brakes_clear && unlocked_at != null`.

`POST /v1/accounts/{id}/idea-graduation/unlock` (body `{}`) records the one-time acknowledgement and returns the new `GraduationStatus`. Idempotent (keeps the first timestamp). 409 `live_account_required` on paper accounts; 422 `paper_graduation_required` with `"graduation": GraduationStatus` while `criteria_met` is false.

`POST /v1/orders` accepts optional `"idea_id": "<uuid>"`. Checks run before execution, in this order: malformed → 400 `invalid_input`; unknown → 404 `idea_not_found`; idea `market`, `symbol` or `side` differs from the account market and the order → 422 `idea_mismatch`; idea not `active` or `expires_at <= now()` → 422 `idea_expired`; live account that is not `eligible` (evaluated inside the account-locked transaction) → 422 `paper_graduation_required` with `"graduation": GraduationStatus`. None of these write an order row. On success and on `risk_blocked` rejections, `idea_id` is stored on `app.orders`, `app.positions` and the order's `app.risk_checks` row. `Position` and `Order` JSON gain `"idea_id": "<uuid>" | null`. The stop and leverage stay the user's: the web prefill uses the idea's `stop_price` and recommended leverage, but the API does not force them.

**Web.** `/ideas` (nav after Check): Spot/Futures tabs, optional account selector (sizes ideas with `account_id`, otherwise `market`), idea cards with score, confidence tier, side, entry/stop/target, leverage, the four-factor breakdown and the check verdict, the run backdrop when the list is empty, and the System Scorecard (`/v1/ideas/scorecard`: live windows, tiers, latest backtest per model). "Open in Check" links to `/check?idea=<id>[&account=<id>]`, which loads `GET /v1/ideas/{id}`, picks a matching-market account, prefills pair, side, manual stop and leverage, sends `idea_id` with the order, and shows `GraduationStatus` (progress and the unlock button) for live accounts and on `paper_graduation_required`.

---

## 11. Data Schemas and Service Contracts

### 11.1 Planned Migrations

- **`db/market/00002_futures_and_signals.sql` (Rust `engine`):**
  - `market.futures_metrics`: `symbol` PK, `mark_price`, `index_price`, `funding_rate`, `next_funding_at`, `open_interest_usdt`, `max_leverage`, `tick_size`, `step_size`, `spread_bps`, `slippage_10k_bps`, `updated_at`.
  - `market.signal_ideas`: `id` UUID PK, `symbol`, `market` (`spot`|`futures`), `side` (`long`|`short`), `strategy_id`, `raw_score` int, `calibrated_win_prob_low` numeric, `regime`, `reference_entry`, `atr`, `stop_price`, `target_price`, `max_safe_leverage` int, `reasons` jsonb, `features` jsonb, `status` (`active`|`hit_target`|`hit_stop`|`expired`|`invalidated`), `published_at`, `expires_at`, `resolved_at`, `exit_price`, `net_r` numeric, `mfe_r` numeric, `mae_r` numeric.
  - `market.backtest_runs`: Walk-forward fold metrics, `win_rate`, `expectancy_r`, `profit_factor`, `max_drawdown_r` and score-bucket calibration curves.
- **`db/app/00008_trade_ideas_tracking.sql` (Go `api`):**
  - Adds nullable `idea_id uuid` to `app.orders`, `app.positions` and `app.risk_checks`.
  - Adds `ideas_live_unlocked_at timestamptz` to `app.accounts`.
  - Adds `app.order_drafts` (`id`, `user_id`, `account_id`, `idea_id`, `symbol`, `side`, `manual_stop`, `leverage`, `check_result` jsonb, `status`, `expires_at`, `created_at`).
- **`db/app/00009_news_and_intelligence.sql` (Go `api`):**
  - `app.news_items`: Deduplicated feed entries with `origin_publisher_group`, `simhash` bigint, `symbols` text[], `category`, `polarity`, `published_at`.
  - `app.news_clusters`: Grouped stories with `verification_status`, `independent_source_count`, `conflict_summary_en`/`tr`, `price_at_first_seen` jsonb, `first_seen_at`, `updated_at`.
  - `app.intelligence_threads` and `app.intelligence_messages`: Conversational history and typed `ui_cards` JSON payloads per user.

### 11.2 gRPC Additions (`proto/metron/engine/v1/ideas.proto`)

- `IdeasService/ListIdeas`: Accepts `market`, optional `symbol`, and optional trusted account context (`account_equity`, `RiskProfile`, `Activity`, `current_class_holding` map) so Rust returns active ideas already enriched with exact `recommended_leverage`, `position_size`, `notional`, and `CheckResponse` verdict in a single round-trip.
- `IdeasService/GetScorecard`: Returns out-of-sample and live Triple-Barrier performance (`30d`, `90d`, `all`) broken down by market, coin class and score tier.
- `IdeasService/RunBacktest`: Runs purged walk-forward evaluation across registered `SignalModel` implementations.
- `ScenarioService/SimulateShock`: Computes conditional downside/upside beta shock outcomes and reverse stress thresholds for an account's open positions.

---

## 12. Eight-Phase Implementation Roadmap

Following [ROADMAP.md](ROADMAP.md#1-principles), every phase produces a self-contained, testable and user-visible result:

| Phase | Scope | Deliverables | Demonstrable Outcome & Verification |
| --- | --- | --- | --- |
| **1. Deep History & Futures Telemetry** | `engine/src/market/`, `db/market/00002` | 1,000d / 4,320h candle backfill + incremental sync; keyless Binance `fapi` funding, OI, exchange filters and order-book spread/slippage ingestion. | `GET /v1/markets` exposes ATR percentile, spread bps and perpetual funding rates; `cargo test` covers backfill pagination and decimal parsing. |
| **2. Quantitative Signal & Safe Leverage Engine** | `engine/src/ideas/`, `proto/` | `EMA`, `RSI`, `MACD`, `ADX`, Kaufman `ER`, Yang-Zhang volatility, `RVOL`, `RS_BTC`, hard veto gates, `mtf_structural_v1`, and exact safe leverage selector $L^*$ over gRPC. | `GET /v1/ideas?account_id=...` returns ranked spot/futures ideas with bilingual reasons, safe leverage and authoritative `CheckResponse` verdicts. |
| **3. Triple-Barrier Resolver & Walk-Forward Backtester** | `engine/src/ideas/resolver.rs`, `backtest.rs` | Automatic candle-close barrier resolution (pessimistic tie-break, fees/slippage/funding `net_r`, MFE/MAE), Wilson calibration, plus `ridge_arx_v1` and `holt_damped_v1` comparison models. | `GET /v1/ideas/scorecard` reports honest hit rate, net R expectancy and walk-forward fold comparison across models. |
| **4. Web Ideas Desk, `/check` Prefill & Paper Graduation** | `web/src/app/ideas/`, `api/internal/ideas/`, `db/app/00008` | War-Room `/ideas` screen (Spot/Futures tabs, factor breakdown, System Scorecard), one-click prefill into `/check?idea=...`, and the 4-part Paper Graduation lock on `POST /v1/orders`. | User inspects an idea on Web, opens it in `/check`, executes on a paper account, and sees live-account idea execution locked until graduation criteria are met. |
| **5. Multi-Source News & Event-Study Engine** | `api/internal/news/`, `db/app/00009` | RSS + Tier-0 Fed/BLS/SEC/Binance collector, publisher-group `SimHash` deduplication, `>=2` independent source verification, conflict flagging, and abnormal-return (`AR`) pricing badges; wires hazard flags into `IdeasService`. | `GET /v1/news` and Web news feed display corroborated vs single-source vs conflicting stories with post-news ATR excursion badges. |
| **6. Tail-Beta Stress Testing & Journal Diagnostics** | `engine/src/scenario/`, `api/internal/intelligence/insights.go` | Conditional downside beta ($\beta^-$) Optimistic/Base/Pessimistic simulator, Reverse Stress Test solver, and deterministic trade-journal behavioral analyzer. | Portfolio page renders interactive Stress Test scenarios (showing which stops or loss brakes trigger) and Journal Insight cards. |
| **7. Metron Intelligence Copilot & Order Draft Cards** | `api/internal/intelligence/`, `web/src/app/intelligence/` | Vendor-neutral `llm.Provider` (`disabled` / `openai_compat` / native), CaMeL prompt-injection isolation, 7 deterministic tools, SSE streaming and Controlled Generative UI cards (`order_draft_card` -> human confirmation). | User asks natural-language strategy/portfolio/news questions in `/intelligence` (or uses deterministic quick-actions without an API key) and confirms generated order tickets safely. |
| **8. Mobile Integration & End-to-End Hardening** | `mobile/lib/features/`, integration suites | Flutter Ideas & Intelligence screens reusing War-Room tokens, draft-to-check handoff, bilingual `en`/`tr` copy checks (`turkish-text.test.mjs`), and `TEST_DATABASE_URL` end-to-end tests. | Full parity for monitoring ideas, verified news, stress snapshots and human-confirmed order execution on mobile. |
