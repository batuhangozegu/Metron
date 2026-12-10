package trading

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/batuhangozegu/metron/api/internal/auth"
	"github.com/batuhangozegu/metron/api/internal/cryptobox"
	"github.com/batuhangozegu/metron/api/internal/risk"
	"github.com/go-chi/chi/v5"
	"github.com/shopspring/decimal"
)

const ideaID = "22222222-2222-4222-8222-222222222222"

func ideaFixture(t *testing.T, market string) (Service, *memoryStore, http.Handler) {
	s, store, _, _, h := fixture(t)
	store.market = market
	store.ideas = map[string]IdeaRef{ideaID: {Market: market, Symbol: "BTCUSDT", Side: "long", Status: "active", ExpiresAt: testNow.Add(time.Hour)}}
	return s, store, h
}

func ideaOrder(id string) string {
	return `{"account_id":"` + testAccount + `","symbol":"BTCUSDT","side":"long","idea_id":"` + id + `"}`
}

func TestOrderIdeaPersistedPaper(t *testing.T) {
	_, store, h := ideaFixture(t, "spot")
	w := post(h, "/v1/orders", ideaOrder(ideaID))
	if w.Code != 201 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	var out struct {
		Order    Order    `json:"order"`
		Position Position `json:"position"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil {
		t.Fatal(err)
	}
	if out.Order.IdeaID == nil || *out.Order.IdeaID != ideaID || out.Position.IdeaID == nil || *out.Position.IdeaID != ideaID {
		t.Fatalf("idea_id missing: %s", w.Body)
	}
	if got := store.checkIdea[out.Order.ID]; got == nil || *got != ideaID {
		t.Fatalf("risk check idea_id %v", got)
	}
	// Orders without an idea serialize a null idea_id.
	w = post(h, "/v1/orders", orderBody)
	if w.Code != 201 || !strings.Contains(w.Body.String(), `"idea_id":null`) {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
}

func TestOrderIdeaRiskBlockedStillStoresIdea(t *testing.T) {
	s, store, _, engine, _ := fixture(t)
	store.ideas = map[string]IdeaRef{ideaID: {Market: "spot", Symbol: "BTCUSDT", Side: "long", Status: "active", ExpiresAt: testNow.Add(time.Hour)}}
	engine.blocked = true
	id := ideaID
	_, err := s.Open(context.Background(), "owner", Request{AccountID: testAccount, Symbol: "BTCUSDT", Side: "long", IdeaID: &id})
	if !errors.Is(err, ErrBlocked) || len(store.orders) != 1 || store.orders[0].IdeaID == nil || *store.orders[0].IdeaID != ideaID {
		t.Fatalf("%v %+v", err, store.orders)
	}
	if got := store.checkIdea[store.orders[0].ID]; got == nil || *got != ideaID {
		t.Fatal("blocked check lost idea_id")
	}
}

func TestOrderIdeaErrors(t *testing.T) {
	for _, tc := range []struct {
		name   string
		mutate func(*memoryStore)
		id     string
		code   int
		errID  string
	}{
		{name: "malformed", id: "not-a-uuid", code: 400, errID: "invalid_input"},
		{name: "unknown", id: "33333333-3333-4333-8333-333333333333", code: 404, errID: "idea_not_found"},
		{name: "market", id: ideaID, code: 422, errID: "idea_mismatch", mutate: func(s *memoryStore) {
			i := s.ideas[ideaID]
			i.Market = "futures"
			s.ideas[ideaID] = i
		}},
		{name: "symbol", id: ideaID, code: 422, errID: "idea_mismatch", mutate: func(s *memoryStore) {
			i := s.ideas[ideaID]
			i.Symbol = "ETHUSDT"
			s.ideas[ideaID] = i
		}},
		{name: "side", id: ideaID, code: 422, errID: "idea_mismatch", mutate: func(s *memoryStore) {
			i := s.ideas[ideaID]
			i.Side = "short"
			s.ideas[ideaID] = i
		}},
		{name: "status", id: ideaID, code: 422, errID: "idea_expired", mutate: func(s *memoryStore) {
			i := s.ideas[ideaID]
			i.Status = "hit_stop"
			s.ideas[ideaID] = i
		}},
		{name: "past expiry", id: ideaID, code: 422, errID: "idea_expired", mutate: func(s *memoryStore) {
			i := s.ideas[ideaID]
			i.ExpiresAt = testNow
			s.ideas[ideaID] = i
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, store, h := ideaFixture(t, "spot")
			if tc.mutate != nil {
				tc.mutate(store)
			}
			w := post(h, "/v1/orders", ideaOrder(tc.id))
			assertError(t, w, tc.code, tc.errID)
			if len(store.orders) != 0 || len(store.positions) != 0 || len(store.checks) != 0 {
				t.Fatal("rejected idea wrote rows")
			}
		})
	}
}

// liveIdeaFixture returns a live-account service with a valid idea.
func liveIdeaFixture(t *testing.T) (Service, *memoryStore, *fakeLiveExchange) {
	s, store, exchange, _ := liveFixture(t)
	store.ideas = map[string]IdeaRef{ideaID: {Market: "spot", Symbol: "BTCUSDT", Side: "long", Status: "active", ExpiresAt: testNow.Add(time.Hour)}}
	return s, store, exchange
}

func liveIdeaRequest() Request {
	id := ideaID
	r := liveRequest()
	r.IdeaID = &id
	return r
}

func TestLiveIdeaRequiresGraduation(t *testing.T) {
	now := testNow
	unlocked := &now
	for _, tc := range []struct {
		name     string
		progress Progress
		loss     bool
		wantOK   bool
	}{
		{name: "no progress", progress: Progress{}},
		{name: "too few trades", progress: Progress{Qualifying: 4, Days: 3, UnlockedAt: unlocked}},
		{name: "too few days", progress: Progress{Qualifying: 5, Days: 2, UnlockedAt: unlocked}},
		{name: "not unlocked", progress: Progress{Qualifying: 5, Days: 3}},
		{name: "brake active", progress: Progress{Qualifying: 5, Days: 3, UnlockedAt: unlocked}, loss: true},
		{name: "eligible", progress: Progress{Qualifying: 5, Days: 3, UnlockedAt: unlocked}, wantOK: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s, store, exchange := liveIdeaFixture(t)
			store.progress = tc.progress
			if tc.loss {
				pnl, closed, reason := "-400", testNow.Add(-time.Hour), "manual"
				store.positions["44444444-4444-4444-8444-444444444444"] = Position{ID: "44444444-4444-4444-8444-444444444444", Status: "closed", CoinClass: "core",
					Quantity: "1", EntryPrice: "100", InitialRisk: "10", RealizedPNL: &pnl, ClosedAt: &closed, CloseReason: &reason}
			}
			_, err := s.Open(context.Background(), "owner", liveIdeaRequest())
			if tc.wantOK {
				if err != nil || len(store.orders) != 1 || store.orders[0].IdeaID == nil {
					t.Fatalf("%v %+v", err, store.orders)
				}
				return
			}
			var graduation GraduationError
			if !errors.Is(err, ErrGraduation) || !errors.As(err, &graduation) || graduation.Status.Eligible || graduation.Status.AccountType != "live" {
				t.Fatalf("want graduation error, got %v", err)
			}
			if len(store.orders) != 0 || len(exchange.marketRequests) != 0 {
				t.Fatal("blocked live idea order reached the exchange or the database")
			}
		})
	}
}

func TestLiveIdeaNormalizesSymbol(t *testing.T) {
	s, store, _ := liveIdeaFixture(t)
	now := testNow
	store.progress = Progress{Qualifying: 5, Days: 3, UnlockedAt: &now}
	r := liveIdeaRequest()
	r.Symbol = "BTC"
	if _, err := s.Open(context.Background(), "owner", r); err != nil {
		t.Fatal(err)
	}
}

func TestLiveWithoutIdeaIgnoresGraduation(t *testing.T) {
	s, _, _ := liveIdeaFixture(t)
	if _, err := s.Open(context.Background(), "owner", liveRequest()); err != nil {
		t.Fatal(err)
	}
}

func TestLiveIdeaChecksPrecedeGraduation(t *testing.T) {
	s, store, _ := liveIdeaFixture(t)
	i := store.ideas[ideaID]
	i.Side = "short"
	store.ideas[ideaID] = i
	if _, err := s.Open(context.Background(), "owner", liveIdeaRequest()); !errors.Is(err, ErrIdeaMismatch) {
		t.Fatalf("got %v", err)
	}
}

func TestGraduationErrorWireBody(t *testing.T) {
	s, _, _ := liveIdeaFixture(t)
	_, err := s.Open(context.Background(), "owner", liveIdeaRequest())
	w := httptest.NewRecorder()
	respondError(w, err, Execution{})
	assertError(t, w, 422, "paper_graduation_required")
	var body struct {
		Graduation Graduation `json:"graduation"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &body); err != nil || body.Graduation.AccountID != testAccount || body.Graduation.Required.Trades != 5 || body.Graduation.Required.MinAbsR != "0.5" {
		t.Fatalf("graduation body: %s", w.Body)
	}
}

