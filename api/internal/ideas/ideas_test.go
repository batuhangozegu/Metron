package ideas

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/go-chi/chi/v5"
	"github.com/shopspring/decimal"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/batuhangozegu/metron/api/internal/auth"
	"github.com/batuhangozegu/metron/api/internal/cryptobox"
	enginev1 "github.com/batuhangozegu/metron/api/internal/gen/metron/engine/v1"
	"github.com/batuhangozegu/metron/api/internal/risk"
)

const accountID = "11111111-1111-4111-8111-111111111111"
const token = "sssssssssssssssssssssssssssssssssssssssssss"

type fakeAuth struct{ auth.Store }

func (fakeAuth) ResolveSession(_ context.Context, hash []byte, pending bool, _ time.Time) (auth.User, error) {
	if pending || !bytes.Equal(hash, auth.TokenHash(token)) {
		return auth.User{}, auth.ErrUnauthorized
	}
	return auth.User{ID: "user-1"}, nil
}

type fakeAccounts struct{ account risk.Account }

func (f fakeAccounts) RiskAccount(_ context.Context, user, id, _ string) (risk.Account, error) {
	if user != "user-1" || id != accountID {
		return risk.Account{}, risk.ErrAccountNotFound
	}
	return f.account, nil
}

type fakeEngine struct {
	requests []*enginev1.ListIdeasRequest
	err      error
}

func (f *fakeEngine) ListIdeas(_ context.Context, req *enginev1.ListIdeasRequest, _ ...grpc.CallOption) (*enginev1.ListIdeasResponse, error) {
	f.requests = append(f.requests, req)
	if f.err != nil {
		return nil, f.err
	}
	idea := &enginev1.Idea{Id: "i1", Symbol: "BTCUSDT", Market: req.Market, Side: "long", RawScore: 80, ReferenceEntry: "100",
		Reasons: []*enginev1.IdeaReason{{FactorId: "mtf_trend", Score: 20, MaxScore: 25, Metrics: map[string]string{"a": "1"}}}}
	if req.Account != nil {
		idea.PreviewEntry, idea.Actionable = "101", true
		idea.Leverage = &enginev1.LeverageSelection{Recommended: 3}
		idea.Check = &enginev1.CheckResponse{Symbol: "BTCUSDT", Allowed: true, Verdict: "pass"}
	}
	return &enginev1.ListIdeasResponse{Ideas: []*enginev1.Idea{idea}, Backdrop: &enginev1.MarketBackdrop{}, LastRun: &enginev1.RunSummary{Vetoed: map[string]uint32{"g": 2}}}, nil
}

type fakeTickers struct{ asked []string }

func (f *fakeTickers) Tickers(_ context.Context, symbols []string) (map[string]map[string]string, error) {
	f.asked = symbols
	return map[string]map[string]string{"BTCUSDT": {"price": "101.5"}}, nil
}

func router(t *testing.T, s Service) http.Handler {
	t.Helper()
	box, err := cryptobox.New(base64.StdEncoding.EncodeToString(make([]byte, 32)))
	if err != nil {
		t.Fatal(err)
	}
	r := chi.NewRouter()
	h := auth.HTTP{Service: &auth.Service{Store: fakeAuth{}, Box: box, Now: time.Now}}
	h.Mount(r, s.Mount)
	return r
}

func get(h http.Handler, target string, authed bool) *httptest.ResponseRecorder {
	r := httptest.NewRequest(http.MethodGet, target, nil)
	if authed {
		r.AddCookie(&http.Cookie{Name: auth.CookieName, Value: token})
	}
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w
}

func spotAccount() risk.Account {
	d := decimal.RequireFromString
	return risk.Account{Equity: "10000", Market: "spot", Activity: &enginev1.Activity{OpenRiskPercent: "0"},
		Snapshot: &risk.ActivitySnapshot{Positions: []risk.ActivityPosition{
			{Status: "open", CoinClass: "core", Quantity: d("0.1"), EntryPrice: d("100.123456789")},
			{Status: "open", CoinClass: "core", Quantity: d("1"), EntryPrice: d("5")},
			{Status: "open", CoinClass: "small", Quantity: d("2"), EntryPrice: d("3")},
			{Status: "closed", CoinClass: "small", Quantity: d("100"), EntryPrice: d("3")},
		}}}
}

