-- Metron Intelligence phase 3 (docs/INTELLIGENCE.md sections 4.4, 4.5 and 6):
-- Triple-Barrier resolution of published ideas, funding history for net-of-cost
-- R, and walk-forward backtest runs. Written only by the Rust engine.

-- +goose Up

-- Settled 8h funding rates per perpetual, from keyless fapi/v1/fundingRate.
-- Used for the funding leg of net_r (live resolver and backtests).
CREATE TABLE market.funding_rates (
    futures_symbol text        NOT NULL,
    funding_time   timestamptz NOT NULL,
    funding_rate   numeric     NOT NULL, -- fraction: 0.0001 = 0.01%
    PRIMARY KEY (futures_symbol, funding_time)
);

-- Liquidity observed at publication, so resolution charges the costs the
-- idea faced when it was published. NULL on phase-2 rows: the resolver then
-- falls back to conservative defaults.
ALTER TABLE market.signal_ideas
    ADD COLUMN entry_spread_bps   numeric,
    ADD COLUMN entry_slippage_bps numeric,
    -- Cost breakdown of net_r in R: {gross_r, fee_r, spread_r, slippage_r, funding_r}.
    ADD COLUMN costs jsonb;

CREATE INDEX signal_ideas_resolved
    ON market.signal_ideas (strategy_id, market, resolved_at)
    WHERE status <> 'active';

-- How many bars the one-time backfill targeted, so raising the target
-- (hourly 4,320 -> 8,760 in phase 3) backfills further back once.
ALTER TABLE market.history_backfills ADD COLUMN target_bars integer;

-- One row per purged walk-forward run across the registered SignalModels.
CREATE TABLE market.backtest_runs (
    id          bigserial   PRIMARY KEY,
    started_at  timestamptz NOT NULL,
    finished_at timestamptz NOT NULL,
    trigger     text        NOT NULL CHECK (trigger IN ('schedule', 'manual')),
    symbols     text[]      NOT NULL,
    -- Serialized backtest::Report (fold windows, per-model OOS stats,
    -- promotion verdicts, score-tier calibration).
    report      jsonb       NOT NULL
);

CREATE INDEX backtest_runs_recent ON market.backtest_runs (finished_at DESC);

-- +goose Down
DROP TABLE market.backtest_runs;
ALTER TABLE market.history_backfills DROP COLUMN target_bars;
DROP INDEX market.signal_ideas_resolved;
ALTER TABLE market.signal_ideas
    DROP COLUMN costs,
    DROP COLUMN entry_slippage_bps,
    DROP COLUMN entry_spread_bps;
DROP TABLE market.funding_rates;
