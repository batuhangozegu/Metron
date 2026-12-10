"use client";

import { useCallback, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { ApiError, apiRequest } from "@/lib/auth";
import type { GraduationStatus } from "@/lib/idea-contract";
import { getMessages, type Locale } from "@/lib/messages";
import { tradingError } from "@/lib/trading";

/** Progress toward unlocking idea execution on a live account (docs/INTELLIGENCE.md 10.1). */
export function IdeaGraduation({ accountId, locale, seed }: { accountId: string; locale: Locale; seed: GraduationStatus | null }) {
  const t = getMessages("check", locale);
  const accounts = getMessages("accounts", locale);
  const [status, setStatus] = useState<GraduationStatus | null>(seed?.account_id === accountId ? seed : null);
  const [error, setError] = useState<unknown>(null);
  const [acknowledged, setAcknowledged] = useState(false);
  const [busy, setBusy] = useState(false);

  const load = useCallback((signal?: AbortSignal) => {
    return apiRequest<GraduationStatus>(`/accounts/${encodeURIComponent(accountId)}/idea-graduation`, undefined, signal).then(result => {
      if (!signal?.aborted) setStatus(result);
    }, error => {
      if (!signal?.aborted) setError(error);
    });
  }, [accountId]);
  useEffect(() => {
    const controller = new AbortController();
    void load(controller.signal);
    return () => controller.abort();
  }, [load]);

  async function unlock() {
    if (busy || !acknowledged) return;
    setBusy(true);
    setError(null);
    try {
      setStatus(await apiRequest<GraduationStatus>(`/accounts/${encodeURIComponent(accountId)}/idea-graduation/unlock`, {}));
    } catch (error) {
      const graduation = error instanceof ApiError && error.data && typeof error.data === "object" ? (error.data as { graduation?: GraduationStatus }).graduation : undefined;
      if (graduation) setStatus(graduation);
      setError(error);
    } finally { setBusy(false); }
  }

  const heading = <h2 className="text-heading">{t("grad.title")}</h2>;
  if (!status) {
    return <section aria-label={t("grad.title")} className="rounded-card border border-line bg-surface p-card">{heading}
      {error !== null
        ? <div className="mt-3 flex flex-col items-start gap-3"><p role="alert" className="text-limit">{tradingError(error, locale)}</p><Button onClick={() => { setError(null); void load(); }}>{t("grad.retry")}</Button></div>
        : <p role="status" className="mt-3 text-muted">{t("grad.loading")}</p>}
    </section>;
  }
  const unlocked = status.unlocked_at !== null;
  const ready = status.criteria_met && status.brakes_clear && !unlocked;
  const rows = [
    [t("grad.trades"), t("grad.progress", { value: status.qualifying_trades, required: status.required.trades }), status.qualifying_trades >= status.required.trades],
    [t("grad.days"), t("grad.progress", { value: status.distinct_days, required: status.required.days }), status.distinct_days >= status.required.days],
    [t("grad.brakes"), t(status.brakes_clear ? "grad.brakesClear" : "grad.brakesActive"), status.brakes_clear],
  ] as const;
  return <section aria-label={t("grad.title")} className="flex flex-col gap-4 rounded-card border border-line bg-surface p-card">
    {heading}
    <dl className="grid grid-cols-[repeat(auto-fit,minmax(150px,1fr))] gap-3 text-sm">
      {rows.map(([label, value, done]) => <div key={label} className={`border p-3 ${done ? "border-safe" : "border-line"}`}><dt className="text-muted">{label}</dt><dd className="num mt-1 font-semibold">{value}</dd></div>)}
    </dl>
    <p role="status" className={`text-small ${unlocked ? "text-safe" : "text-caution"}`}>
      {status.account_type === "paper" ? t("grad.paper")
        : unlocked ? t("grad.unlocked", { time: status.unlocked_at!.slice(0, 16).replace("T", " ") })
        : !status.criteria_met ? `${t("grad.locked")} ${t("grad.notEnough")}`
        : !status.brakes_clear ? t("grad.brakesBlock") : t("grad.locked")}
    </p>
    <details className="text-small text-muted">
      <summary className="min-h-control cursor-pointer py-2">{t("grad.rulesTitle")}</summary>
      <p className="mt-1">{t("grad.rules", { market: accounts(status.market === "futures" ? "market.futures" : "market.spot"), trades: status.required.trades, days: status.required.days, minutes: status.required.min_hold_minutes, r: status.required.min_abs_r })}</p>
    </details>
    {ready && <div className="flex flex-col items-start gap-3">
      <label className="flex items-start gap-3 text-small"><input type="checkbox" className="mt-1 size-5" checked={acknowledged} onChange={event => setAcknowledged(event.target.checked)} /><span>{t("grad.ack")}</span></label>
      <Button disabled={!acknowledged || busy} onClick={() => void unlock()}>{t(busy ? "grad.unlocking" : "grad.unlock")}</Button>
    </div>}
    {error !== null && <p role="alert" className="text-limit">{tradingError(error, locale)}</p>}
  </section>;
}
