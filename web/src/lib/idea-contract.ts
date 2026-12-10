/** Phase 4 wire shapes shared by /ideas and /check (docs/INTELLIGENCE.md 10.1). */

export interface IdeaReason {
  factor_id: "mtf_trend" | "entry_timing" | "regime_efficiency" | "volume_positioning" | string;
  score: number;
  max_score: number;
  metrics: Record<string, string>;
  message_en: string;
  message_tr: string;
}

export type IdeaStatus = "active" | "hit_target" | "hit_stop" | "expired" | "invalidated";

/** GET /v1/ideas/{id} → { idea: IdeaDetail }. Decimals are strings. */
export interface IdeaDetail {
  id: string;
  symbol: string;
  market: "spot" | "futures";
  side: "long" | "short";
  strategy_id: string;
  raw_score: number;
  calibrated_win_prob_low: string | null;
  regime: string;
  setup: string;
  coin_class: "core" | "large" | "small" | "stable";
  reference_entry: string;
  atr: string;
  stop_price: string;
  target_price: string;
  max_safe_leverage: number;
  reasons: IdeaReason[];
  status: IdeaStatus;
  published_at: string;
  expires_at: string;
  resolved_at: string | null;
  exit_price: string | null;
  net_r: string | null;
}

/** GET /v1/accounts/{id}/idea-graduation and POST …/idea-graduation/unlock. */
export interface GraduationStatus {
  account_id: string;
  account_type: "paper" | "live";
  market: "spot" | "futures";
  required: { trades: number; days: number; min_hold_minutes: number; min_abs_r: string };
  qualifying_trades: number;
  distinct_days: number;
  criteria_met: boolean;
  brakes_clear: boolean;
  unlocked_at: string | null;
  eligible: boolean;
}

export const ideaErrorCodes = ["idea_not_found", "idea_mismatch", "idea_expired", "paper_graduation_required", "live_account_required"] as const;
