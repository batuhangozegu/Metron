package trading

import (
	"context"
	"errors"
	"net/http"
	"time"

	"github.com/batuhangozegu/metron/api/internal/auth"
	"github.com/batuhangozegu/metron/api/internal/httpjson"
	"github.com/batuhangozegu/metron/api/internal/risk"
	"github.com/go-chi/chi/v5"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

// Paper graduation rule (docs/INTELLIGENCE.md 10 and 10.1).
const (
	graduationTrades  = 5
	graduationDays    = 3
	graduationMinHold = 15
	graduationMinR    = "0.5"
)

var ErrGraduation = errors.New("paper graduation required")

// GraduationError carries the status shown in the 422 body.
type GraduationError struct{ Status Graduation }

func (GraduationError) Error() string        { return ErrGraduation.Error() }
func (GraduationError) Is(target error) bool { return target == ErrGraduation }
func (e GraduationError) Unwrap() error      { return ErrGraduation }

type GraduationRules struct {
	Trades         int    `json:"trades"`
	Days           int    `json:"days"`
	MinHoldMinutes int    `json:"min_hold_minutes"`
	MinAbsR        string `json:"min_abs_r"`
}

type Graduation struct {
	AccountID        string          `json:"account_id"`
	AccountType      string          `json:"account_type"`
	Market           string          `json:"market"`
	Required         GraduationRules `json:"required"`
	QualifyingTrades int             `json:"qualifying_trades"`
	DistinctDays     int             `json:"distinct_days"`
	CriteriaMet      bool            `json:"criteria_met"`
	BrakesClear      bool            `json:"brakes_clear"`
	UnlockedAt       *time.Time      `json:"unlocked_at"`
	Eligible         bool            `json:"eligible"`
}

// Progress is the data behind a graduation status, read from the database.
type Progress struct {
	Qualifying, Days int
	UnlockedAt       *time.Time
}

// IdeaRef is the part of market.signal_ideas an order is validated against.
type IdeaRef struct {
	Market, Symbol, Side, Status string
	ExpiresAt                    time.Time
}

func newGraduation(accountID, kind, market string, p Progress, brakesClear bool) Graduation {
	g := Graduation{AccountID: accountID, AccountType: kind, Market: market,
		Required:         GraduationRules{graduationTrades, graduationDays, graduationMinHold, graduationMinR},
		QualifyingTrades: p.Qualifying, DistinctDays: p.Days, BrakesClear: brakesClear}
	g.CriteriaMet = p.Qualifying >= graduationTrades && p.Days >= graduationDays
	if kind == "live" {
		if p.UnlockedAt != nil {
			t := p.UnlockedAt.UTC()
			g.UnlockedAt = &t
		}
		g.Eligible = g.CriteriaMet && brakesClear && p.UnlockedAt != nil
	} else {
		g.Eligible = true
	}
	return g
}

// checkIdea validates idea_id against the account market and the order. It runs
// before any order row is written.
func (s Service) checkIdea(ctx context.Context, tx Transaction, body Request) error {
	if body.IdeaID == nil {
		return nil
	}
	idea, err := tx.Idea(ctx, *body.IdeaID)
	if err != nil {
		return err
	}
	if idea.Market != tx.Account().Market || idea.Symbol != pair(body.Symbol) || idea.Side != body.Side {
		return ErrIdeaMismatch
	}
	if idea.Status != "active" || !idea.ExpiresAt.After(s.now()) {
		return ErrIdeaExpired
	}
	return nil
}

// requireGraduation runs inside the account-locked live transaction. account
// must carry the activity and profile of tx.Snapshot.
func (s Service) requireGraduation(ctx context.Context, tx Transaction, accountID string, account risk.Account) error {
	p, err := tx.IdeaProgress(ctx)
	if err != nil {
		return err
	}
	g := newGraduation(accountID, "live", tx.Account().Market, p, risk.LossBrakesClear(account))
	if !g.Eligible {
		return GraduationError{g}
	}
	return nil
}

const qualifyingSQL = `SELECT count(DISTINCT p.idea_id), count(DISTINCT (p.opened_at AT TIME ZONE 'UTC')::date),
	(SELECT ideas_live_unlocked_at FROM app.accounts WHERE id=$1::uuid)
	FROM app.accounts me
	JOIN app.accounts a ON a.user_id=me.user_id AND a.market=me.market AND a.type='paper'
	JOIN app.positions p ON p.account_id=a.id
	WHERE me.id=$1::uuid AND p.idea_id IS NOT NULL AND p.status='closed'
	AND (p.close_reason='stop' OR p.closed_at-p.opened_at >= interval '15 minutes' OR abs(p.realized_pnl) >= 0.5*p.initial_risk)`

func loadProgress(ctx context.Context, q risk.Querier, accountID string) (Progress, error) {
	var p Progress
	err := q.QueryRow(ctx, qualifyingSQL, accountID).Scan(&p.Qualifying, &p.Days, &p.UnlockedAt)
	return p, err
}

func (p *postgresTx) IdeaProgress(ctx context.Context) (Progress, error) {
	return loadProgress(ctx, p.Tx, p.accountID)
}

func (p *postgresTx) Idea(ctx context.Context, id string) (IdeaRef, error) {
	var idea IdeaRef
	err := p.QueryRow(ctx, `SELECT market,symbol,side,status,expires_at FROM market.signal_ideas WHERE id=$1::uuid`, id).
		Scan(&idea.Market, &idea.Symbol, &idea.Side, &idea.Status, &idea.ExpiresAt)
	if errors.Is(err, pgx.ErrNoRows) {
		err = ErrIdeaNotFound
	}
	return idea, err
}

// GraduationStore reads and records graduation state for an owned account.
type GraduationStore interface {
	// Progress returns the account type, market and counts; foreign accounts are risk.ErrAccountNotFound.
	Progress(ctx context.Context, owner, accountID string) (kind, market string, p Progress, err error)
	// Unlock keeps the first timestamp; non-live accounts are risk.ErrAccountNotFound.
	Unlock(ctx context.Context, owner, accountID string) error
}

type GraduationPostgres struct{ Pool *pgxpool.Pool }

func (g GraduationPostgres) Progress(ctx context.Context, owner, accountID string) (string, string, Progress, error) {
	var kind, market string
	err := g.Pool.QueryRow(ctx, `SELECT type,market FROM app.accounts WHERE user_id=$1::uuid AND id=$2::uuid
		AND quote_asset='USDT' AND type IN ('paper','live')`, owner, accountID).Scan(&kind, &market)
	if errors.Is(err, pgx.ErrNoRows) {
		return "", "", Progress{}, risk.ErrAccountNotFound
	}
	if err != nil {
		return "", "", Progress{}, err
	}
	p, err := loadProgress(ctx, g.Pool, accountID)
	return kind, market, p, err
}

func (g GraduationPostgres) Unlock(ctx context.Context, owner, accountID string) error {
	tag, err := g.Pool.Exec(ctx, `UPDATE app.accounts SET ideas_live_unlocked_at=COALESCE(ideas_live_unlocked_at,now())
		WHERE user_id=$1::uuid AND id=$2::uuid AND type='live'`, owner, accountID)
	if err == nil && tag.RowsAffected() != 1 {
		err = risk.ErrAccountNotFound
	}
	return err
}

// GraduationService serves the idea-graduation endpoints.
type GraduationService struct {
	Store    GraduationStore
	Accounts risk.Accounts
}

func (s GraduationService) Mount(r chi.Router) {
	r.Get("/v1/accounts/{id}/idea-graduation", s.get)
	r.Post("/v1/accounts/{id}/idea-graduation/unlock", s.unlock)
}

func (s GraduationService) status(ctx context.Context, owner, id string) (Graduation, error) {
	if !risk.ValidID(id) {
		return Graduation{}, risk.ErrAccountNotFound
	}
	if s.Store == nil || s.Accounts == nil {
		return Graduation{}, ErrUnavailable
	}
	kind, market, p, err := s.Store.Progress(ctx, owner, id)
	if err != nil {
		return Graduation{}, err
	}
	// The same numbers GET /v1/accounts/{id}/risk-status shows.
	account, err := s.Accounts.RiskAccount(ctx, owner, id, "")
	if err != nil {
		return Graduation{}, err
	}
	return newGraduation(id, kind, market, p, risk.LossBrakesClear(account)), nil
}

func (s GraduationService) get(w http.ResponseWriter, r *http.Request) {
	ctx, cancel := context.WithTimeout(r.Context(), 10*time.Second)
	defer cancel()
	g, err := s.status(ctx, auth.UserFromContext(ctx).ID, chi.URLParam(r, "id"))
	if err != nil {
		respondError(w, err, Execution{})
		return
	}
	httpjson.Write(w, 200, g)
}

func (s GraduationService) unlock(w http.ResponseWriter, r *http.Request) {
	var body struct{}
	if !httpjson.Decode(w, r, &body) {
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 10*time.Second)
	defer cancel()
	owner, id := auth.UserFromContext(ctx).ID, chi.URLParam(r, "id")
	g, err := s.status(ctx, owner, id)
	if err == nil && g.AccountType != "live" {
		err = ErrLiveRequired
	}
	if err == nil && !g.CriteriaMet {
		err = GraduationError{g}
	}
	if err == nil {
		err = s.Store.Unlock(ctx, owner, id)
	}
	if err == nil {
		g, err = s.status(ctx, owner, id)
	}
	if err != nil {
		respondError(w, err, Execution{})
		return
	}
	httpjson.Write(w, 200, g)
}
