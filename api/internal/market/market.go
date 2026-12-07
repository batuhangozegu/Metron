// Package market serves the engine's market statistics and latest cached tickers.
package market

import (
	"context"
	"encoding/json"
	"net/http"
	"strconv"
	"time"

	"github.com/shopspring/decimal"
)

// DefaultATRMultiplier is the system stop default until roadmap step 3 adds
// per-class risk rules. Stablecoins have no suggested stop.
const DefaultATRMultiplier = "1.5"

type Symbol struct {
	Symbol, BaseAsset, QuoteAsset, CoinClass string
	ATR, ATRPercent                          *string

	ATRPercentile                     *string
	SpotSpreadBPS, SpotSlippage10kBPS *string
	SpotDepthCovers10k                *bool
	Futures                           *FuturesRow
}

// FuturesRow is one market.futures_metrics row as stored (numerics as text).
type FuturesRow struct {
	Symbol, ContractMultiplier               string
	MarkPrice, IndexPrice, FundingRate       *string
	NextFundingAt                            *time.Time
	OpenInterestUSDT, OpenInterestUSDT24hAgo *string
	MaxLeverage                              *int32
	TickSize, StepSize, MinNotional          *string
	SpreadBPS, Slippage10kBPS                *string
	DepthCovers10k                           *bool
	UpdatedAt                                time.Time
}

type SymbolSource interface {
	Symbols(context.Context) ([]Symbol, error)
}

type TickerSource interface {
	Tickers(context.Context, []string) (map[string]map[string]string, error)
}

type Market struct {
	Symbol               string  `json:"symbol"`
	BaseAsset            string  `json:"base_asset"`
	QuoteAsset           string  `json:"quote_asset"`
	CoinClass            string  `json:"coin_class"`
	Price                *string `json:"price"`
	Change24hPercent     *string `json:"change_24h_percent"`
	QuoteVolume24h       *string `json:"quote_volume_24h"`
	PriceTime            *string `json:"price_time"`
	ATRPercent           *string `json:"atr_percent"`
	ATR                  *string `json:"atr"`
	SuggestedStopPercent *string `json:"suggested_stop_percent"`

	ATRPercentile180d  *string  `json:"atr_percentile_180d"`
	SpotSpreadBPS      *string  `json:"spot_spread_bps"`
	SpotSlippage10kBPS *string  `json:"spot_slippage_10k_bps"`
	SpotDepthCovers10k *bool    `json:"spot_depth_covers_10k"`
	Futures            *Futures `json:"futures"`
}

// Futures is the USDT-M perpetual view of a spot pair. Prices are in spot
// units: contract prices are divided by the contract multiplier.
type Futures struct {
	Symbol                       string  `json:"symbol"`
	ContractMultiplier           string  `json:"contract_multiplier"`
	MarkPrice                    *string `json:"mark_price"`
	IndexPrice                   *string `json:"index_price"`
	FundingRatePercent           *string `json:"funding_rate_percent"`
	NextFundingAt                *string `json:"next_funding_at"`
	OpenInterestUSDT             *string `json:"open_interest_usdt"`
	OpenInterestChange24hPercent *string `json:"open_interest_change_24h_percent"`
	SpreadBPS                    *string `json:"spread_bps"`
	Slippage10kBPS               *string `json:"slippage_10k_bps"`
	DepthCovers10k               *bool   `json:"depth_covers_10k"`
	MaxLeverage                  *int32  `json:"max_leverage"`
	TickSize                     *string `json:"tick_size"`
	StepSize                     *string `json:"step_size"`
	MinNotional                  *string `json:"min_notional"`
	UpdatedAt                    string  `json:"updated_at"`
}

type Response struct {
	AsOf    string   `json:"as_of"`
	Markets []Market `json:"markets"`
}

func Handler(symbols SymbolSource, tickers TickerSource) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("Cache-Control", "no-store")
		ctx, cancel := context.WithTimeout(r.Context(), 4*time.Second)
		defer cancel()
		if symbols == nil {
			unavailable(w)
			return
		}
		rows, err := symbols.Symbols(ctx)
		if err != nil {
			unavailable(w)
			return
		}
		keys := make([]string, len(rows))
		for i, row := range rows {
			keys[i] = row.Symbol
		}
		var cached map[string]map[string]string
		if tickers != nil && len(keys) > 0 {
			// Redis is optional for a response: absent or failed hashes yield nulls.
			redisCtx, stop := context.WithTimeout(ctx, time.Second)
			cached, _ = tickers.Tickers(redisCtx, keys)
			stop()
		}
		result := Response{AsOf: time.Now().UTC().Format(time.RFC3339), Markets: make([]Market, 0, len(rows))}
		for _, row := range rows {
			result.Markets = append(result.Markets, present(row, cached[row.Symbol]))
		}
		_ = json.NewEncoder(w).Encode(result)
	}
}

