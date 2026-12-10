package ideas

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"
	"time"
)

type fakeStore struct {
	ideas map[string]IdeaDetail
	err   error
	asked []string
}

func (f *fakeStore) Idea(_ context.Context, id string) (IdeaDetail, error) {
	f.asked = append(f.asked, id)
	if f.err != nil {
		return IdeaDetail{}, f.err
	}
	if i, ok := f.ideas[id]; ok {
		return i, nil
	}
	return IdeaDetail{}, ErrNotFound
}

const detailID = "22222222-2222-4222-8222-222222222222"

func TestIdeaDetail(t *testing.T) {
	at := time.Date(2026, 12, 10, 8, 0, 0, 0, time.UTC)
	exit, r := "94900", "-1"
	store := &fakeStore{ideas: map[string]IdeaDetail{detailID: {ID: detailID, Symbol: "BTCUSDT", Market: "futures", Side: "long", StrategyID: "mtf_structural_v1",
		RawScore: 77, Regime: "trend", Setup: "pullback", CoinClass: "core", ReferenceEntry: "97000.5", ATR: "2100", StopPrice: "94900", TargetPrice: "101200",
		MaxSafeLeverage: 6, Reasons: json.RawMessage(`[{"factor_id":"mtf_trend","score":30}]`), Status: "hit_stop", PublishedAt: at, ExpiresAt: at.Add(48 * time.Hour),
		ResolvedAt: &at, ExitPrice: &exit, NetR: &r}}}
	h := router(t, Service{Store: store})
	w := get(h, "/v1/ideas/"+detailID, true)
	if w.Code != 200 || w.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	var body struct {
		Idea map[string]json.RawMessage `json:"idea"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &body); err != nil {
		t.Fatal(err)
	}
	want := map[string]string{"id": `"` + detailID + `"`, "reference_entry": `"97000.5"`, "calibrated_win_prob_low": `null`, "published_at": `"2026-12-10T08:00:00Z"`,
		"resolved_at": `"2026-12-10T08:00:00Z"`, "exit_price": `"94900"`, "net_r": `"-1"`, "max_safe_leverage": `6`, "status": `"hit_stop"`,
		"reasons": `[{"factor_id":"mtf_trend","score":30}]`}
	for k, v := range want {
		if string(body.Idea[k]) != v {
			t.Errorf("%s = %s, want %s", k, body.Idea[k], v)
		}
	}
	for _, k := range []string{"setup", "coin_class", "atr", "stop_price", "target_price", "regime", "expires_at", "strategy_id", "raw_score"} {
		if _, ok := body.Idea[k]; !ok {
			t.Errorf("missing %s", k)
		}
	}
}

func TestIdeaDetailErrors(t *testing.T) {
	store := &fakeStore{}
	h := router(t, Service{Store: store})
	if w := get(h, "/v1/ideas/"+detailID, false); w.Code != 401 {
		t.Fatalf("%d", w.Code)
	}
	for _, id := range []string{"nope", "1234", detailID + "0"} {
		if w := get(h, "/v1/ideas/"+id, true); w.Code != 400 || !strings.Contains(w.Body.String(), `"code":"invalid_input"`) {
			t.Fatalf("%s: %d %s", id, w.Code, w.Body)
		}
	}
	if len(store.asked) != 0 {
		t.Fatal("malformed id reached the store")
	}
	w := get(h, "/v1/ideas/"+detailID, true)
	if w.Code != 404 || !strings.Contains(w.Body.String(), `"code":"idea_not_found"`) || !strings.Contains(w.Body.String(), `"error_tr":"İşlem fikri bulunamadı.`) {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	store.err = errors.New("db down")
	if w = get(h, "/v1/ideas/"+detailID, true); w.Code != 503 {
		t.Fatalf("%d", w.Code)
	}
	if w = get(router(t, Service{}), "/v1/ideas/"+detailID, true); w.Code != 503 {
		t.Fatalf("no store: %d", w.Code)
	}
}

func TestIdeaDetailDoesNotShadowScorecard(t *testing.T) {
	store := &fakeStore{}
	h := router(t, Service{Store: store, Engine: &fakeEngine{}})
	if w := get(h, "/v1/ideas/scorecard", true); w.Code != 200 || len(store.asked) != 0 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
}