func TestNewGraduation(t *testing.T) {
	at := testNow
	paper := newGraduation("a", "paper", "spot", Progress{}, true)
	if !paper.Eligible || paper.UnlockedAt != nil || paper.CriteriaMet {
		t.Fatalf("paper %+v", paper)
	}
	g := newGraduation("a", "live", "futures", Progress{Qualifying: 7, Days: 3, UnlockedAt: &at}, true)
	if !g.CriteriaMet || !g.Eligible || g.UnlockedAt == nil || g.Market != "futures" {
		t.Fatalf("live %+v", g)
	}
	if g = newGraduation("a", "live", "spot", Progress{Qualifying: 5, Days: 3, UnlockedAt: &at}, false); g.Eligible || !g.CriteriaMet {
		t.Fatalf("brakes ignored %+v", g)
	}
}

type fakeGraduationStore struct {
	kind, market string
	progress     Progress
	unlocks      int
}

func (f *fakeGraduationStore) Progress(_ context.Context, owner, id string) (string, string, Progress, error) {
	if owner != "owner" || id != testAccount {
		return "", "", Progress{}, risk.ErrAccountNotFound
	}
	return f.kind, f.market, f.progress, nil
}
func (f *fakeGraduationStore) Unlock(context.Context, string, string) error {
	f.unlocks++
	if f.progress.UnlockedAt == nil {
		now := testNow
		f.progress.UnlockedAt = &now
	}
	return nil
}