func TestRejections(t *testing.T) {
	e := &fakeEngine{}
	h := router(t, Service{Accounts: fakeAccounts{spotAccount()}, Engine: e, Tickers: &fakeTickers{}})
	if w := get(h, "/v1/ideas?market=spot", false); w.Code != 401 {
		t.Fatalf("got %d", w.Code)
	}
	if w := get(h, "/v1/ideas?account_id=33333333-3333-4333-8333-333333333333", true); w.Code != 404 {
		t.Fatalf("got %d", w.Code)
	}
	for _, q := range []string{"", "?market=margin", "?market=spot&symbol=btcusdt", "?market=spot&symbol=BTCUSD", "?market=spot&symbol=" + "A1234567890123456789012345" + "AUSDT"} {
		w := get(h, "/v1/ideas"+q, true)
		var body map[string]string
		_ = json.Unmarshal(w.Body.Bytes(), &body)
		if w.Code != 400 || body["code"] != "invalid_input" || body["error_tr"] == "" {
			t.Fatalf("%q: %d %s", q, w.Code, w.Body)
		}
	}
	if len(e.requests) != 0 {
		t.Fatal("engine called for invalid requests")
	}
}

func TestUnsizedListing(t *testing.T) {
	e := &fakeEngine{}
	w := get(router(t, Service{Engine: e}), "/v1/ideas?market=futures&symbol=BTCUSDT", true)
	if w.Code != 200 || len(e.requests) != 1 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	req := e.requests[0]
	if req.Market != "futures" || req.GetSymbol() != "BTCUSDT" || req.Account != nil || len(req.LivePrices) != 0 {
		t.Fatalf("%v", req)
	}
	var body map[string]any
	if err := json.Unmarshal(w.Body.Bytes(), &body); err != nil {
		t.Fatal(err)
	}
	idea := body["ideas"].([]any)[0].(map[string]any)
	if body["market"] != "futures" || idea["leverage"] != nil || idea["check"] != nil {
		t.Fatalf("%s", w.Body)
	}
	for _, key := range []string{"leverage", "check", "preview_entry", "actionable", "reasons", "max_safe_leverage", "last_raw_score", "expires_at"} {
		if _, ok := idea[key]; !ok {
			t.Fatalf("missing %s in %s", key, w.Body)
		}
	}
	if _, ok := body["backdrop"].(map[string]any)["spot_longs_halted"]; !ok {
		t.Fatalf("%s", w.Body)
	}
	if body["last_run"].(map[string]any)["vetoed"].(map[string]any)["g"] != float64(2) {
		t.Fatalf("%s", w.Body)
	}
}

func TestSizedListingSendsAccountContext(t *testing.T) {
	e, tick := &fakeEngine{}, &fakeTickers{}
	w := get(router(t, Service{Accounts: fakeAccounts{spotAccount()}, Engine: e, Tickers: tick}), "/v1/ideas?account_id="+accountID, true)
	if w.Code != 200 || len(e.requests) != 2 {
		t.Fatalf("%d %s", w.Code, w.Body)
	}
	if e.requests[0].Account != nil || len(tick.asked) != 1 || tick.asked[0] != "BTCUSDT" {
		t.Fatalf("first call %v asked %v", e.requests[0], tick.asked)
	}
	req := e.requests[1]
	a := req.Account
	if req.Market != "spot" || a.AccountEquity != "10000" || req.LivePrices["BTCUSDT"] != "101.5" {
		t.Fatalf("%v", req)
	}
	// 0.1*100.123456789 + 5 = 15.0123456789 -> ceil 8 dp; small = 6.
	if a.ClassHoldings["core"] != "15.01234568" || a.ClassHoldings["small"] != "6" || len(a.ClassHoldings) != 2 {
		t.Fatalf("%v", a.ClassHoldings)
	}
	p := risk.DefaultProfile()
	if a.RiskProfile.RiskPerTradePercent != p.RiskPerTradePercent || a.RiskProfile.TargetRiskReward != p.TargetRiskReward || a.Activity.OpenRiskPercent != "0" {
		t.Fatalf("%v", a.RiskProfile)
	}
	var body map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &body)
	idea := body["ideas"].([]any)[0].(map[string]any)
	check := idea["check"].(map[string]any)
	if idea["leverage"].(map[string]any)["recommended"] != float64(3) || check["verdict"] != "pass" || check["profile_source"] != "stored" || idea["preview_entry"] != "101" {
		t.Fatalf("%s", w.Body)
	}
}

func TestFuturesIgnoresSpotHoldings(t *testing.T) {
	a := spotAccount()
	a.Market = "futures"
	if got := engineAccount(a).ClassHoldings; len(got) != 0 {
		t.Fatalf("%v", got)
	}
}

func TestEngineErrors(t *testing.T) {
	for code, want := range map[codes.Code]int{codes.Unavailable: 503, codes.Internal: 503, codes.InvalidArgument: 400} {
		e := &fakeEngine{err: status.Error(code, "x")}
		w := get(router(t, Service{Engine: e}), "/v1/ideas?market=spot", true)
		if w.Code != want {
			t.Fatalf("%v: %d", code, w.Code)
		}
		if want == 503 {
			var body map[string]string
			_ = json.Unmarshal(w.Body.Bytes(), &body)
			if body["code"] != "ideas_unavailable" {
				t.Fatalf("%s", w.Body)
			}
		}
	}
}
