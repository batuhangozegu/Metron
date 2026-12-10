// Package ideas exposes the engine's experimental trade ideas. Scoring,
// sizing and risk checks stay in Rust; Go supplies the authenticated owner's
// account state and live prices. Ideas are previews and are never recorded.
package ideas

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"regexp"
	"sort"
	"time"

	"github.com/go-chi/chi/v5"
	"github.com/shopspring/decimal"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/encoding/protojson"

	"github.com/batuhangozegu/metron/api/internal/auth"
	enginev1 "github.com/batuhangozegu/metron/api/internal/gen/metron/engine/v1"
	"github.com/batuhangozegu/metron/api/internal/httpjson"
	"github.com/batuhangozegu/metron/api/internal/market"
	"github.com/batuhangozegu/metron/api/internal/risk"
)

type Engine interface {
	ListIdeas(context.Context, *enginev1.ListIdeasRequest, ...grpc.CallOption) (*enginev1.ListIdeasResponse, error)
	GetScorecard(context.Context, *enginev1.GetScorecardRequest, ...grpc.CallOption) (*enginev1.GetScorecardResponse, error)
}

type Service struct {
	Accounts risk.Accounts
	Engine   Engine
	Tickers  market.TickerSource
	Store    Store
}

var (
	uuid     = regexp.MustCompile(`^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$`)
	symbol   = regexp.MustCompile(`^[A-Z0-9]{1,26}USDT$`)
	strategy = regexp.MustCompile(`^[a-z0-9_]{1,64}$`)
)

func failure(w http.ResponseWriter, code int, id, en, tr string) {
	httpjson.Write(w, code, map[string]string{"code": id, "error": en, "error_tr": tr})
}

func engineFailure(w http.ResponseWriter, err error) {
	switch status.Code(err) {
	case codes.InvalidArgument, codes.OutOfRange:
		failure(w, 400, "invalid_input", "Invalid ideas request.", "Fikir isteği geçersiz.")
	default:
		failure(w, 503, "ideas_unavailable", "Trade ideas unavailable; fresh market data and the engine are required.", "İşlem fikirleri kullanılamıyor; güncel piyasa verisi ve hesaplama motoru gereklidir.")
	}
}

// Mount must be called in auth.HTTP.Mount's protected group.
func (s Service) Mount(r chi.Router) {
	r.Get("/v1/ideas", s.list)
	r.Get("/v1/ideas/scorecard", s.scorecard)
	r.Get("/v1/ideas/{id}", s.detail)
}

// scorecard serves the engine's honest live outcome statistics. It needs a
// session but no account.
func (s Service) scorecard(w http.ResponseWriter, r *http.Request) {
	if auth.UserFromContext(r.Context()).ID == "" {
		failure(w, 401, "authentication_required", "Authentication required.", "Oturum açmanız gerekiyor.")
		return
	}
	q := r.URL.Query()
	marketName, strategyID := q.Get("market"), q.Get("strategy_id")
	if (marketName != "" && marketName != "spot" && marketName != "futures") || (strategyID != "" && !strategy.MatchString(strategyID)) {
		failure(w, 400, "invalid_input", "Use an optional market (spot or futures) and an optional strategy_id.", "İsteğe bağlı market (spot ya da futures) ve isteğe bağlı strategy_id kullanın.")
		return
	}
	if s.Engine == nil {
		engineFailure(w, status.Error(codes.Unavailable, ""))
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 4*time.Second)
	defer cancel()
	request := &enginev1.GetScorecardRequest{}
	if marketName != "" {
		request.Market = &marketName
	}
	if strategyID != "" {
		request.StrategyId = &strategyID
	}
	result, err := s.Engine.GetScorecard(ctx, request)
	if err == nil && result == nil {
		err = status.Error(codes.Unavailable, "empty scorecard response")
	}
	if err != nil {
		engineFailure(w, err)
		return
	}
	raw, err := (protojson.MarshalOptions{UseProtoNames: true, EmitUnpopulated: true}).Marshal(result)
	var top map[string]json.RawMessage
	if err == nil {
		err = json.Unmarshal(raw, &top)
	}
	if err != nil {
		engineFailure(w, err)
		return
	}
	// protojson omits an unset optional message; the API contract says null.
	if result.LatestBacktest == nil {
		top["latest_backtest"] = json.RawMessage("null")
	}
	w.Header().Set("Cache-Control", "no-store")
	httpjson.Write(w, 200, top)
}

