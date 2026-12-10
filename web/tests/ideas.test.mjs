import assert from "node:assert/strict";
import { test } from "node:test";
import { loadSource } from "./load-source.mjs";

const lib = loadSource("src/lib/ideas.ts");

test("factors are ordered and bars are bounded", () => {
  const ids = lib.orderedReasons([{ factor_id: "volume_positioning" }, { factor_id: "x" }, { factor_id: "mtf_trend" }]).map(r => r.factor_id);
  assert.deepEqual(ids, ["mtf_trend", "volume_positioning", "x"]);
  assert.equal(lib.factorPercent(15, 30), 50);
  assert.equal(lib.factorPercent(40, 30), 100);
  assert.equal(lib.factorPercent(5, 0), 0);
});

test("confidence shows a probability only when calibrated", () => {
  assert.deepEqual(lib.confidenceLabel({ confidence_tier: "calibrated", calibrated_win_prob_low: "0.583" }), { tier: "calibrated", percent: "58.3" });
  assert.deepEqual(lib.confidenceLabel({ confidence_tier: "unverified", calibrated_win_prob_low: "0.9" }), { tier: "unverified", percent: null });
  assert.deepEqual(lib.confidenceLabel({ confidence_tier: "calibrated", calibrated_win_prob_low: "" }), { tier: "unverified", percent: null });
});

test("expiry countdown floors to minutes and clamps at expired", () => {
  const now = Date.parse("2026-12-10T10:00:00Z");
  assert.deepEqual(lib.expiryRemaining("2026-12-10T12:30:59Z", now), { expired: false, hours: 2, minutes: 30 });
  assert.equal(lib.expiryRemaining("2026-12-10T09:59:00Z", now).expired, true);
  assert.equal(lib.expiryRemaining("bad", now).expired, true);
});

test("reward risk, paths and links", () => {
  assert.equal(lib.rewardRisk("100", "95", "110"), "2.00");
  assert.equal(lib.rewardRisk("100", "100", "110"), null);
  assert.equal(lib.ideasPath("spot"), "/ideas?market=spot");
  assert.equal(lib.ideasPath("futures", "a/b"), "/ideas?account_id=a%2Fb");
  assert.equal(lib.checkLink("i1"), "/check?idea=i1");
  assert.equal(lib.checkLink("i1", "acc"), "/check?idea=i1&account=acc");
});

test("empty scorecard has no data", () => {
  assert.equal(lib.scorecardHasData({ live: [{ overall: { resolved: 0 }, active: 0 }], latest_backtest: null }), false);
  assert.equal(lib.scorecardHasData({ live: [{ overall: { resolved: 3 }, active: 0 }], latest_backtest: null }), true);
});