func unavailable(w http.ResponseWriter) {
	w.WriteHeader(http.StatusServiceUnavailable)
	_ = json.NewEncoder(w).Encode(map[string]string{"error": "market data unavailable"})
}

func present(row Symbol, ticker map[string]string) Market {
	m := Market{
		Symbol: row.Symbol, BaseAsset: row.BaseAsset, QuoteAsset: row.QuoteAsset, CoinClass: row.CoinClass,
		ATR: normalisePointer(row.ATR), ATRPercent: normalisePointer(row.ATRPercent),
		Price: normalise(ticker["price"]), QuoteVolume24h: normalise(ticker["quote_volume"]),
		ATRPercentile180d: normalisePointer(row.ATRPercentile),
		SpotSpreadBPS:     normalisePointer(row.SpotSpreadBPS), SpotSlippage10kBPS: normalisePointer(row.SpotSlippage10kBPS),
		SpotDepthCovers10k: row.SpotDepthCovers10k,
		Futures:            presentFutures(row.Futures),
	}
	price, priceErr := decimal.NewFromString(ticker["price"])
	open, openErr := decimal.NewFromString(ticker["open"])
	if priceErr == nil && openErr == nil && open.IsPositive() {
		change := price.Sub(open).Mul(decimal.NewFromInt(100)).DivRound(open, 2).StringFixed(2)
		m.Change24hPercent = &change
	}
	if ms, err := strconv.ParseInt(ticker["event_time_ms"], 10, 64); err == nil && ms >= 0 {
		stamp := time.UnixMilli(ms).UTC()
		if stamp.Year() <= 9999 {
			value := stamp.Format(time.RFC3339Nano)
			m.PriceTime = &value
		}
	}
	if m.ATRPercent != nil && row.CoinClass != "stable" {
		atr, _ := decimal.NewFromString(*m.ATRPercent)
		stop := atr.Mul(decimal.RequireFromString(DefaultATRMultiplier)).StringFixed(2)
		m.SuggestedStopPercent = &stop
	}
	return m
}

func presentFutures(row *FuturesRow) *Futures {
	if row == nil {
		return nil
	}
	multiplier, err := decimal.NewFromString(row.ContractMultiplier)
	if err != nil || !multiplier.IsPositive() {
		multiplier = decimal.NewFromInt(1)
	}
	f := &Futures{
		Symbol: row.Symbol, ContractMultiplier: multiplier.String(),
		MarkPrice: spotUnits(row.MarkPrice, multiplier), IndexPrice: spotUnits(row.IndexPrice, multiplier),
		OpenInterestUSDT: normalisePointer(row.OpenInterestUSDT),
		SpreadBPS:        normalisePointer(row.SpreadBPS), Slippage10kBPS: normalisePointer(row.Slippage10kBPS),
		DepthCovers10k: row.DepthCovers10k, MaxLeverage: row.MaxLeverage,
		TickSize: normalisePointer(row.TickSize), StepSize: normalisePointer(row.StepSize), MinNotional: normalisePointer(row.MinNotional),
		UpdatedAt: row.UpdatedAt.UTC().Format(time.RFC3339),
	}
	if row.FundingRate != nil {
		if rate, err := decimal.NewFromString(*row.FundingRate); err == nil {
			value := rate.Mul(decimal.NewFromInt(100)).StringFixed(4)
			f.FundingRatePercent = &value
		}
	}
	if row.NextFundingAt != nil {
		value := row.NextFundingAt.UTC().Format(time.RFC3339)
		f.NextFundingAt = &value
	}
	if row.OpenInterestUSDT != nil && row.OpenInterestUSDT24hAgo != nil {
		now, nowErr := decimal.NewFromString(*row.OpenInterestUSDT)
		ago, agoErr := decimal.NewFromString(*row.OpenInterestUSDT24hAgo)
		if nowErr == nil && agoErr == nil && ago.IsPositive() {
			value := now.Sub(ago).Mul(decimal.NewFromInt(100)).DivRound(ago, 2).StringFixed(2)
			f.OpenInterestChange24hPercent = &value
		}
	}
	return f
}

// spotUnits converts a contract price (1000PEPE) to spot units (PEPE).
func spotUnits(value *string, multiplier decimal.Decimal) *string {
	if value == nil {
		return nil
	}
	price, err := decimal.NewFromString(*value)
	if err != nil {
		return nil
	}
	s := price.DivRound(multiplier, 18).String()
	return &s
}

func normalisePointer(value *string) *string {
	if value == nil {
		return nil
	}
	return normalise(*value)
}

func normalise(value string) *string {
	n, err := decimal.NewFromString(value)
	if err != nil {
		return nil
	}
	s := n.String()
	return &s
}
