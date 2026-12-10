-- Metron Intelligence phase 4 (docs/INTELLIGENCE.md sections 10 and 10.1):
-- link orders, positions and risk checks to the engine's trade ideas, record
-- the one-time live-ideas acknowledgement, and add order drafts (used from
-- phase 7). idea_id has no foreign key: market.signal_ideas is owned by the
-- Rust engine's migrations, and the API validates the id at order time.

-- +goose Up
ALTER TABLE app.orders ADD COLUMN idea_id uuid;
ALTER TABLE app.positions ADD COLUMN idea_id uuid;
ALTER TABLE app.risk_checks ADD COLUMN idea_id uuid;
ALTER TABLE app.accounts ADD COLUMN ideas_live_unlocked_at timestamptz;
ALTER TABLE app.accounts ADD CONSTRAINT accounts_ideas_unlock_live_only
    CHECK (ideas_live_unlocked_at IS NULL OR type = 'live');

-- Graduation counts closed paper positions that followed an idea.
CREATE INDEX positions_idea_closed ON app.positions (account_id, closed_at)
    WHERE idea_id IS NOT NULL AND status = 'closed';

CREATE TABLE app.order_drafts (
    id           uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id      uuid        NOT NULL REFERENCES app.users(id) ON DELETE CASCADE,
    account_id   uuid        NOT NULL REFERENCES app.accounts(id) ON DELETE CASCADE,
    idea_id      uuid,
    symbol       text        NOT NULL,
    side         text        NOT NULL CHECK (side IN ('long', 'short')),
    manual_stop  numeric     CHECK (manual_stop IS NULL OR manual_stop > 0),
    leverage     integer     CHECK (leverage IS NULL OR leverage BETWEEN 1 AND 125),
    check_result jsonb,
    status       text        NOT NULL DEFAULT 'pending'
                 CHECK (status IN ('pending', 'confirmed', 'discarded', 'expired')),
    expires_at   timestamptz NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX order_drafts_user_created ON app.order_drafts (user_id, created_at DESC);

-- +goose Down
DROP TABLE app.order_drafts;
DROP INDEX app.positions_idea_closed;
ALTER TABLE app.accounts DROP CONSTRAINT accounts_ideas_unlock_live_only;
ALTER TABLE app.accounts DROP COLUMN ideas_live_unlocked_at;
ALTER TABLE app.risk_checks DROP COLUMN idea_id;
ALTER TABLE app.positions DROP COLUMN idea_id;
ALTER TABLE app.orders DROP COLUMN idea_id;
