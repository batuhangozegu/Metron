package ideas

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

func TestPostgresIdeaDetail(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL to a migrated test Postgres database")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	var id string
	err = pool.QueryRow(ctx, `INSERT INTO market.signal_ideas(id,symbol,market,side,strategy_id,raw_score,calibrated_win_prob_low,regime,setup,coin_class,reference_entry,atr,
		stop_price,target_price,max_safe_leverage,reasons,features,status,published_at,expires_at,last_seen_at,last_raw_score,resolved_at,exit_price,net_r)
		VALUES(gen_random_uuid(),'BTCUSDT','futures','long','mtf_structural_v1',77,0.5500,'trend','pullback','core',97000.50,2100.00,94900.00,101200,6,
		'[{"factor_id":"mtf_trend","score":30,"max_score":35,"metrics":{},"message_en":"a","message_tr":"ş"}]','{}','hit_stop',
		'2026-12-10 08:00:00+03','2026-12-12 08:00:00+03','2026-12-10 08:00:00+03',77,'2026-12-10 09:00:00+03',94900.0,-1.00) RETURNING id::text`).Scan(&id)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Exec(context.Background(), `DELETE FROM market.signal_ideas WHERE id=$1::uuid`, id)
	d, err := Postgres{Pool: pool}.Idea(ctx, id)
	if err != nil {
		t.Fatal(err)
	}
	if d.ReferenceEntry != "97000.5" || d.ATR != "2100" || d.StopPrice != "94900" || d.TargetPrice != "101200" || d.CalibratedWinProbLow == nil || *d.CalibratedWinProbLow != "0.55" ||
		d.ExitPrice == nil || *d.ExitPrice != "94900" || d.NetR == nil || *d.NetR != "-1" || d.Status != "hit_stop" || d.MaxSafeLeverage != 6 {
		t.Fatalf("%+v", d)
	}
	if d.PublishedAt.Location() != time.UTC || d.PublishedAt.Hour() != 5 || d.ResolvedAt == nil || d.ResolvedAt.Hour() != 6 {
		t.Fatalf("times not UTC: %v %v", d.PublishedAt, d.ResolvedAt)
	}
	if string(d.Reasons) == "" || d.Reasons[0] != '[' {
		t.Fatalf("reasons %s", d.Reasons)
	}
	if _, err = (Postgres{Pool: pool}).Idea(ctx, "33333333-3333-4333-8333-333333333333"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("unknown: %v", err)
	}
}
