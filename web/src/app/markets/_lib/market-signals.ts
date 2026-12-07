import { compareDecimals, formatPercent } from "@/lib/format";
import type { Locale } from "@/lib/messages";

export type VolatilityState = "compression" | "normal" | "extreme";

/** Percentile below 15 means compressed volatility; above 88 means extreme. */
export function volatilityState(percentile: string): VolatilityState {
  if (compareDecimals(percentile, "15") < 0) return "compression";
  if (compareDecimals(percentile, "88") > 0) return "extreme";
  return "normal";
}

export function volatilityTone(state: VolatilityState): string {
  return state === "compression" ? "text-caution" : state === "extreme" ? "text-limit" : "text-muted";
}

/** Signed percent with an explicit plus sign; zero stays unsigned. */
export function formatSignedPercent(value: string, decimals: number, locale: Locale = "en"): string {
  const body = formatPercent(value, decimals, locale);
  return body.startsWith("−") || compareDecimals(value, "0") <= 0 ? body : `+${body}`;
}

/** Funding is cautious when its absolute rate per 8 hours exceeds 0.05%. */
export function fundingIsExtreme(rate: string): boolean {
  return compareDecimals(rate.replace(/^-/, ""), "0.05") > 0;
}
