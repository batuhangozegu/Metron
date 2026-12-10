import Link from "next/link";
import { Card, ClassTag } from "@/components/metron";
import { formatPercent, formatPrice } from "@/lib/format";
import { checkLink, confidenceLabel, expiryRemaining, factorPercent, isFactorId, orderedReasons, reasonMessage, rewardRisk, type Idea } from "@/lib/ideas";
import { getMessages, type Locale } from "@/lib/messages";
import { cn } from "@/lib/utils";

const verdictTone = { pass: "text-safe border-safe", caution: "text-caution border-caution", fail: "text-limit border-limit" } as const;

export function IdeaCard({ idea, accountId, now, locale }: { idea: Idea; accountId?: string; now: number; locale: Locale }) {
  const t = getMessages("ideas", locale);
  const confidence = confidenceLabel(idea);
  const expiry = expiryRemaining(idea.expires_at, now);
  const rr = idea.check?.target_risk_reward || rewardRisk(idea.reference_entry, idea.stop_price, idea.target_price);
  const sized = idea.leverage !== null || idea.check !== null;
  const entry = sized && idea.preview_entry ? idea.preview_entry : idea.reference_entry;
  const titleId = `idea-${idea.id}`;
  return <Card aria-labelledby={titleId} className={cn("flex h-full flex-col", sized && !idea.actionable && "opacity-90")}>
    <div className="flex flex-wrap items-start justify-between gap-3 px-5 pt-5">
      <div className="flex min-w-0 flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <h3 id={titleId} className="text-heading">{idea.symbol}</h3>
          <span className={cn("rounded-tag border px-2 py-0.5 text-xs font-medium", idea.side === "long" ? "border-safe text-safe" : "border-limit text-limit")}>{t(`side.${idea.side}`)}</span>
          <ClassTag coinClass={idea.coin_class} locale={locale} />
        </div>
        <p className="text-small text-muted">{t(`setup.${idea.setup}`)} · {t("regime")}: {idea.regime}</p>
      </div>
      <div className="text-right">
        <div className="num text-figure-medium" aria-label={`${t("score")} ${idea.raw_score}/100`}>{t("score.value", { score: idea.raw_score })}</div>
        <span title={t(confidence.tier === "calibrated" ? "tier.calibrated.note" : "tier.unverified.note")}
          className={cn("mt-1 inline-flex rounded-tag border px-2 py-0.5 text-xs", confidence.tier === "calibrated" ? "border-safe text-safe" : "border-line text-muted")}>
          {confidence.tier === "calibrated" ? t("tier.calibrated", { percent: formatPercent(confidence.percent!, 1, locale) }) : t("tier.unverified")}
        </span>
      </div>
    </div>

    <div className="flex flex-wrap gap-2 px-5 pt-3 text-xs">
      {sized && !idea.actionable && <span role="status" className="rounded-tag border border-caution px-2 py-0.5 font-medium text-caution" title={t("notActionable.note")}>{t("notActionable")}</span>}
      <span className={cn("num rounded-tag border px-2 py-0.5", expiry.expired ? "border-limit text-limit" : "border-line text-muted")}>
        {expiry.expired ? t("expired") : <time dateTime={idea.expires_at}>{t("expires", { hours: expiry.hours, minutes: expiry.minutes })}</time>}
      </span>
    </div>
    {sized && !idea.actionable && <p className="px-5 pt-2 text-small text-caution">{t("notActionable.note")}</p>}

    <dl className="num grid grid-cols-2 gap-x-6 gap-y-3 px-5 py-4 text-sm sm:grid-cols-3">
      <Item label={t(sized ? "entry.preview" : "entry")} value={formatPrice(entry, undefined, locale)} />
      <Item label={t("stop")} value={formatPrice(idea.stop_price, undefined, locale)} />
      <Item label={t("target")} value={formatPrice(idea.target_price, undefined, locale)} />
      <Item label={t("rr")} value={rr ? formatPrice(rr, 2, locale) : "—"} />
      {idea.market === "futures" && <Item label={t("maxLeverage")} value={t("leverage.value", { value: idea.max_safe_leverage })} />}
      {idea.leverage && <Item label={t("recommendedLeverage")} value={t("leverage.value", { value: idea.leverage.recommended })} />}
    </dl>
    {idea.leverage?.slot_exceeded && <p role="note" className="px-5 pb-3 text-small text-caution">{t("leverage.slotExceeded")}</p>}

    {idea.check && <div className="mx-5 mb-4 flex flex-wrap items-center gap-3 text-sm">
      <span className="text-muted">{t("verdict.label")}</span>
      <span className={cn("rounded-tag border px-2 py-0.5 text-xs font-medium", verdictTone[idea.check.verdict] ?? "border-line")}>{t(`verdict.${idea.check.verdict}`)}</span>
      <span className="num text-small text-muted">{t("verdict.counts", { passed: idea.check.passed, cautions: idea.check.cautions, failed: idea.check.failed })}</span>
    </div>}

    <section aria-label={t("factors")} className="border-t border-line px-5 py-4">
      <h4 className="micro-label mb-3 text-small text-subtle">{t("factors")}</h4>
      <ul className="flex flex-col gap-3">
        {orderedReasons(idea.reasons).map(reason => {
          const name = isFactorId(reason.factor_id) ? t(`factor.${reason.factor_id}`) : reason.factor_id;
          const percent = factorPercent(reason.score, reason.max_score);
          return <li key={reason.factor_id}>
            <div className="flex items-baseline justify-between gap-3 text-sm"><span>{name}</span><span className="num text-muted">{t("factor.points", { score: reason.score, max: reason.max_score })}</span></div>
            <div role="meter" aria-label={name} aria-valuemin={0} aria-valuemax={reason.max_score} aria-valuenow={reason.score} className="mt-1 h-1.5 w-full bg-raised"><div className="h-full bg-safe" style={{ width: `${percent}%` }} /></div>
            <p className="mt-1 text-small text-subtle">{reasonMessage(reason, locale)}</p>
          </li>;
        })}
      </ul>
    </section>

    <div className="mt-auto border-t border-line px-5 py-4">
      <Link href={checkLink(idea.id, accountId)} className="inline-flex min-h-control items-center rounded-control border border-line px-4 text-sm font-medium hover:bg-raised">{t("openCheck")}</Link>
    </div>
  </Card>;
}

function Item({ label, value }: { label: string; value: string }) {
  return <div className="flex min-w-0 flex-col gap-0.5"><dt className="text-small text-subtle">{label}</dt><dd>{value}</dd></div>;
}
