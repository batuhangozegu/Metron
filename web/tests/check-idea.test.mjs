import assert from "node:assert/strict";
import { test } from "node:test";
import { loadSource } from "./load-source.mjs";

const { ideaAccount, ideaAttachment, ideaLeverageCap, ideaPrefill, ideaUsable, validIdeaId, utcMinute } = loadSource("src/lib/check-idea.ts");
const { orderForExecution } = loadSource("src/lib/accounts.ts");
const idea = { id: "11111111-1111-4111-8111-111111111111", symbol: "BTCUSDT", market: "futures", side: "long", stop_price: "94900", max_safe_leverage: 6,
  status: "active", expires_at: "2026-12-12T08:00:00Z" };
const now = Date.parse("2026-12-10T08:00:00Z");
const accounts = [{ id: "s1", market: "spot", type: "paper" }, { id: "f1", market: "futures", type: "paper" }, { id: "f2", market: "futures", type: "live", environment: "testnet" }];

test("account matching prefers the requested account of the idea market", () => {
  assert.equal(ideaAccount(accounts, idea, "f2").id, "f2");
  assert.equal(ideaAccount(accounts, idea, "s1").id, "f1");
  assert.equal(ideaAccount(accounts, idea, null).id, "f1");
  assert.equal(ideaAccount([accounts[0]], idea, null), undefined);
});

test("prefill uses the idea stop, leverage 1 and the safe cap", () => {
  assert.deepEqual(ideaPrefill(idea), { symbol: "BTCUSDT", side: "long", stop: "94900", leverage: "1", leverageCap: 6 });
  assert.equal(ideaLeverageCap({ max_safe_leverage: 500 }), 125);
  assert.equal(ideaLeverageCap({ max_safe_leverage: 0 }), 1);
  assert.equal(ideaPrefill({ ...idea, market: "spot" }).leverageCap, 1);
});

test("attachment detaches when pair, side or market change and when the idea is not usable", () => {
  const form = { market: "futures", symbol: "BTCUSDT", side: "long" };
  assert.equal(ideaAttachment(idea, form, now), "attached");
  assert.equal(ideaAttachment(idea, { ...form, side: "short" }, now), "detached");
  assert.equal(ideaAttachment(idea, { ...form, symbol: "ETHUSDT" }, now), "detached");
  assert.equal(ideaAttachment(idea, { ...form, market: "spot" }, now), "market_mismatch");
  assert.equal(ideaAttachment(idea, null, now), "market_mismatch");
  assert.equal(ideaAttachment({ ...idea, status: "hit_stop" }, form, now), "inactive");
  assert.equal(ideaAttachment({ ...idea, status: "expired" }, form, now), "expired");
  assert.equal(ideaAttachment(idea, form, Date.parse("2026-12-12T08:00:00Z")), "expired");
  assert.equal(ideaAttachment(null, form, now), null);
  assert.equal(ideaUsable(idea, now), "active");
});

test("idea ids are validated and times are shown in UTC", () => {
  assert.equal(validIdeaId(idea.id), true);
  assert.equal(validIdeaId("nope"), false);
  assert.equal(validIdeaId(null), false);
  assert.equal(utcMinute("2026-12-12T08:00:00Z"), "2026-12-12 08:00");
});

test("orderForExecution keeps idea_id", () => {
  const order = { account_id: "f1", symbol: "BTCUSDT", side: "long", idea_id: idea.id };
  assert.deepEqual(orderForExecution({ type: "paper" }, order, false), order);
  assert.equal(orderForExecution({ type: "live", environment: "mainnet" }, order, true).idea_id, idea.id);
});
