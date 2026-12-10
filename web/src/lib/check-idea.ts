import type { TradingAccount } from "@/lib/auth";
import type { IdeaDetail } from "@/lib/idea-contract";

export type IdeaAttachment = "attached" | "inactive" | "expired" | "market_mismatch" | "detached";

export interface IdeaFormState { market: "spot" | "futures"; symbol: string; side: "long" | "short" }

const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export function validIdeaId(value: string | null): value is string { return value !== null && uuid.test(value); }

/** The requested account when it fits the idea's market, otherwise the first tradable account of that market. */
export function ideaAccount(accounts: TradingAccount[], idea: Pick<IdeaDetail, "market">, requestedId: string | null): TradingAccount | undefined {
  const requested = requestedId ? accounts.find(account => account.id === requestedId && (account.market ?? "spot") === idea.market) : undefined;
  return requested ?? accounts.find(account => (account.market ?? "spot") === idea.market);
}

/** Futures leverage cap shown for an idea; the default stays 1 because the recommended value is usually lower. */
export function ideaLeverageCap(idea: Pick<IdeaDetail, "max_safe_leverage">): number {
  return Math.max(1, Math.min(Math.trunc(idea.max_safe_leverage) || 1, 125));
}

export function ideaPrefill(idea: IdeaDetail) {
  return { symbol: idea.symbol, side: idea.side, stop: idea.stop_price, leverage: "1", leverageCap: idea.market === "futures" ? ideaLeverageCap(idea) : 1 };
}

export function ideaUsable(idea: Pick<IdeaDetail, "status" | "expires_at">, now: number): "active" | "inactive" | "expired" {
  if (idea.status !== "active") return idea.status === "expired" ? "expired" : "inactive";
  return Date.parse(idea.expires_at) <= now ? "expired" : "active";
}

/**
 * Whether the order would carry idea_id. Changing the pair, side or account market
 * away from the idea detaches it, because the API answers idea_mismatch otherwise.
 */
export function ideaAttachment(idea: IdeaDetail | null, form: IdeaFormState | null, now: number): IdeaAttachment | null {
  if (!idea) return null;
  const usable = ideaUsable(idea, now);
  if (usable !== "active") return usable;
  if (!form || form.market !== idea.market) return "market_mismatch";
  return form.symbol === idea.symbol && form.side === idea.side ? "attached" : "detached";
}

export function utcMinute(iso: string): string { return iso.slice(0, 16).replace("T", " "); }
