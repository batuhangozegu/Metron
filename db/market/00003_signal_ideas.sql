-- Metron Intelligence phase 2 (docs/INTELLIGENCE.md sections 4, 5 and 11):
-- published trade ideas and a summary of every scoring run. Written only by
-- the Rust engine; the Go API reads ideas through IdeasService.

-- +goose Up

-- Spot price tick from api/v3/exchangeInfo PRICE_FILTER. A spread of one
-- tick is the narrowest the book can quote, so the liquidity gate does not
-- treat it as thin (PEPE spot sits at ~27 bps purely from its tick).
ALTER TABLE market.symbols ADD COLUMN spot_tick_size numeric;

-- One row per published idea. Rows are never deleted or retroactively
-- edited: phase 3's resolver only fills the outcome columns. While an
-- active, unexpired idea exists for (symbol, market, side, strategy_id),
-- later runs refresh last_* instead of inserting a duplicate.
CREATE TABLE market.signal_ideas (
    id                      uuid        PRIMARY KEY,
    symbol                  text        NOT NULL,
    market                  text        NOT NULL CHECK (market IN ('spot', 'futures')),
    side                    text        NOT NULL CHECK (side IN ('long', 'short')),
    strategy_id             text        NOT NULL,
    raw_score               integer     NOT NULL CHECK (raw_score BETWEEN 0 AND 100),
    -- Wilson lower bound once the score tier has >= 30 resolved ideas (phase 3).
    calibrated_win_prob_low numeric,
    regime                  text        NOT NULL,
    setup                   text        NOT NULL,
    coin_class              text        NOT NULL,
    reference_entry         numeric     NOT NULL, -- latest closed 1h close at publication
    atr                     numeric     NOT NULL, -- daily Wilder ATR used for the stop
    stop_price              numeric     NOT NULL, -- -1R barrier
    target_price            numeric     NOT NULL, -- +2R barrier
    max_safe_leverage       integer     NOT NULL, -- 1 for spot
    reasons                 jsonb       NOT NULL, -- [{factor_id, score, max_score, metrics, message_en, message_tr}]
    features                jsonb       NOT NULL, -- indicator snapshot at publication
    status                  text        NOT NULL DEFAULT 'active'
                            CHECK (status IN ('active', 'hit_target', 'hit_stop', 'expired', 'invalidated')),
    published_at            timestamptz NOT NULL,
    expires_at              timestamptz NOT NULL, -- published_at + 48h vertical barrier
    last_seen_at            timestamptz NOT NULL, -- latest run that still qualified it
    last_raw_score          integer     NOT NULL,
    resolved_at             timestamptz,
    exit_price              numeric,
    net_r                   numeric,
    mfe_r                   numeric,
    mae_r                   numeric
);

CREATE INDEX signal_ideas_active ON market.signal_ideas (market, status, expires_at);
CREATE INDEX signal_ideas_dedup ON market.signal_ideas (symbol, market, side, strategy_id, status);

-- One row per scoring run: how many candidates were evaluated, vetoed by
-- which gate, below threshold, published or refreshed, plus the BTC regime.
CREATE TABLE market.idea_runs (
    id                bigserial   PRIMARY KEY,
    run_at            timestamptz NOT NULL,
    spot_longs_halted boolean     NOT NULL,
    btc_atr_percentile numeric,
    summary           jsonb       NOT NULL -- {"spot": {...}, "futures": {...}}
);

-- +goose Down
DROP TABLE market.idea_runs;
DROP TABLE market.signal_ideas;
ALTER TABLE market.symbols DROP COLUMN spot_tick_size;
