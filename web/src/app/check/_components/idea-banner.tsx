import Link from "next/link";
import { Button } from "@/components/ui/button";
import { formatTradePrice } from "@/lib/format";
import type { IdeaAttachment } from "@/lib/check-idea";
import { utcMinute } from "@/lib/check-idea";
import type { IdeaDetail } from "@/lib/idea-contract";
import { getMessages, type Locale } from "@/lib/messages";

export function IdeaBanner({ idea, attachment, locale, noAccount, accountMarket, onClear }: {
  idea: IdeaDetail; attachment: IdeaAttachment | null; locale: Locale; noAccount: boolean; accountMarket?: "spot" | "futures"; onClear: () => void;
}) {
  const t = getMessages("check", locale);
  const accounts = getMessages("accounts", locale);
  const marketName = (market: "spot" | "futures") => accounts(market === "futures" ? "market.futures" : "market.spot");
  const status = t(`idea.status.${idea.status}` as const);
  const note = noAccount ? null
    : attachment === "attached" ? t("idea.attached")
    : attachment === "detached" ? t("idea.detached")
    : attachment === "expired" ? t("idea.expiredNote")
    : attachment === "inactive" ? t("idea.inactive", { status })
    : accountMarket ? t("idea.marketMismatch", { market: marketName(accountMarket), idea: marketName(idea.market) }) : null;
  return <section aria-label={t("idea.title")} className="flex flex-col gap-3 rounded-card border border-line bg-surface p-card">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h2 className="text-heading">{t("idea.title")}</h2>
      <span className={`border px-2 py-1 text-xs font-semibold ${idea.status === "active" ? "border-safe text-safe" : "border-caution text-caution"}`}>{status}</span>
    </div>
    <p className="num text-sm">{idea.symbol} · {t(idea.side)} · {marketName(idea.market)}</p>
    <ul className="flex flex-wrap gap-x-4 gap-y-1 text-small text-muted">
      <li>{t("idea.score", { score: idea.raw_score })}</li>
      <li>{t("idea.strategy", { strategy: idea.strategy_id })}</li>
      <li className="num">{t("idea.stop", { price: formatTradePrice(idea.stop_price, locale) })}</li>
      <li className="num">{t("idea.target", { price: formatTradePrice(idea.target_price, locale) })}</li>
      <li className="num">{t("idea.expires", { time: utcMinute(idea.expires_at) })}</li>
    </ul>
    {noAccount && <p role="status" className="text-small text-caution">{t("idea.noAccount", { market: marketName(idea.market) })} <Link href="/accounts" className="inline-flex min-h-control items-center underline">{t("idea.accountsLink")}</Link></p>}
    {note && <p role="status" className={`text-small ${attachment === "attached" ? "text-safe" : "text-caution"}`}>{note}</p>}
    <div className="flex flex-wrap items-center gap-3">
      <Link href="/ideas" className="inline-flex min-h-control items-center underline">{t("idea.back")}</Link>
      <Button type="button" variant="outline" onClick={onClear}>{t("idea.clear")}</Button>
    </div>
  </section>;
}
