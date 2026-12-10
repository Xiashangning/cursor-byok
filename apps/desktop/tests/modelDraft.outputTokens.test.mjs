import assert from "node:assert/strict";
import test from "node:test";
import { validateOutputTokens } from "../src/features/models/modelDraft.ts";

const original = Object.getOwnPropertyDescriptor(globalThis, "t");
test.beforeEach(() => Object.defineProperty(globalThis, "t", { configurable: true, value: (text) => text }));
test.afterEach(() => {
  if (original) Object.defineProperty(globalThis, "t", original);
  else Reflect.deleteProperty(globalThis, "t");
});
const model = (patch = {}) => ({
  type: "anthropic", max_completion_tokens: null, anthropic_max_tokens: null,
  thinking_budget_tokens: null, anthropic_extra_params_enabled: false,
  anthropic_extra_params: {}, ...patch,
});

test("Anthropic requires an explicit output budget rather than an invented default", () => {
  assert.throws(() => validateOutputTokens(model()), Error);
  assert.doesNotThrow(() => validateOutputTokens(model({ type: "openai" })));
  assert.doesNotThrow(() => validateOutputTokens(model({ anthropic_max_tokens: 4096 })));
  assert.doesNotThrow(() => validateOutputTokens(model({ max_completion_tokens: 4096 })));
  assert.throws(() => validateOutputTokens(model({ anthropic_max_tokens: 0 })), Error);
});

test("fixed thinking budgets must be at least 1024 and below the effective output limit", () => {
  for (const budget of [1, 500, 4096, 5000, 1024.5]) {
    assert.throws(() => validateOutputTokens(model({ anthropic_max_tokens: 4096, thinking_budget_tokens: budget })), Error, String(budget));
  }
  assert.doesNotThrow(() => validateOutputTokens(model({ anthropic_max_tokens: 4096, thinking_budget_tokens: 1024 })));
  assert.doesNotThrow(() => validateOutputTokens(model({ anthropic_max_tokens: 4096, thinking_budget_tokens: 4095 })));
});

test("enabled extra max_tokens is explicit, bounded, and also constrains thinking", () => {
  assert.doesNotThrow(() => validateOutputTokens(model({ anthropic_extra_params_enabled: true, anthropic_extra_params: { max_tokens: 2048 } })));
  assert.throws(() => validateOutputTokens(model({ anthropic_extra_params: { max_tokens: 2048 } })), Error);
  assert.throws(() => validateOutputTokens(model({ anthropic_max_tokens: 4096, anthropic_extra_params_enabled: true, anthropic_extra_params: { max_tokens: 8192 } })), Error);
  assert.throws(() => validateOutputTokens(model({ anthropic_max_tokens: 4096, thinking_budget_tokens: 2048, anthropic_extra_params_enabled: true, anthropic_extra_params: { max_tokens: 2048 } })), Error);
  assert.throws(() => validateOutputTokens(model({ anthropic_max_tokens: 4096, anthropic_extra_params_enabled: true, anthropic_extra_params: { thinking: { type: "enabled", budget_tokens: 500 } } })), Error);
});
