"use client";

import { useEffect, useState } from "react";
import { Card, CardHeader } from "@/components/metron";
import { Button } from "@/components/ui/button";
import { apiRequest } from "@/lib/auth";
import { formatAmount, formatPercent } from "@/lib/format";
import { formatUtc, fractionToPercent, scorecardHasData, type IdeaMarket, type OutcomeStats, type ScoreTierStats, type ScorecardResponse, type ScorecardWindow } from "@/lib/ideas";
import { getMessages, type Locale } from "@/lib/messages";
import { tradingError } from "@/lib/trading";
import { cn } from "@/lib/utils";


const windows: ScorecardWindow[] = ["30d", "90d", "all"];
const criteria = ["min_trades", "min_folds", "expectancy", "profit_factor", "max_drawdown"] as const;
const table = "w-full min-w-[640px] border-collapse whitespace-nowrap text-right text-sm [&_th]:border-t [&_th]:border-line [&_th]:px-3 [&_th]:py-2.5 [&_th]:font-medium [&_td]:border-t [&_td]:border-line [&_td]:px-3 [&_td]:py-3 [&_th:first-child]:pl-6 [&_td:first-child]:pl-6 [&_th:last-child]:pr-6 [&_td:last-child]:pr-6";

export function Scorecard({ market, locale }: { market: IdeaMarket; locale: Locale }) {
  const t = getMessages("ideas", locale);
  const [state, setState] = useState<{ market: IdeaMarket | ""; data: ScorecardResponse | null; error: unknown }>({ market: "", data: null, error: null });
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    apiRequest<ScorecardResponse>(`/ideas/scorecard?market=${market}`, undefined, controller.signal).then(
      data => { if (!controller.signal.aborted) setState({ market, data, error: null }); },
      error => { if (!controller.signal.aborted) setState({ market, data: null, error }); });
    return () => controller.abort();
  }, [market, attempt]);
  const current = state.market === market;
  const data = current ? state.data : null, error = current ? state.error : null;

  return <Card>
    <CardHeader title={t("sc.title")} note={t("sc.note")} />
    {error !== null ? <div className="flex flex-wrap items-center gap-3 px-6 pb-6"><p role="alert" className="text-limit">{t("sc.error")} {tradingError(error, locale)}</p>
      <Button variant="outline" onClick={() => { setState({ market: "", data: null, error: null }); setAttempt(n => n + 1); }}>{t("retry")}</Button></div>
      : data === null ? <p role="status" className="px-6 pb-6 text-muted">{t("sc.loading")}</p>
      : <>
        {!scorecardHasData(data) && <p role="status" className="mx-6 mb-4 border border-line px-4 py-3 text-muted">{t("sc.noData")}</p>}
        <Live data={data} market={market} locale={locale} />
        <Backtest data={data} market={market} locale={locale} />
      </>}
  </Card>;
}

const num = (value: string | undefined, decimals: number, locale: Locale) => value ? formatAmount(value, decimals, locale) : "—";
const rate = (value: string | undefined, locale: Locale) => { const p = value ? fractionToPercent(value) : null; return p === null ? "—" : formatPercent(p, 1, locale); };

function StatsCells({ stats, locale }: { stats: OutcomeStats | null | undefined; locale: Locale }) {
  return <>
    <td>{stats?.resolved ?? 0}</td><td>{rate(stats?.hit_rate, locale)}</td><td>{rate(stats?.wilson_low, locale)}</td>
    <td>{num(stats?.expectancy_r, 2, locale)}</td><td>{num(stats?.profit_factor, 2, locale)}</td>
  </>;
}

function Head({ first, locale, extra }: { first: string; locale: Locale; extra?: string }) {
  const t = getMessages("ideas", locale);
  return <thead className="text-xs text-subtle"><tr>
    <th scope="col" className="text-left">{first}</th>
    {extra && <th scope="col" className="text-left">{extra}</th>}
    {(["sc.resolved", "sc.hitRate", "sc.wilsonLow", "sc.expectancy", "sc.profitFactor"] as const).map(key => <th key={key} scope="col">{t(key)}</th>)}
  </tr></thead>;
}

