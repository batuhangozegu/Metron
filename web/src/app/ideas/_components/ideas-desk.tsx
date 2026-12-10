"use client";

import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { AccountBadges } from "@/components/metron/account-badges";
import { useLocale } from "@/components/metron/locale-provider";
import { Card, CardHeader } from "@/components/metron";
import { Button } from "@/components/ui/button";
import { accountLabel } from "@/lib/accounts";
import { apiRequest } from "@/lib/auth";
import { formatPrice } from "@/lib/format";
import { formatUtc, ideasPath, type IdeaMarket, type ListIdeasResponse } from "@/lib/ideas";
import { getMessages, type Locale } from "@/lib/messages";
import { tradingError } from "@/lib/trading";
import { useTradingAccounts } from "@/lib/use-trading-accounts";
import { IdeaCard } from "./idea-card";
import { Scorecard } from "./scorecard";

const markets: IdeaMarket[] = ["spot", "futures"];


function useIdeas(path: string) {
  const [state, setState] = useState<{ path: string; data: ListIdeasResponse | null; error: unknown }>({ path: "", data: null, error: null });
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    apiRequest<ListIdeasResponse>(path, undefined, controller.signal).then(
      data => { if (!controller.signal.aborted) setState({ path, data, error: null }); },
      error => { if (!controller.signal.aborted) setState({ path, data: null, error }); });
    return () => controller.abort();
  }, [path, attempt]);
  const current = state.path === path;
  return { data: current ? state.data : null, error: current ? state.error : null, loading: !current || (state.data === null && state.error === null), retry: useCallback(() => { setState({ path: "", data: null, error: null }); setAttempt(n => n + 1); }, []) };
}

export function IdeasDesk() {
  const locale = useLocale();
  const t = getMessages("ideas", locale);
  const [market, setMarket] = useState<IdeaMarket>("spot");
  const [accountId, setAccountId] = useState("");
  const { accounts } = useTradingAccounts();
  const tabs = useRef<Array<HTMLButtonElement | null>>([]);
  const base = useId();
  const marketAccounts = (accounts ?? []).filter(account => (account.market ?? "spot") === market);
  const account = marketAccounts.find(item => item.id === accountId);
  const ideas = useIdeas(ideasPath(market, account?.id));
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => { const timer = setInterval(() => setNow(Date.now()), 30_000); return () => clearInterval(timer); }, []);

  const choose = (next: IdeaMarket) => { setMarket(next); setAccountId(""); };
  const onKeyDown = (event: KeyboardEvent, index: number) => {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const next = (index + step + markets.length) % markets.length;
    choose(markets[next]);
    tabs.current[next]?.focus();
  };

  return <div className="mt-6 flex min-w-0 flex-col gap-6">
    <div className="flex flex-wrap items-center justify-between gap-4">
      <div role="tablist" aria-label={t("tabs.label")} className="inline-flex gap-1 rounded-control border border-line p-1">
        {markets.map((item, index) => <button key={item} ref={node => { tabs.current[index] = node; }} type="button" role="tab" id={`${base}-tab-${item}`} aria-selected={market === item} aria-controls={`${base}-panel`} tabIndex={market === item ? 0 : -1}
          onClick={() => choose(item)} onKeyDown={event => onKeyDown(event, index)}
          className={`inline-flex min-h-control items-center rounded-control px-4 text-sm ${market === item ? "bg-raised font-medium text-text" : "text-muted hover:bg-raised"}`}>{t(`market.${item}`)}</button>)}
      </div>
      {marketAccounts.length > 0 && <div className="flex min-w-0 flex-wrap items-center gap-3">
        <label htmlFor={`${base}-account`} className="text-small text-muted">{t("account")}</label>
        <select id={`${base}-account`} className="min-h-control max-w-full rounded-control border border-line bg-raised px-3 text-text" value={account?.id ?? ""} onChange={event => setAccountId(event.target.value)} aria-describedby={`${base}-account-hint`}>
          <option value="">{t("account.none")}</option>
          {marketAccounts.map(item => <option key={item.id} value={item.id}>{accountLabel(item, locale)}</option>)}
        </select>
        {account && <AccountBadges account={account} locale={locale} />}
        <span id={`${base}-account-hint`} className="sr-only">{t("account.hint")}</span>
      </div>}
    </div>

    <div role="tabpanel" id={`${base}-panel`} aria-labelledby={`${base}-tab-${market}`} className="flex min-w-0 flex-col gap-6">
      {ideas.error !== null ? <div className="flex flex-wrap items-center gap-3">
        <p role="alert" className="text-limit">{tradingError(ideas.error, locale)}</p><Button variant="outline" onClick={ideas.retry}>{t("retry")}</Button></div>
        : ideas.data === null ? <p role="status" className="text-muted">{t("loading")}</p>
        : ideas.data.ideas.length === 0 ? <EmptyDesk data={ideas.data} locale={locale} />
        : <>
          {ideas.data.last_run_at && <p className="text-small text-subtle">{t("lastRun", { time: formatUtc(ideas.data.last_run_at, locale) })}</p>}
          <ul aria-label={t("list.label")} className="grid min-w-0 gap-4 xl:grid-cols-2">
            {ideas.data.ideas.map(idea => <li key={idea.id} className="min-w-0"><IdeaCard idea={idea} accountId={account?.id} now={now} locale={locale} /></li>)}
          </ul>
        </>}
      <Scorecard market={market} locale={locale} />
    </div>
  </div>;
}

function EmptyDesk({ data, locale }: { data: ListIdeasResponse; locale: Locale }) {
  const t = getMessages("ideas", locale);
  const { backdrop, last_run: run } = data;
  return <Card>
    <CardHeader title={t("empty.title")} note={t("empty.note")} />
    <div className="flex flex-col gap-3 px-6 pb-6 text-sm">
      {backdrop?.spot_longs_halted && <div role="status" className="border border-limit px-4 py-3">
        <p className="font-medium text-limit">{t("empty.halted")}</p>
        <p className="mt-1 text-muted">{locale === "tr" ? backdrop.message_tr || backdrop.message_en : backdrop.message_en || backdrop.message_tr}</p>
        <dl className="num mt-2 grid gap-x-6 gap-y-1 text-small text-subtle sm:grid-cols-2">
          {backdrop.btc_atr_percentile && <div className="flex justify-between gap-3"><dt>{t("backdrop.atr")}</dt><dd>{formatPrice(backdrop.btc_atr_percentile, 1, locale)}</dd></div>}
          {backdrop.btc_close && <div className="flex justify-between gap-3"><dt>{t("backdrop.close")}</dt><dd>{formatPrice(backdrop.btc_close, 2, locale)}</dd></div>}
          {backdrop.btc_ema50 && <div className="flex justify-between gap-3"><dt>{t("backdrop.ema")}</dt><dd>{formatPrice(backdrop.btc_ema50, 2, locale)} ({t(backdrop.btc_ema50_falling ? "backdrop.falling" : "backdrop.rising")})</dd></div>}
        </dl>
      </div>}
      {data.last_run_at && run ? <p className="num text-muted">{t("empty.lastRun", { time: formatUtc(data.last_run_at, locale), evaluated: run.evaluated, published: run.published, refreshed: run.refreshed, below: run.below_threshold, suppressed: run.suppressed_by_regime })}</p>
        : <p className="text-muted">{t("empty.noRun")}</p>}
    </div>
  </Card>;
}
