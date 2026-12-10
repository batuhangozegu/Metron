package trading

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/batuhangozegu/metron/api/internal/risk"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestPostgresIdeaGraduationAndOrders(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL to a migrated test Postgres database")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	var owner, other string
	for _, user := range []*string{&owner, &other} {
		must(pool.QueryRow(ctx, `INSERT INTO app.users(email,password_hash) VALUES(gen_random_uuid()::text || '@ideas.example.com','test-only') RETURNING id::text`).Scan(user))
		id := *user
		defer pool.Exec(context.Background(), `DELETE FROM app.users WHERE id=$1::uuid`, id)
	}
	account := func(user, kind, market string) string {
		t.Helper()
		var id string
		balance := "1000"
		if kind == "live" {
			balance = ""
		}
		must(pool.QueryRow(ctx, `INSERT INTO app.accounts(user_id,type,name,market,paper_balance) VALUES($1::uuid,$2,'Idea test',$3,NULLIF($4,'')::numeric) RETURNING id::text`,
			user, kind, market, balance).Scan(&id))
		return id
	}
	paperA, paperB, futures, live := account(owner, "paper", "spot"), account(owner, "paper", "spot"), account(owner, "paper", "futures"), account(owner, "live", "spot")
	foreignPaper := account(other, "paper", "spot")
	day := time.Now().UTC().Truncate(24*time.Hour).AddDate(0, 0, -20)
	ids := make([]string, 12)
	for i := range ids {
		must(pool.QueryRow(ctx, `SELECT gen_random_uuid()::text`).Scan(&ids[i]))
	}
	position := func(account string, idea *string, opened time.Time, held time.Duration, reason, pnl string) {
		t.Helper()
		_, err := pool.Exec(ctx, `INSERT INTO app.positions(id,account_id,symbol,side,quantity,entry_price,stop,coin_class,initial_risk,status,opened_at,closed_at,exit_price,realized_pnl,close_reason,idea_id)
			VALUES(gen_random_uuid(),$1::uuid,'BTCUSDT','long',1,100,90,'core',10,'closed',$2,$3,100,$4::numeric,$5,$6::uuid)`,
			account, opened, opened.Add(held), pnl, reason, idea)
		must(err)
	}
	progress := func(want Progress) {
		t.Helper()
		kind, market, p, err := GraduationPostgres{Pool: pool}.Progress(ctx, owner, live)
		must(err)
		if kind != "live" || market != "spot" || p.Qualifying != want.Qualifying || p.Days != want.Days {
			t.Fatalf("progress %s %s %+v, want %+v", kind, market, p, want)
		}
	}
	progress(Progress{})
	// Counts: a stop close counts even when instant.
	position(paperA, &ids[0], day.Add(time.Hour), time.Second, "stop", "-10")
	progress(Progress{Qualifying: 1, Days: 1})
	// Under 15 minutes and under 0.5R: does not count.
	position(paperA, &ids[1], day.Add(2*time.Hour), 5*time.Minute, "manual", "4.99")
	// Exactly 15 minutes counts; so does exactly 0.5R.
	position(paperB, &ids[2], day.AddDate(0, 0, 1).Add(time.Hour), 15*time.Minute, "manual", "0")
	position(paperB, &ids[3], day.AddDate(0, 0, 2).Add(time.Hour), time.Minute, "manual", "-5")
	progress(Progress{Qualifying: 3, Days: 3})
	// Duplicate idea ids, positions without an idea, other market, other user and live accounts are ignored.
	position(paperB, &ids[0], day.Add(5*time.Hour), time.Hour, "stop", "-10")
	position(paperA, nil, day.AddDate(0, 0, 4), time.Hour, "stop", "-10")
	position(futures, &ids[4], day.AddDate(0, 0, 5), time.Hour, "stop", "-10")
	position(foreignPaper, &ids[5], day.AddDate(0, 0, 6), time.Hour, "stop", "-10")
	position(live, &ids[6], day.AddDate(0, 0, 7), time.Hour, "stop", "-10")
	progress(Progress{Qualifying: 3, Days: 3})
	// An open position never counts.
	_, err = pool.Exec(ctx, `INSERT INTO app.positions(id,account_id,symbol,side,quantity,entry_price,stop,coin_class,initial_risk,status,opened_at,idea_id)
		VALUES(gen_random_uuid(),$1::uuid,'BTCUSDT','long',1,100,90,'core',10,'open',$2,$3::uuid)`, paperA, day.AddDate(0, 0, 8), ids[7])
	must(err)
	progress(Progress{Qualifying: 3, Days: 3})
	// Distinct days follow opened_at in UTC, not the number of trades.
	position(paperA, &ids[8], day.Add(3*time.Hour), time.Hour, "stop", "-10")
	position(paperA, &ids[9], day.Add(4*time.Hour), time.Hour, "stop", "-10")
	progress(Progress{Qualifying: 5, Days: 3})
	_, _, fut, err := GraduationPostgres{Pool: pool}.Progress(ctx, owner, futures)
	must(err)
	if fut.Qualifying != 1 || fut.Days != 1 {
		t.Fatalf("futures progress %+v", fut)
	}

	// Ownership: a foreign or paper account never unlocks.
	store := GraduationPostgres{Pool: pool}
	if _, _, _, err := store.Progress(ctx, other, live); !errors.Is(err, risk.ErrAccountNotFound) {
		t.Fatalf("foreign progress: %v", err)
	}
	if err := store.Unlock(ctx, owner, paperA); !errors.Is(err, risk.ErrAccountNotFound) {
		t.Fatalf("paper unlock: %v", err)
	}
	if err := store.Unlock(ctx, other, live); !errors.Is(err, risk.ErrAccountNotFound) {
		t.Fatalf("foreign unlock: %v", err)
	}
	must(store.Unlock(ctx, owner, live))
	_, _, first, err := store.Progress(ctx, owner, live)
	must(err)
	time.Sleep(20 * time.Millisecond)
	must(store.Unlock(ctx, owner, live))
	_, _, second, err := store.Progress(ctx, owner, live)
	must(err)
	if first.UnlockedAt == nil || second.UnlockedAt == nil || !first.UnlockedAt.Equal(*second.UnlockedAt) {
		t.Fatalf("unlock timestamp changed: %v %v", first.UnlockedAt, second.UnlockedAt)
	}
	if _, err := pool.Exec(ctx, `UPDATE app.accounts SET ideas_live_unlocked_at=now() WHERE id=$1::uuid`, paperA); err == nil {
		t.Fatal("paper account accepted an unlock timestamp")
	}

	// Idea-linked orders on the real tables.
	var idea string
	must(pool.QueryRow(ctx, `INSERT INTO market.signal_ideas(id,symbol,market,side,strategy_id,raw_score,regime,setup,coin_class,reference_entry,atr,stop_price,target_price,
		max_safe_leverage,reasons,features,status,published_at,expires_at,last_seen_at,last_raw_score)
		VALUES(gen_random_uuid(),'BTCUSDT','spot','long','mtf_structural_v1',70,'trend','pullback','core',100,5,95,110,1,'[]','{}','active',now(),now()+interval '1 hour',now(),70) RETURNING id::text`).Scan(&idea))
	defer pool.Exec(context.Background(), `DELETE FROM market.signal_ideas WHERE id=$1::uuid`, idea)
	var stale string
	must(pool.QueryRow(ctx, `INSERT INTO market.signal_ideas(id,symbol,market,side,strategy_id,raw_score,regime,setup,coin_class,reference_entry,atr,stop_price,target_price,
		max_safe_leverage,reasons,features,status,published_at,expires_at,last_seen_at,last_raw_score)
		VALUES(gen_random_uuid(),'BTCUSDT','spot','long','mtf_structural_v1',70,'trend','pullback','core',100,5,95,110,1,'[]','{}','active',now()-interval '3 hours',now()-interval '1 hour',now(),70) RETURNING id::text`).Scan(&stale))
	defer pool.Exec(context.Background(), `DELETE FROM market.signal_ideas WHERE id=$1::uuid`, stale)

	_, _, exchange, engine := liveFixture(t)
	s := Service{Store: Postgres{Pool: pool}, Live: fakeLiveProvider{exchange, "testnet"}, Exchange: Paper{Tickers: &ticker{value: "100"}}, Risk: risk.Service{Engine: engine}}
	open := func(account string, ideaID *string, symbol string) (Execution, error) {
		return s.Open(ctx, owner, Request{AccountID: account, Symbol: symbol, Side: "long", IdeaID: ideaID})
	}
	unknown := "33333333-3333-4333-8333-333333333333"
	if _, err := open(paperA, &unknown, "BTCUSDT"); !errors.Is(err, ErrIdeaNotFound) {
		t.Fatalf("unknown: %v", err)
	}
	if _, err := open(paperA, &stale, "BTCUSDT"); !errors.Is(err, ErrIdeaExpired) {
		t.Fatalf("expired: %v", err)
	}
	if _, err := open(futures, &idea, "BTCUSDT"); !errors.Is(err, ErrIdeaMismatch) {
		t.Fatalf("market mismatch: %v", err)
	}
	var orders int
	must(pool.QueryRow(ctx, `SELECT count(*) FROM app.orders WHERE account_id IN ($1::uuid,$2::uuid)`, paperA, futures).Scan(&orders))
	if orders != 0 {
		t.Fatalf("rejected idea orders wrote %d rows", orders)
	}
	stored := func(account string) (order, position, check *string) {
		t.Helper()
		must(pool.QueryRow(ctx, `SELECT o.idea_id::text,p.idea_id::text,(SELECT c.idea_id::text FROM app.risk_checks c WHERE c.order_id=o.id)
			FROM app.orders o JOIN app.positions p ON p.id=o.position_id WHERE o.account_id=$1::uuid AND o.purpose='open'`, account).Scan(&order, &position, &check))
		return
	}
	// Paper flow stores the idea on the order, position and risk check.
	if _, err := open(paperA, &idea, "BTCUSDT"); err != nil {
		t.Fatal(err)
	}
	if o, p, c := stored(paperA); o == nil || p == nil || c == nil || *o != idea || *p != idea || *c != idea {
		t.Fatalf("paper idea_id not stored: %v %v %v", o, p, c)
	}
	// Live flow: locked until the unlock exists, then it opens.
	must(store.Unlock(ctx, owner, live))
	_, err = pool.Exec(ctx, `UPDATE app.accounts SET ideas_live_unlocked_at=NULL WHERE id=$1::uuid`, live)
	must(err)
	_, err = open(live, &idea, "BTCUSDT")
	var gate GraduationError
	if !errors.As(err, &gate) || gate.Status.QualifyingTrades != 5 || gate.Status.DistinctDays != 3 || !gate.Status.CriteriaMet || gate.Status.UnlockedAt != nil || gate.Status.Eligible {
		t.Fatalf("live gate: %v %+v", err, gate)
	}
	must(store.Unlock(ctx, owner, live))
	opened, err := open(live, &idea, "BTCUSDT")
	if err != nil || opened.Position.IdeaID == nil || *opened.Position.IdeaID != idea {
		t.Fatalf("live open: %v %+v", err, opened.Position)
	}
	if o, p, c := stored(live); o == nil || p == nil || c == nil || *o != idea || *p != idea || *c != idea {
		t.Fatalf("live idea_id not stored: %v %v %v", o, p, c)
	}
	// Listed positions carry their idea id.
	positions, err := s.Store.Positions(ctx, owner, paperA, "open")
	found := false
	for _, p := range positions {
		found = found || (p.IdeaID != nil && *p.IdeaID == idea)
	}
	if err != nil || !found {
		t.Fatalf("listed %+v %v", positions, err)
	}
}
