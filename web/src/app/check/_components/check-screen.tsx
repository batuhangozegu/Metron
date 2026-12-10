"use client";

import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { IdeaGraduation } from "@/components/metron/idea-graduation";
import { ideaAccount, ideaAttachment, ideaPrefill, validIdeaId } from "@/lib/check-idea";
import type { GraduationStatus, IdeaDetail } from "@/lib/idea-contract";
import { IdeaBanner } from "./idea-banner";
import { ClassTag } from "@/components/metron";
import { Button } from "@/components/ui/button";
import { useAuth } from "@/components/metron/auth-provider";
import { useLocale } from "@/components/metron/locale-provider";
import { ApiError, apiRequest } from "@/lib/auth";
import { formatTradePrice } from "@/lib/format";
import { getMessages } from "@/lib/messages";
import { checkBlocked, rejectedCheck, tradingError, tradingErrorCode, validStop, type CheckResponse, type OrderRequest } from "@/lib/trading";
import { LiveConfirmation } from "./live-confirmation";
import { accountLabel, orderForExecution, requiresLiveConfirmation } from "@/lib/accounts";
import { AccountBadges } from "@/components/metron/account-badges";
import { useTradingAccounts } from "@/lib/use-trading-accounts";
import { useRiskChecks } from "@/lib/use-risk-checks";
import type { Market } from "@/app/markets/_lib/market-data";
import { CheckResult } from "./check-result";
import { RiskCheckHistory } from "./risk-check-history";

const control = "min-h-control w-full rounded-control border border-line bg-raised px-3 text-text";