func (s Service) list(w http.ResponseWriter, r *http.Request) {
	userID := auth.UserFromContext(r.Context()).ID
	if userID == "" {
		failure(w, 401, "authentication_required", "Authentication required.", "Oturum açmanız gerekiyor.")
		return
	}
	q := r.URL.Query()
	accountID, marketName, sym := q.Get("account_id"), q.Get("market"), q.Get("symbol")
	if (sym != "" && !symbol.MatchString(sym)) || (marketName != "" && marketName != "spot" && marketName != "futures") ||
		(accountID == "" && marketName == "") {
		failure(w, 400, "invalid_input", "Use account_id or market (spot or futures), and an optional USDT symbol.", "account_id veya market (spot ya da futures) ve isteğe bağlı bir USDT işlem çifti kullanın.")
		return
	}
	if accountID != "" && !uuid.MatchString(accountID) {
		failure(w, 404, "account_not_found", "Account not found.", "Hesap bulunamadı.")
		return
	}
	if s.Engine == nil || (accountID != "" && s.Accounts == nil) {
		engineFailure(w, status.Error(codes.Unavailable, ""))
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 4*time.Second)
	defer cancel()
	request := &enginev1.ListIdeasRequest{Market: marketName}
	if sym != "" {
		request.Symbol = &sym
	}
	if accountID != "" {
		account, err := s.Accounts.RiskAccount(ctx, userID, accountID, "")
		if errors.Is(err, risk.ErrAccountNotFound) {
			failure(w, 404, "account_not_found", "Account not found.", "Hesap bulunamadı.")
			return
		}
		if err != nil {
			engineFailure(w, err)
			return
		}
		if (account.Market != "spot" && account.Market != "futures") || account.Activity == nil {
			engineFailure(w, status.Error(codes.Unavailable, ""))
			return
		}
		request.Market = account.Market
		// Learn the idea symbols first, then price only those pairs.
		plain, err := s.Engine.ListIdeas(ctx, &enginev1.ListIdeasRequest{Market: request.Market, Symbol: request.Symbol})
		if err != nil {
			engineFailure(w, err)
			return
		}
		request.LivePrices = s.prices(ctx, plain)
		request.Account = engineAccount(account)
	}
	result, err := s.Engine.ListIdeas(ctx, request)
	if err == nil && result == nil {
		err = status.Error(codes.Unavailable, "empty ideas response")
	}
	if err != nil {
		engineFailure(w, err)
		return
	}
	encoded, err := encode(request.Market, result)
	if err != nil {
		engineFailure(w, err)
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	httpjson.Write(w, 200, encoded)
}

func engineAccount(a risk.Account) *enginev1.IdeaAccount {
	holdings := map[string]decimal.Decimal{}
	if a.Market == "spot" && a.Snapshot != nil {
		for _, p := range a.Snapshot.Positions {
			if p.Status == "open" {
				holdings[p.CoinClass] = holdings[p.CoinClass].Add(p.Quantity.Mul(p.EntryPrice))
			}
		}
	}
	classes := make(map[string]string, len(holdings))
	for class, value := range holdings {
		classes[class] = value.RoundCeil(8).String()
	}
	return &enginev1.IdeaAccount{AccountEquity: a.Equity, RiskProfile: risk.ResolveProfile(a.Profile, nil).EngineProfile(),
		Activity: a.Activity, ClassHoldings: classes}
}

// prices reads one batch of tickers for the idea pairs; failures are skipped
// so the engine previews those pairs at the reference entry.
func (s Service) prices(ctx context.Context, listed *enginev1.ListIdeasResponse) map[string]string {
	if s.Tickers == nil || listed == nil {
		return nil
	}
	seen := map[string]bool{}
	var symbols []string
	for _, idea := range listed.Ideas {
		if idea != nil && !seen[idea.Symbol] {
			seen[idea.Symbol] = true
			symbols = append(symbols, idea.Symbol)
		}
	}
	if len(symbols) == 0 {
		return nil
	}
	sort.Strings(symbols)
	values, err := s.Tickers.Tickers(ctx, symbols)
	if err != nil {
		return nil
	}
	out := map[string]string{}
	for _, sym := range symbols {
		if price, err := decimal.NewFromString(values[sym]["price"]); err == nil && price.IsPositive() {
			out[sym] = price.String()
		}
	}
	return out
}

// encode keeps snake_case names, decimal strings and zero values. Each check
// carries the same shape as POST /v1/risk/check.
func encode(marketName string, result *enginev1.ListIdeasResponse) (map[string]json.RawMessage, error) {
	raw, err := (protojson.MarshalOptions{UseProtoNames: true, EmitUnpopulated: true}).Marshal(result)
	if err != nil {
		return nil, err
	}
	var top map[string]json.RawMessage
	if err := json.Unmarshal(raw, &top); err != nil {
		return nil, err
	}
	var ideas []map[string]json.RawMessage
	if err := json.Unmarshal(top["ideas"], &ideas); err != nil {
		return nil, err
	}
	if ideas == nil {
		ideas = []map[string]json.RawMessage{}
	}
	for i, idea := range result.Ideas {
		// protojson omits unset optional messages; the API contract says null.
		if idea == nil {
			continue
		}
		if idea.Leverage == nil {
			ideas[i]["leverage"] = json.RawMessage("null")
		}
		if idea.Check == nil {
			ideas[i]["check"] = json.RawMessage("null")
			continue
		}
		value, err := risk.CheckJSON(idea.Check, "stored")
		if err != nil {
			return nil, err
		}
		if ideas[i]["check"], err = json.Marshal(value); err != nil {
			return nil, err
		}
	}
	if top["ideas"], err = json.Marshal(ideas); err != nil {
		return nil, err
	}
	if marketName == "" && len(result.Ideas) > 0 {
		marketName = result.Ideas[0].Market
	}
	top["market"], err = json.Marshal(marketName)
	return top, err
}
