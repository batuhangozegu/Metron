package risk

import (
	"encoding/json"

	enginev1 "github.com/batuhangozegu/metron/api/internal/gen/metron/engine/v1"
)

// EngineProfile converts a resolved profile to the engine message exactly as
// Service.Evaluate does.
func (p Profile) EngineProfile() *enginev1.RiskProfile {
	return &enginev1.RiskProfile{RiskPerTradePercent: p.RiskPerTradePercent, TargetRiskReward: p.TargetRiskReward,
		TotalOpenRiskLimitPercent: p.TotalOpenRiskLimitPercent, MaxOpenPositions: p.MaxOpenPositions, MaxLosingTradesToday: p.MaxLosingTradesToday,
		DailyLossLimitPercent: p.DailyLossLimitPercent, MaxStoppedTradesThisWeek: p.MaxStoppedTradesThisWeek, WeeklyLossLimitPercent: p.WeeklyLossLimitPercent}
}

// CheckJSON encodes a check result in the shape POST /v1/risk/check returns.
func CheckJSON(result *enginev1.CheckResponse, source string) (map[string]json.RawMessage, error) {
	return checkResponse(result, source)
}