export function CheckScreen() {
  const locale = useLocale();
  const t = getMessages("check", locale);
  const router = useRouter();
  const { refresh } = useAuth();
  const { accounts, account, setSelectedId, error: accountError, reload } = useTradingAccounts();
  const history = useRiskChecks(account?.id);
  const [markets, setMarkets] = useState<Market[] | null>(null);
  const [marketError, setMarketError] = useState<unknown>(null);
  const [symbol, setSymbol] = useState("");
  const [side, setSide] = useState<"long" | "short">("long");
  const [stop, setStop] = useState("");
  const [leverage, setLeverage] = useState("1");
  const [check, setCheck] = useState<CheckResponse | null>(null);
  const [checkedOrder, setCheckedOrder] = useState<OrderRequest | null>(null);
  const [busy, setBusy] = useState<"check" | "order" | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [invalid, setInvalid] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const pending = useRef(false);
  const lifetime = useRef<AbortController | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    lifetime.current = controller;
    return () => controller.abort();
  }, []);

  const loadMarkets = useCallback((signal?: AbortSignal) => {
    return apiRequest<{ markets: Market[] }>("/markets", undefined, signal).then(data => {
      if (signal?.aborted) return;
      setMarkets(data.markets.filter(market => market.quote_asset === "USDT" && market.coin_class !== "stable"));
      setMarketError(null);
    }, error => {
      if (!signal?.aborted) setMarketError(error);
    });
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    void loadMarkets(controller.signal);
    return () => controller.abort();
  }, [loadMarkets]);
  const market = markets?.find(market => market.symbol === symbol)
    ?? markets?.find(market => market.symbol === "BTCUSDT") ?? markets?.[0];
  const futures = account?.market === "futures";

  const params = useSearchParams();
  const ideaParam = params.get("idea");
  const accountParam = params.get("account");
  const ideaId = validIdeaId(ideaParam) ? ideaParam : null;
  const [loadedIdea, setLoadedIdea] = useState<{ id: string; idea: IdeaDetail | null; error: unknown } | null>(null);
  const [now] = useState(Date.now);
  const [graduationSeed, setGraduationSeed] = useState<GraduationStatus | null>(null);
  const [graduationKey, setGraduationKey] = useState(0);
  const prefilled = useRef<string | null>(null);
  useEffect(() => {
    if (!ideaId) return;
    const controller = new AbortController();
    apiRequest<{ idea: IdeaDetail }>(`/ideas/${encodeURIComponent(ideaId)}`, undefined, controller.signal).then(
      data => { if (!controller.signal.aborted) setLoadedIdea({ id: ideaId, idea: data.idea, error: null }); },
      error => { if (!controller.signal.aborted) setLoadedIdea({ id: ideaId, idea: null, error }); });
    return () => controller.abort();
  }, [ideaId]);
  const ideaState = ideaId && loadedIdea?.id === ideaId ? loadedIdea : null;
  const idea = ideaState?.idea ?? null;
  const ideaAccountMatch = idea && accounts ? ideaAccount(accounts, idea, accountParam) : undefined;
  useEffect(() => {
    if (!idea || !accounts || !markets || prefilled.current === idea.id) return;
    prefilled.current = idea.id;
    const prefill = ideaPrefill(idea);
    if (ideaAccountMatch) setSelectedId(ideaAccountMatch.id);
    setSymbol(prefill.symbol); setSide(prefill.side); setStop(prefill.stop); setLeverage(prefill.leverage);
    setConfirming(false); setCheck(null); setCheckedOrder(null); setError(null); setInvalid(false); setGraduationSeed(null);
  }, [idea, accounts, markets, ideaAccountMatch, setSelectedId]);
  const attachment = ideaAttachment(idea, account && market ? { market: account.market ?? "spot", symbol: market.symbol, side: futures ? side : "long" } : null, now);
  const attachedIdeaId = attachment === "attached" && idea ? idea.id : undefined;
  const leverageCap = idea && attachment === "attached" && futures ? ideaPrefill(idea).leverageCap : 125;
  const missingSymbol = idea && markets && !markets.some(item => item.symbol === idea.symbol);
  const showGraduation = account?.type === "live" && (attachedIdeaId !== undefined || graduationSeed?.account_id === account.id);

  function invalidate() { setConfirming(false); setCheck(null); setCheckedOrder(null); setError(null); setInvalid(false); }

  async function runCheck(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (pending.current || !account || !market) return;
    if ((stop && !validStop(stop)) || (futures && (!/^\d{1,3}$/.test(leverage) || Number(leverage) < 1 || Number(leverage) > leverageCap))) {
      setInvalid(true); return;
    }
    pending.current = true;
    setBusy("check");
    invalidate();
    const order: OrderRequest = { account_id: account.id, symbol: market.symbol, side: futures ? side : "long",
      ...(stop ? { manual_stop: stop } : {}), ...(futures ? { leverage: Number(leverage) } : {}) };
    const signal = AbortSignal.any([lifetime.current!.signal, AbortSignal.timeout(15_000)]);
    try {
      // Refresh the ticker immediately before the preview; order fills are priced by Go.
      const data = await apiRequest<{ markets: Market[] }>("/markets", undefined, signal);
      const latest = data.markets.find(item => item.symbol === order.symbol);
      if (!latest?.price) { setInvalid(true); return; }
      const result = await apiRequest<CheckResponse>("/risk/check", { ...order, entry_price: latest.price }, signal);
      if (signal.aborted) return;
      setCheck(result);
      setCheckedOrder(attachedIdeaId ? { ...order, idea_id: attachedIdeaId } : order);
      setMarkets(data.markets.filter(item => item.quote_asset === "USDT" && item.coin_class !== "stable"));
    } catch (error) {
      if (lifetime.current?.signal.aborted) return;
      setError(error);
      if (error instanceof ApiError && error.status === 401) void refresh();
    } finally {
      if (!lifetime.current?.signal.aborted) void history.reload(lifetime.current?.signal);
      pending.current = false;
      setBusy(null);
    }
  }

  async function openOrder(confirmed = false) {
    if (pending.current || !account || !check || !checkedOrder || checkBlocked(check)) return;
    const order = orderForExecution(account, checkedOrder, confirmed);
    if (!order) { setConfirming(true); return; }
    setConfirming(false);
    pending.current = true;
    setBusy("order");
    setError(null);
    try {
      await apiRequest("/orders", order, AbortSignal.any([lifetime.current!.signal, AbortSignal.timeout(15_000)]));
      await history.reload(lifetime.current?.signal);
      if (!lifetime.current?.signal.aborted) {
        invalidate();
        router.push(`/portfolio?account=${encodeURIComponent(checkedOrder.account_id)}`);
      }
    } catch (error) {
      if (lifetime.current?.signal.aborted) return;
      const blocked = rejectedCheck(error);
      if (blocked) setCheck(blocked);
      else {
        setError(error);
        const graduation = error instanceof ApiError && error.data && typeof error.data === "object" ? (error.data as { graduation?: GraduationStatus }).graduation : undefined;
        if (tradingErrorCode(error) === "paper_graduation_required" && graduation) { setGraduationSeed(graduation); setGraduationKey(key => key + 1); }
        if (tradingErrorCode(error) === "live_confirmation_required" && requiresLiveConfirmation(account)) setConfirming(true);
      }
      void history.reload(lifetime.current?.signal);
      if (error instanceof ApiError && error.status === 401) void refresh();
    } finally { pending.current = false; setBusy(null); }
  }

  const loadError = accountError || marketError;
  if (loadError) return <div className="flex flex-col items-start gap-4"><p role="alert" className="text-limit">{tradingError(loadError, locale)}</p><Button onClick={() => { void reload(); void loadMarkets(); }}>{t("retry")}</Button></div>;
  if (accounts === null || markets === null) return <p role="status" className="text-muted">{t("loading")}</p>;
  if (!account) return <p className="text-muted">{t("noAccounts")} <Link href="/accounts" className="inline-flex min-h-control items-center underline">{t("createAccount")}</Link></p>;
  if (!market) return <div className="flex flex-col items-start gap-3"><p className="text-muted">{t("noMarkets")}</p><Button onClick={() => void loadMarkets()}>{t("retry")}</Button></div>;

  return <div className="flex min-w-0 flex-wrap items-start gap-6">
    {ideaId === null && ideaParam !== null && <p role="alert" className="w-full text-limit">{t("idea.invalidLink")}</p>}
    {ideaId !== null && !ideaState && <p role="status" className="w-full text-muted">{t("idea.loading")}</p>}
    {ideaState?.error != null && <div className="flex w-full flex-wrap items-center gap-3"><p role="alert" className="text-limit">{tradingError(ideaState.error, locale)}</p><Button variant="outline" onClick={() => router.replace("/check")}>{t("idea.clear")}</Button></div>}
    {idea && <div className="flex w-full flex-col gap-2">
      <IdeaBanner idea={idea} attachment={attachment} locale={locale} noAccount={!ideaAccountMatch} accountMarket={account.market ?? "spot"} onClear={() => router.replace("/check")} />
      {missingSymbol && <p role="alert" className="text-small text-caution">{t("idea.symbolMissing", { symbol: idea.symbol })}</p>}
    </div>}
    <form aria-label={t("order")} onSubmit={runCheck} aria-busy={busy !== null} className="min-w-0 flex-[1_1_320px] rounded-card border border-line bg-surface p-card">
      <fieldset disabled={busy !== null} className="flex min-w-0 flex-col gap-5">
        <h1 className="text-heading">{t("order")}</h1>
        {account.type === "live" && account.environment === "testnet" && <p role="status" className="border border-caution bg-caution-tint p-3 text-small text-caution">{t("testnetNotice")}</p>}
        <div className="flex flex-col gap-2"><label htmlFor="check-account" className="text-small text-muted">{t("account")}</label>
          <select id="check-account" className={control} value={account.id} onChange={event => { setSelectedId(event.target.value); setSide("long"); invalidate(); }}>{accounts.map(item => <option key={item.id} value={item.id}>{accountLabel(item, locale)}</option>)}</select>
          <AccountBadges account={account} locale={locale} />
        </div>
        <div className="flex flex-col gap-2"><label htmlFor="pair" className="text-small text-muted">{t("pair")}</label>
          <select id="pair" className={control} value={market.symbol} onChange={event => { setSymbol(event.target.value); invalidate(); }}>{markets.map(item => <option key={item.symbol}>{item.symbol}</option>)}</select>
          <div className="flex flex-wrap items-center gap-2 text-xs text-muted"><ClassTag locale={locale} coinClass={market.coin_class} /><span>{t("last")} <span className="num">{market.price === null ? t("unavailable") : formatTradePrice(market.price, locale)}</span></span></div>
        </div>
        <div className="flex flex-col gap-2"><label htmlFor="side" className="text-small text-muted">{t("side")}</label>
          <select id="side" className={control} value={futures ? side : "long"} onChange={event => { setSide(event.target.value as "long" | "short"); invalidate(); }}><option value="long">{t("long")}</option>{futures && <option value="short">{t("short")}</option>}</select>
        </div>
        <div className="flex flex-col gap-2"><label htmlFor="manual-stop" className="text-small text-muted">{t("manualStop")}</label><input id="manual-stop" inputMode="decimal" className={`${control} num`} value={stop} onChange={event => { setStop(event.target.value); invalidate(); }} aria-describedby="stop-hint" /><p id="stop-hint" className="text-small text-subtle">{t("stopHint")}</p></div>
        {futures && <div className="flex flex-col gap-2"><label htmlFor="leverage" className="text-small text-muted">{t("leverage")}</label><input id="leverage" type="number" min="1" max={leverageCap} step="1" required className={`${control} num`} value={leverage} onChange={event => { setLeverage(event.target.value); invalidate(); }} aria-describedby={idea && attachment === "attached" ? "leverage-hint" : undefined} />{idea && attachment === "attached" && <p id="leverage-hint" className="text-small text-subtle">{t("idea.maxSafe", { value: leverageCap })}</p>}</div>}
        <p className="text-small text-subtle">{t("previewNote")}</p>
        {invalid && <p role="alert" className="text-small text-limit">{t("invalid")}</p>}
        <Button type="submit">{t(busy === "check" ? "checking" : "runCheck")}</Button>
      </fieldset>
    </form>
    <section aria-label={t("results")} className="flex min-w-0 flex-[999_1_600px] flex-col gap-4">
      {error !== null && <p role="alert" className="text-limit">{tradingError(error, locale)}</p>}
      {showGraduation && <IdeaGraduation key={`${account.id}:${graduationKey}`} accountId={account.id} locale={locale} seed={graduationSeed} />}
      {check ? <CheckResult live={account.type === "live"} locale={locale} check={check} busy={busy === "order"} onOpen={() => void openOrder()} /> : <p role="status" className="rounded-card border border-line bg-surface p-card text-muted">{t(busy === "check" ? "checking" : "awaitingCheck")}</p>}
      <RiskCheckHistory checks={history.checks} error={history.error} onRetry={() => void history.reload(lifetime.current?.signal)} />
    </section>
    {confirming && check && <LiveConfirmation check={check} locale={locale} onCancel={() => setConfirming(false)} onConfirm={() => void openOrder(true)} />}
  </div>;
}