function Live({ data, market, locale }: { data: ScorecardResponse; market: IdeaMarket; locale: Locale }) {
  const t = getMessages("ideas", locale);
  const rows = data.live.filter(row => row.market === market);
  if (rows.length === 0) return null;
  const strategies = [...new Set(rows.map(row => row.strategy_id))];
  return <section aria-label={t("sc.live")} className="flex flex-col gap-4 pb-4">
    <h3 className="micro-label px-6 text-small text-subtle">{t("sc.live")}</h3>
    {strategies.map(strategy => {
      const byWindow = windows.map(window => rows.find(row => row.strategy_id === strategy && row.window === window));
      const tiers = byWindow[2]?.tiers ?? [];
      return <div key={strategy} className="overflow-x-auto">
        <table className={table}><caption className="px-6 pb-2 text-left text-small text-muted">{strategy} · {t("sc.active")}: {byWindow[2]?.active ?? 0}</caption>
          <Head first={t("sc.window")} locale={locale} />
          <tbody>{windows.map((window, i) => <tr key={window}><th scope="row" className="text-left">{t(`sc.window.${window}`)}</th><StatsCells stats={byWindow[i]?.overall} locale={locale} /></tr>)}</tbody>
        </table>
        {tiers.length > 0 && <TierTable tiers={tiers} locale={locale} />}
      </div>;
    })}
  </section>;
}

function TierTable({ tiers, locale }: { tiers: ScoreTierStats[]; locale: Locale }) {
  const t = getMessages("ideas", locale);
  return <table className={`${table} mt-3`}><caption className="px-6 pb-2 text-left text-small text-muted">{t("sc.tiers")}</caption>
    <Head first={t("sc.tier")} extra={t("sc.confidence")} locale={locale} />
    <tbody>{tiers.map(tier => <tr key={tier.tier}>
      <th scope="row" className="num text-left">{tier.tier}</th>
      <td className={cn("text-left", tier.confidence_tier === "calibrated" ? "text-safe" : "text-muted")}>{t(tier.confidence_tier === "calibrated" ? "sc.calibrated" : "tier.unverified")}</td>
      <StatsCells stats={tier.stats} locale={locale} />
    </tr>)}</tbody>
  </table>;
}

function Backtest({ data, market, locale }: { data: ScorecardResponse; market: IdeaMarket; locale: Locale }) {
  const t = getMessages("ideas", locale);
  const run = data.latest_backtest;
  const models = run?.models.filter(model => model.market === market) ?? [];
  return <section aria-label={t("sc.backtest")} className="flex flex-col gap-3 border-t border-line pb-6 pt-4">
    <h3 className="micro-label px-6 text-small text-subtle">{t("sc.backtest")}</h3>
    {!run || models.length === 0 ? <p className="px-6 text-muted">{t("sc.backtest.none")}</p> : <>
      <p className="px-6 text-small text-muted">{t("sc.backtest.run", { time: formatUtc(run.finished_at, locale), symbols: run.symbols.length, trigger: run.trigger })}</p>
      <div className="overflow-x-auto"><table className={table}>
        <Head first={t("sc.model")} extra={t("sc.status")} locale={locale} />
        <tbody>{models.map(model => <tr key={model.strategy_id}>
          <th scope="row" className="text-left">{model.strategy_id}</th>
          <td className="text-left">
            <span className={model.status === "validated" ? "text-safe" : "text-caution"}>{t(model.status === "validated" ? "status.validated" : "status.experimental_unproven")}</span>
            {model.failed_criteria.length > 0 && <span className="block whitespace-normal text-small text-subtle">{t("sc.failed")}: {model.failed_criteria.map(id => (criteria as readonly string[]).includes(id) ? t(`criteria.${id as (typeof criteria)[number]}`) : id).join(", ")}</span>}
          </td>
          <StatsCells stats={model.out_of_sample} locale={locale} />
        </tr>)}</tbody>
      </table></div>
      <p className="px-6 text-small text-subtle">{t("sc.oos")}</p>
    </>}
  </section>;
}