type fakeRiskAccounts struct{ loss string }

func (f fakeRiskAccounts) RiskAccount(context.Context, string, string, string) (risk.Account, error) {
	rows := []risk.ActivityPosition{}
	if f.loss != "" {
		rows = append(rows, risk.ActivityPosition{Status: "closed", RealizedPNL: decimal.RequireFromString(f.loss), ClosedAt: testNow.Add(-time.Minute)})
	}
	a, _ := risk.AggregateActivity(rows, decimal.NewFromInt(1000), "core", "spot", testNow)
	return risk.Account{Equity: "1000", Market: "spot", Activity: a}, nil
}

func graduationHandler(store *fakeGraduationStore, loss string) http.Handler {
	box, err := cryptobox.New(base64.StdEncoding.EncodeToString(make([]byte, 32)))
	if err != nil {
		panic(err)
	}
	g := GraduationService{Store: store, Accounts: fakeRiskAccounts{loss}}
	r := chi.NewRouter()
	r.Use(ErrorShape)
	auth.HTTP{Service: &auth.Service{Store: sessionStore{}, Box: box, Now: time.Now}}.Mount(r, g.Mount)
	return r
}

func TestGraduationEndpoints(t *testing.T) {
	store := &fakeGraduationStore{kind: "live", market: "spot", progress: Progress{Qualifying: 5, Days: 3}}
	h := graduationHandler(store, "")
	url := "/v1/accounts/" + testAccount + "/idea-graduation"
	w := request(h, "GET", url, "", testToken, "application/json")
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"criteria_met":true`) || !strings.Contains(w.Body.String(), `"unlocked_at":null`) || !strings.Contains(w.Body.String(), `"eligible":false`) {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	for i := 0; i < 2; i++ {
		w = post(h, url+"/unlock", `{}`)
		if w.Code != 200 || !strings.Contains(w.Body.String(), `"eligible":true`) || !strings.Contains(w.Body.String(), `"unlocked_at":"2026-11-19T12:00:00Z"`) {
			t.Fatalf("unlock %d: %d %s", i, w.Code, w.Body)
		}
	}
	if store.unlocks != 2 {
		t.Fatalf("unlock calls %d", store.unlocks)
	}
	if w = post(h, url+"/unlock", `{"x":1}`); w.Code != 400 {
		t.Fatalf("strict body: %d %s", w.Code, w.Body)
	}
	if w = post(h, "/v1/accounts/55555555-5555-4555-8555-555555555555/idea-graduation/unlock", `{}`); w.Code != 404 {
		t.Fatalf("foreign: %d", w.Code)
	}
	assertError(t, request(h, "GET", "/v1/accounts/nope/idea-graduation", "", testToken, "application/json"), 404, "account_not_found")
}

func TestGraduationUnlockErrors(t *testing.T) {
	url := "/v1/accounts/" + testAccount + "/idea-graduation/unlock"
	paper := &fakeGraduationStore{kind: "paper", market: "spot"}
	w := post(graduationHandler(paper, ""), url, `{}`)
	assertError(t, w, 409, "live_account_required")
	if paper.unlocks != 0 {
		t.Fatal("paper account unlocked")
	}
	live := &fakeGraduationStore{kind: "live", market: "spot", progress: Progress{Qualifying: 4, Days: 3}}
	w = post(graduationHandler(live, ""), url, `{}`)
	assertError(t, w, 422, "paper_graduation_required")
	if live.unlocks != 0 || !strings.Contains(w.Body.String(), `"graduation":{"account_id"`) || !strings.Contains(w.Body.String(), `"qualifying_trades":4`) {
		t.Fatalf("%s", w.Body)
	}
	// An active loss brake does not stop the one-time acknowledgement.
	braked := &fakeGraduationStore{kind: "live", market: "spot", progress: Progress{Qualifying: 5, Days: 3}}
	w = post(graduationHandler(braked, "-100"), url, `{}`)
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"brakes_clear":false`) || !strings.Contains(w.Body.String(), `"eligible":false`) {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	// Paper accounts are always eligible with a null unlocked_at.
	w = request(graduationHandler(paper, ""), "GET", "/v1/accounts/"+testAccount+"/idea-graduation", "", testToken, "application/json")
	if w.Code != 200 || !strings.Contains(w.Body.String(), `"eligible":true`) || !strings.Contains(w.Body.String(), `"account_type":"paper"`) {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
}

func (tx *memoryTx) Idea(_ context.Context, id string) (IdeaRef, error) {
	idea, ok := tx.s.ideas[id]
	if !ok {
		return IdeaRef{}, ErrIdeaNotFound
	}
	return idea, nil
}
func (tx *memoryTx) IdeaProgress(context.Context) (Progress, error) { return tx.s.progress, nil }
