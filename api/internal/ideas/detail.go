package ideas

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"time"

	"github.com/go-chi/chi/v5"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/shopspring/decimal"

	"github.com/batuhangozegu/metron/api/internal/auth"
	"github.com/batuhangozegu/metron/api/internal/httpjson"
)

var ErrNotFound = errors.New("idea not found")

// IdeaDetail is one stored idea in any status. Decimals are normalized strings.
type IdeaDetail struct {
	ID                   string          `json:"id"`
	Symbol               string          `json:"symbol"`
	Market               string          `json:"market"`
	Side                 string          `json:"side"`
	StrategyID           string          `json:"strategy_id"`
	RawScore             int32           `json:"raw_score"`
	CalibratedWinProbLow *string         `json:"calibrated_win_prob_low"`
	Regime               string          `json:"regime"`
	Setup                string          `json:"setup"`
	CoinClass            string          `json:"coin_class"`
	ReferenceEntry       string          `json:"reference_entry"`
	ATR                  string          `json:"atr"`
	StopPrice            string          `json:"stop_price"`
	TargetPrice          string          `json:"target_price"`
	MaxSafeLeverage      int32           `json:"max_safe_leverage"`
	Reasons              json.RawMessage `json:"reasons"`
	Status               string          `json:"status"`
	PublishedAt          time.Time       `json:"published_at"`
	ExpiresAt            time.Time       `json:"expires_at"`
	ResolvedAt           *time.Time      `json:"resolved_at"`
	ExitPrice            *string         `json:"exit_price"`
	NetR                 *string         `json:"net_r"`
}

type Store interface {
	Idea(context.Context, string) (IdeaDetail, error)
}

type Postgres struct{ Pool *pgxpool.Pool }

func (p Postgres) Idea(ctx context.Context, id string) (IdeaDetail, error) {
	var d IdeaDetail
	var required [4]string
	err := p.Pool.QueryRow(ctx, `SELECT id::text,symbol,market,side,strategy_id,raw_score,calibrated_win_prob_low::text,regime,setup,coin_class,
		reference_entry::text,atr::text,stop_price::text,target_price::text,max_safe_leverage,reasons,status,published_at,expires_at,
		resolved_at,exit_price::text,net_r::text FROM market.signal_ideas WHERE id=$1::uuid`, id).
		Scan(&d.ID, &d.Symbol, &d.Market, &d.Side, &d.StrategyID, &d.RawScore, &d.CalibratedWinProbLow, &d.Regime, &d.Setup, &d.CoinClass,
			&required[0], &required[1], &required[2], &required[3], &d.MaxSafeLeverage, &d.Reasons, &d.Status, &d.PublishedAt, &d.ExpiresAt,
			&d.ResolvedAt, &d.ExitPrice, &d.NetR)
	if errors.Is(err, pgx.ErrNoRows) {
		return d, ErrNotFound
	}
	if err != nil {
		return d, err
	}
	for i, target := range []*string{&d.ReferenceEntry, &d.ATR, &d.StopPrice, &d.TargetPrice} {
		if *target, err = normalize(required[i]); err != nil {
			return d, err
		}
	}
	for _, target := range []**string{&d.CalibratedWinProbLow, &d.ExitPrice, &d.NetR} {
		if *target == nil {
			continue
		}
		value, err := normalize(**target)
		if err != nil {
			return d, err
		}
		*target = &value
	}
	d.PublishedAt, d.ExpiresAt = d.PublishedAt.UTC(), d.ExpiresAt.UTC()
	if d.ResolvedAt != nil {
		t := d.ResolvedAt.UTC()
		d.ResolvedAt = &t
	}
	return d, nil
}

func normalize(value string) (string, error) {
	d, err := decimal.NewFromString(value)
	return d.String(), err
}

func (s Service) detail(w http.ResponseWriter, r *http.Request) {
	if auth.UserFromContext(r.Context()).ID == "" {
		failure(w, 401, "authentication_required", "Authentication required.", "Oturum açmanız gerekiyor.")
		return
	}
	id := chi.URLParam(r, "id")
	if !uuid.MatchString(id) {
		failure(w, 400, "invalid_input", "Idea id must be a UUID.", "Fikir kimliği bir UUID olmalıdır.")
		return
	}
	if s.Store == nil {
		engineFailure(w, errors.New("no idea store"))
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 4*time.Second)
	defer cancel()
	idea, err := s.Store.Idea(ctx, id)
	if errors.Is(err, ErrNotFound) {
		failure(w, 404, "idea_not_found", "Trade idea not found.", "İşlem fikri bulunamadı.")
		return
	}
	if err != nil {
		engineFailure(w, err)
		return
	}
	httpjson.Write(w, 200, map[string]IdeaDetail{"idea": idea})
}
