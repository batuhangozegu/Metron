package market

import (
	"context"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/redis/go-redis/v9"
)

type Postgres struct{ Pool *pgxpool.Pool }

func (p Postgres) Symbols(ctx context.Context) ([]Symbol, error) {
	rows, err := p.Pool.Query(ctx, `SELECT s.symbol, s.base_asset, s.quote_asset, s.coin_class,
		s.atr_1d::text, s.atr_1d_percent::text, s.atr_1d_percentile::text,
		s.spot_spread_bps::text, s.spot_slippage_10k_bps::text, s.spot_depth_covers_10k,
		f.symbol IS NOT NULL, f.futures_symbol, f.contract_multiplier::text,
		f.mark_price::text, f.index_price::text, f.funding_rate::text, f.next_funding_at,
		f.open_interest_usdt::text, f.open_interest_usdt_24h_ago::text, f.max_leverage,
		f.tick_size::text, f.step_size::text, f.min_notional::text,
		f.spread_bps::text, f.slippage_10k_bps::text, f.depth_covers_10k, f.updated_at
		FROM market.symbols s LEFT JOIN market.futures_metrics f ON f.symbol = s.symbol
		ORDER BY s.avg_daily_quote_volume DESC NULLS LAST, s.symbol`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var result []Symbol
	for rows.Next() {
		var row Symbol
		var has bool
		var futuresSymbol, multiplier *string
		var updated *time.Time
		f := FuturesRow{}
		if err := rows.Scan(&row.Symbol, &row.BaseAsset, &row.QuoteAsset, &row.CoinClass, &row.ATR, &row.ATRPercent,
			&row.ATRPercentile, &row.SpotSpreadBPS, &row.SpotSlippage10kBPS, &row.SpotDepthCovers10k,
			&has, &futuresSymbol, &multiplier, &f.MarkPrice, &f.IndexPrice, &f.FundingRate, &f.NextFundingAt,
			&f.OpenInterestUSDT, &f.OpenInterestUSDT24hAgo, &f.MaxLeverage, &f.TickSize, &f.StepSize, &f.MinNotional,
			&f.SpreadBPS, &f.Slippage10kBPS, &f.DepthCovers10k, &updated); err != nil {
			return nil, err
		}
		if has && futuresSymbol != nil && multiplier != nil && updated != nil {
			f.Symbol, f.ContractMultiplier, f.UpdatedAt = *futuresSymbol, *multiplier, *updated
			row.Futures = &f
		}
		result = append(result, row)
	}
	return result, rows.Err()
}

type Redis struct{ Client *redis.Client }

func (r Redis) Tickers(ctx context.Context, symbols []string) (map[string]map[string]string, error) {
	commands := make(map[string]*redis.MapStringStringCmd, len(symbols))
	_, err := r.Client.Pipelined(ctx, func(pipe redis.Pipeliner) error {
		for _, symbol := range symbols {
			commands[symbol] = pipe.HGetAll(ctx, "market:ticker:"+symbol)
		}
		return nil
	})
	result := make(map[string]map[string]string, len(commands))
	for symbol, command := range commands {
		if values, cmdErr := command.Result(); cmdErr == nil {
			result[symbol] = values
		}
	}
	return result, err
}
