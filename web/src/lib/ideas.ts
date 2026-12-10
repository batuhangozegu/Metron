import type { CheckResponse } from "./trading";
import type { Locale } from "./messages";

/** GET /v1/ideas and /v1/ideas/scorecard payloads: protobuf JSON, snake_case, decimals as strings. */
export type IdeaMarket = "spot" | "futures";

export type { IdeaReason } from "@/lib/idea-contract";
import type { IdeaReason } from "@/lib/idea-contract";

export interface LeverageSelection {
  recommended: number;
  l_min: number;
  l_safe: number;
  l_liquidation: number;
  l_class: number;
  slot_exceeded: boolean;
  note_en: string;
  note_tr: string;
}

export interface Idea {
  id: string;
  symbol: string;
  market: IdeaMarket;
  side: "long" | "short";
  strategy_id: string;
  raw_score: number;
  confidence_tier: "unverified" | "calibrated";
  regime: string;
  setup: "pullback" | "squeeze" | "none";
  coin_class: "core" | "large" | "small" | "stable";
  reference_entry: string;
  atr: string;
  stop_price: string;
  target_price: string;
  max_safe_leverage: number;
  reasons: IdeaReason[];
  published_at: string;
  expires_at: string;
  last_seen_at: string;
  last_raw_score: number;
  preview_entry: string;
  actionable: boolean;
  leverage: LeverageSelection | null;
  check: CheckResponse | null;
  calibrated_win_prob_low: string;
}

export interface MarketBackdrop {
  spot_longs_halted: boolean;
  btc_atr_percentile: string;
  btc_close: string;
  btc_ema50: string;
  btc_ema50_falling: boolean;
  message_en: string;
  message_tr: string;
}

export interface RunSummary {
  evaluated: number;
  published: number;
  refreshed: number;
  below_threshold: number;
  suppressed_by_regime: number;
  vetoed: Record<string, number>;
}

export interface ListIdeasResponse {
  ideas: Idea[];
  backdrop: MarketBackdrop | null;
  last_run_at: string;
  last_run: RunSummary | null;
}

export interface OutcomeStats {
  resolved: number; hit_target: number; hit_stop: number; expired: number; wins: number;
  hit_rate: string; wilson_low: string; expectancy_r: string; profit_factor: string;
  max_drawdown_r: string; avg_mfe_r: string; avg_mae_r: string; total_r: string;
}
export interface ScoreTierStats { tier: string; confidence_tier: "unverified" | "calibrated"; stats: OutcomeStats | null }
export type ScorecardWindow = "30d" | "90d" | "all";
export interface StrategyScorecard {
  strategy_id: string; market: IdeaMarket; window: ScorecardWindow;
  overall: OutcomeStats | null; tiers: ScoreTierStats[]; by_class: Record<string, OutcomeStats>; active: number;
}
export interface BacktestModelResult {
  strategy_id: string; market: IdeaMarket; out_of_sample: OutcomeStats | null;
  status: "validated" | "experimental_unproven"; failed_criteria: string[]; tiers: ScoreTierStats[];
  folds: unknown[];
}
export interface BacktestRun {
  id: number | string; started_at: string; finished_at: string; trigger: string; symbols: string[]; models: BacktestModelResult[];
}
export interface ScorecardResponse { live: StrategyScorecard[]; latest_backtest: BacktestRun | null }

export const factorIds = ["mtf_trend", "entry_timing", "regime_efficiency", "volume_positioning"] as const;
export type FactorId = (typeof factorIds)[number];

export function isFactorId(id: string): id is FactorId { return (factorIds as readonly string[]).includes(id); }

/** Known factors keep their documented order; unknown ids sort last. */
export function orderedReasons(reasons: IdeaReason[]): IdeaReason[] {
  const rank = (id: string) => { const i = (factorIds as readonly string[]).indexOf(id); return i < 0 ? factorIds.length : i; };
  return [...reasons].sort((a, b) => rank(a.factor_id) - rank(b.factor_id));
}

/** Bar geometry, 0-100, safe for zero or invalid maxima. */
export function factorPercent(score: number, max: number): number {
  if (!(max > 0) || !(score > 0)) return 0;
  return Math.min(100, Math.round((score / max) * 100));
}

export function reasonMessage(reason: IdeaReason, locale: "en" | "tr"): string {
  return (locale === "tr" ? reason.message_tr || reason.message_en : reason.message_en || reason.message_tr) || "";
}

/** Rates arrive as fractions ("0.61"); returns percentage points as a decimal string, or null when empty or invalid. */
export function fractionToPercent(value: string, decimals = 1): string | null {
  if (value === "" || value == null) return null;
  const n = Number(value);
  if (!Number.isFinite(n)) return null;
  return (n * 100).toFixed(decimals);
}

/** Calibrated ideas expose the Wilson lower bound; unverified ideas never show a probability. */
export function confidenceLabel(idea: Pick<Idea, "confidence_tier" | "calibrated_win_prob_low">): { tier: "calibrated" | "unverified"; percent: string | null } {
  if (idea.confidence_tier === "calibrated") {
    const percent = fractionToPercent(idea.calibrated_win_prob_low);
    if (percent !== null) return { tier: "calibrated", percent };
  }
  return { tier: "unverified", percent: null };
}

/** Remaining time until expiry, floored to whole minutes. */
export function expiryRemaining(expiresAt: string, now: number): { expired: boolean; hours: number; minutes: number } {
  const ms = Date.parse(expiresAt) - now;
  if (!Number.isFinite(ms) || ms <= 0) return { expired: true, hours: 0, minutes: 0 };
  const total = Math.floor(ms / 60_000);
  return { expired: false, hours: Math.floor(total / 60), minutes: total % 60 };
}

/** Reward over risk from reference prices; null when geometry is degenerate. */
export function rewardRisk(entry: string, stop: string, target: string): string | null {
  const e = Number(entry), s = Number(stop), t = Number(target);
  const risk = Math.abs(e - s);
  if (![e, s, t].every(Number.isFinite) || !(risk > 0)) return null;
  return (Math.abs(t - e) / risk).toFixed(2);
}

/** Ideas query: an account context wins over the market filter. */
export function ideasPath(market: IdeaMarket, accountId?: string): string {
  return accountId ? `/ideas?account_id=${encodeURIComponent(accountId)}` : `/ideas?market=${market}`;
}

export function checkLink(ideaId: string, accountId?: string): string {
  return `/check?idea=${encodeURIComponent(ideaId)}${accountId ? `&account=${encodeURIComponent(accountId)}` : ""}`;
}

export function formatUtc(value: string, locale: Locale): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return `${new Intl.DateTimeFormat(locale === "tr" ? "tr-TR" : "en-GB", { dateStyle: "short", timeStyle: "short", timeZone: "UTC" }).format(date)} UTC`;
}

/** Whether any live window or backtest has data at all. */
export function scorecardHasData(data: ScorecardResponse): boolean {
  return data.latest_backtest !== null || data.live.some(row => (row.overall?.resolved ?? 0) > 0 || row.active > 0);
}
