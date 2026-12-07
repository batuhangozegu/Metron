-- Metron Intelligence phase 1 (docs/INTELLIGENCE.md sections 3 and 12):
-- deep candle history, volatility percentile, order-book liquidity and
-- USDT-M perpetual telemetry. Written only by the Rust engine.

-- +goose Up

-- Latest daily ATR% ranked against its own trailing 180 daily values,
-- 0-100. NULL until enough history exists.
ALTER TABLE market.symbols ADD COLUMN atr_1d_percentile numeric;

-- Spot top-of-book spread and round-trip impact of a 10,000 USDT market
-- order on each side, from a top-20 depth snapshot, in basis points.
-- slippage is NULL when 20 levels do not hold 10,000 USDT on a side;
-- depth_covers_10k says which case it is.
ALTER TABLE market.symbols
    ADD COLUMN spot_spread_bps       numeric,
    ADD COLUMN spot_slippage_10k_bps numeric,
    ADD COLUMN spot_depth_covers_10k boolean,
    ADD COLUMN depth_updated_at      timestamptz;

-- How far back each pair's candles have been backfilled. A row means the
-- one-time backfill finished, so restarts only sync the recent bars.
-- oldest_open_time is the earliest candle Binance returned (listing date
-- for young pairs).
CREATE TABLE market.history_backfills (
    symbol           text        NOT NULL,
    interval         text        NOT NULL CHECK (interval IN ('1h', '1d')),
    oldest_open_time timestamptz,
    completed_at     timestamptz NOT NULL,
    PRIMARY KEY (symbol, interval)
);

-- USDT-M perpetual metrics per watched spot pair, from Binance's keyless
-- fapi endpoints. symbol is the spot pair (PEPEUSDT); futures_symbol is the
-- contract (1000PEPEUSDT) and contract_multiplier how many base units one
-- contract unit stands for (1000), so prices divide by it to match spot.
-- Pairs without a perpetual have no row.
CREATE TABLE market.futures_metrics (
    symbol                    text        PRIMARY KEY,
    futures_symbol            text        NOT NULL,
    contract_multiplier       numeric     NOT NULL DEFAULT 1,
    mark_price                numeric,    -- per contract unit, as Binance quotes it
    index_price               numeric,
    funding_rate              numeric,    -- last 8h rate as a fraction: 0.0001 = 0.01%
    next_funding_at           timestamptz,
    open_interest             numeric,    -- in contracts
    open_interest_usdt        numeric,
    open_interest_usdt_24h_ago numeric,   -- from openInterestHist, for the 24h delta
    max_leverage              integer,    -- not in keyless endpoints: NULL until known
    tick_size                 numeric,
    step_size                 numeric,
    min_notional              numeric,
    spread_bps                numeric,
    slippage_10k_bps          numeric,
    depth_covers_10k          boolean,
    updated_at                timestamptz NOT NULL
);

-- +goose Down
DROP TABLE market.futures_metrics;
DROP TABLE market.history_backfills;
ALTER TABLE market.symbols
    DROP COLUMN atr_1d_percentile,
    DROP COLUMN spot_spread_bps,
    DROP COLUMN spot_slippage_10k_bps,
    DROP COLUMN spot_depth_covers_10k,
    DROP COLUMN depth_updated_at;
