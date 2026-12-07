import type { CoinClass } from "@/components/metron/class-tag";
import { compareDecimals, decimalProduct, formatAmount } from "@/lib/format";
import type { Locale } from "@/lib/messages";

export interface Market {
  symbol: string;
  base_asset: string;
  quote_asset: string;
  coin_class: CoinClass;
  price: string | null;
  change_24h_percent: string | null;
  quote_volume_24h: string | null;
  price_time: string | null;
  atr_percent: string | null;
  atr: string | null;
  suggested_stop_percent: string | null;
  atr_percentile_180d: string | null;
  spot_spread_bps: string | null;
  spot_slippage_10k_bps: string | null;
  spot_depth_covers_10k: boolean | null;
  futures: MarketFutures | null;
}

export interface MarketFutures {
  symbol: string;
  contract_multiplier: string | null;
  mark_price: string | null;
  index_price: string | null;
  funding_rate_percent: string | null;
  next_funding_at: string | null;
  open_interest_usdt: string | null;
  open_interest_change_24h_percent: string | null;
  spread_bps: string | null;
  slippage_10k_bps: string | null;
  depth_covers_10k: boolean | null;
  max_leverage: number | null;
  tick_size: string | null;
  step_size: string | null;
  min_notional: string | null;
  updated_at: string | null;
}

const decimalPattern = /^-?\d+(?:\.\d+)?$/;
const decimalOrNull = (value: unknown): string | null => typeof value === "string" && decimalPattern.test(value) ? value : null;
const textOrNull = (value: unknown): string | null => typeof value === "string" ? value : null;
const boolOrNull = (value: unknown): boolean | null => typeof value === "boolean" ? value : null;

function normalizeFutures(value: unknown): MarketFutures | null {
  if (typeof value !== "object" || value === null) return null;
  const f = value as Record<string, unknown>;
  if (typeof f.symbol !== "string") return null;
  return {
    symbol: f.symbol,
    contract_multiplier: decimalOrNull(f.contract_multiplier),
    mark_price: decimalOrNull(f.mark_price),
    index_price: decimalOrNull(f.index_price),
    funding_rate_percent: decimalOrNull(f.funding_rate_percent),
    next_funding_at: textOrNull(f.next_funding_at),
    open_interest_usdt: decimalOrNull(f.open_interest_usdt),
    open_interest_change_24h_percent: decimalOrNull(f.open_interest_change_24h_percent),
    spread_bps: decimalOrNull(f.spread_bps),
    slippage_10k_bps: decimalOrNull(f.slippage_10k_bps),
    depth_covers_10k: boolOrNull(f.depth_covers_10k),
    max_leverage: typeof f.max_leverage === "number" && Number.isFinite(f.max_leverage) ? f.max_leverage : null,
    tick_size: decimalOrNull(f.tick_size),
    step_size: decimalOrNull(f.step_size),
    min_notional: decimalOrNull(f.min_notional),
    updated_at: textOrNull(f.updated_at),
  };
}

/** Older API responses lack the intelligence keys; missing or malformed values become null. */
export function normalizeMarket(row: unknown): Market {
  const base = row as Market;
  const extra = row as Record<string, unknown>;
  return {
    ...base,
    atr_percentile_180d: decimalOrNull(extra.atr_percentile_180d),
    spot_spread_bps: decimalOrNull(extra.spot_spread_bps),
    spot_slippage_10k_bps: decimalOrNull(extra.spot_slippage_10k_bps),
    spot_depth_covers_10k: boolOrNull(extra.spot_depth_covers_10k),
    futures: normalizeFutures(extra.futures),
  };
}

function isMarket(value: unknown): value is Market {
  if (typeof value !== "object" || value === null) return false;
  const row = value as Record<string, unknown>;
  return ["symbol", "base_asset", "quote_asset"].every((key) => typeof row[key] === "string")
    && ["core", "large", "small", "stable"].includes(String(row.coin_class))
    && ["price", "change_24h_percent", "quote_volume_24h", "atr_percent", "atr", "suggested_stop_percent"]
      .every((key) => row[key] === null || (typeof row[key] === "string" && /^-?\d+(?:\.\d+)?$/.test(row[key])))
    && (row.price_time === null || typeof row.price_time === "string");
}

export async function fetchMarkets(): Promise<Market[] | null> {
  try {
    const base = (process.env.METRON_API_URL || "http://127.0.0.1:8080").replace(/\/$/, "");
    const response = await fetch(`${base}/v1/markets`, {
      cache: "no-store",
      signal: AbortSignal.timeout(3_000),
    });
    if (!response.ok) return null;
    const data: unknown = await response.json();
    if (typeof data !== "object" || data === null || !("markets" in data)
      || !Array.isArray(data.markets) || !data.markets.every(isMarket)) return null;
    return data.markets.map(normalizeMarket);
  } catch {
    return null;
  }
}

/** Compact decimal strings exactly; money never passes through a JS Number. */
export function formatVolume(value: string, locale: Locale = "en"): string {
  if (compareDecimals(value, "1000000000") >= 0) return `${formatAmount(decimalProduct(value, "0.000000001"), 1, locale).replace(/[.,]0$/, "")}B`;
  if (compareDecimals(value, "1000000") >= 0) return `${formatAmount(decimalProduct(value, "0.000001"), 0, locale)}M`;
  if (compareDecimals(value, "1000") >= 0) return `${formatAmount(decimalProduct(value, "0.001"), 1, locale).replace(/[.,]0$/, "")}K`;
  return formatAmount(value, 0, locale);
}
