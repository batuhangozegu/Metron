import assert from "node:assert/strict";
import { test } from "node:test";
import { loadSource } from "./load-source.mjs";

const { volatilityState, volatilityTone, formatSignedPercent, fundingIsExtreme } = loadSource("src/app/markets/_lib/market-signals.ts");
const { normalizeMarket } = loadSource("src/app/markets/_lib/market-data.ts");

test("volatility percentile flags compression below 15 and extreme above 88", () => {
  for (const [value, state] of [["0", "compression"], ["14.99", "compression"], ["15", "normal"], ["88", "normal"], ["88.01", "extreme"], ["100", "extreme"]]) {
    assert.equal(volatilityState(value), state);
  }
  assert.equal(volatilityTone("compression"), "text-caution");
  assert.equal(volatilityTone("extreme"), "text-limit");
});

test("funding is signed and cautious only beyond 0.05% either way", () => {
  assert.equal(formatSignedPercent("0.0100", 4), "+0.0100%");
  assert.equal(formatSignedPercent("-0.0100", 4), "−0.0100%");
  assert.equal(formatSignedPercent("0.0100", 4, "tr"), "+%0,0100");
  assert.equal(formatSignedPercent("0", 4), "0.0000%");
  for (const [rate, extreme] of [["0.05", false], ["-0.05", false], ["0.0501", true], ["-0.1", true], ["0.01", false]]) {
    assert.equal(fundingIsExtreme(rate), extreme);
  }
});

test("older market rows without intelligence keys normalise to null", () => {
  const old = { symbol: "BTCUSDT", base_asset: "BTC", quote_asset: "USDT", coin_class: "core", price: "1" };
  const row = normalizeMarket(old);
  assert.equal(row.atr_percentile_180d, null);
  assert.equal(row.spot_spread_bps, null);
  assert.equal(row.spot_depth_covers_10k, null);
  assert.equal(row.futures, null);
  const full = normalizeMarket({ ...old, atr_percentile_180d: "42", spot_depth_covers_10k: false, futures: { symbol: "BTCUSDT", funding_rate_percent: "0.0100", max_leverage: 125 } });
  assert.equal(full.atr_percentile_180d, "42");
  assert.equal(full.spot_depth_covers_10k, false);
  assert.equal(full.futures.funding_rate_percent, "0.0100");
  assert.equal(full.futures.open_interest_usdt, null);
  assert.equal(full.futures.max_leverage, 125);
});
