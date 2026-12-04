import assert from "node:assert/strict";
import test from "node:test";

import {
  axisDefault,
  formatOptions,
  formatTokenCount,
  parseOptions,
  parseTokenCount,
} from "../src/shared/utils/modelDefaults.ts";

test("context options parse explicit token counts", () => {
  assert.equal(parseTokenCount("200k"), 200_000);
  assert.equal(parseTokenCount("356K"), 356_000);
  assert.equal(parseTokenCount("1m"), 1_000_000);
  assert.equal(parseTokenCount("42"), 42);
  assert.equal(parseTokenCount(" 800k "), 800_000);
  assert.equal(parseTokenCount("1.5m"), null);
  assert.equal(parseTokenCount("1g"), null);
  assert.equal(parseTokenCount(""), null);
});

test("token labels round-trip without changing the represented window", () => {
  for (const [label, tokens] of [
    ["200k", 200_000],
    ["356k", 356_000],
    ["800k", 800_000],
    ["1m", 1_000_000],
    ["1500", 1_500],
  ] as const) {
    assert.equal(parseTokenCount(label), tokens);
    assert.equal(formatTokenCount(tokens), label);
  }
});

test("axisDefault keeps an existing context option and falls back to the first option", () => {
  const options = ["200k", "356k", "800k", "1m"];

  assert.equal(axisDefault(options, "356k"), "356k");
  assert.equal(axisDefault(options, "1m"), "1m");
  assert.equal(axisDefault(options, "999k"), "200k");
  assert.equal(axisDefault([], "356k"), "");
});

test("context option text drops blanks and duplicates in input order", () => {
  assert.deepEqual(parseOptions(" 200k, 356k,200k , 800k, "), [
    "200k",
    "356k",
    "800k",
  ]);
  assert.deepEqual(parseOptions("   "), []);
});

test("option text normalizes to comma-space once committed", () => {
  assert.equal(formatOptions(["low", "high"]), "low, high");
  assert.equal(formatOptions(["200k"]), "200k");
  assert.equal(formatOptions([]), "");
  assert.equal(formatOptions(parseOptions(" low ,HIGH, low ")), "low, HIGH");
});
