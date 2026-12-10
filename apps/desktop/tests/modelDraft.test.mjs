import assert from "node:assert/strict";
import test from "node:test";
import { draftFromModel, draftInput, parseHeaders } from "../src/features/models/modelDraft.ts";
import { effectiveEffortDefault } from "../src/features/models/modelAxes.ts";
import { defaultAnthropicCustomHeaders, defaultCustomHeaders } from "../src/shared/utils/modelDefaults.ts";

test("default headers use the current Codex and Claude Code CLI identities", () => {
  assert.deepEqual(defaultCustomHeaders, {
    "User-Agent": "codex_cli_rs/0.172.0 (external, cli)",
    originator: "codex_cli_rs",
  });
  assert.deepEqual(defaultAnthropicCustomHeaders, {
    "User-Agent": "claude-cli/2.1.332 (external, cli)",
    "x-app": "cli",
  });
});

test("model editor loads effective protocol headers and enabled overrides", () => {
  assert.deepEqual(JSON.parse(draftFromModel(saved()).customHeadersText), defaultCustomHeaders);
  const anthropic = draftFromModel(saved({ type: "anthropic" }));
  assert.deepEqual(JSON.parse(anthropic.customHeadersText), defaultAnthropicCustomHeaders);
  const overridden = draftFromModel(saved({
    type: "anthropic",
    custom_headers_enabled: true,
    custom_headers: { "User-Agent": "custom-agent", "X-Tenant": "tenant-a" },
  }));
  assert.deepEqual(JSON.parse(overridden.customHeadersText), {
    "User-Agent": "custom-agent",
    "x-app": "cli",
    "X-Tenant": "tenant-a",
  });
});

const draft = (window) => ({
  providerId: "builtin/openai",
  model: {
    type: "openai", sort_order: 0, display_name: "Renamed", group_name: null,
    base_url: "https://example.com", use_full_url: false, api_key: "key", tooltip_data: "Note", model_id: "model", fast_model_id: "",
    default_context: "1m", default_effort: "low", effort_options: ["low"], context_options: ["200k", "1m"],
    openai_endpoint: "/v1/responses", openai_extra_params_enabled: false, openai_extra_params: {},
    custom_headers_enabled: false, custom_headers: {}, anthropic_extra_params_enabled: false, anthropic_extra_params: {},
    context_window_tokens: window, max_completion_tokens: null, anthropic_max_tokens: null, thinking_budget_tokens: null,
    supports_images: false,
  },
  openAIExtraParamsText: "{}", customHeadersText: "{}", anthropicExtraParamsText: "{}",
});

const saved = (overrides = {}) => ({
  model_hash: "hash", created_at_ms: 1, updated_at_ms: 2,
  type: "openai", sort_order: 1, display_name: "Saved", group_name: null,
  base_url: "https://example.com", use_full_url: false, api_key: "key", tooltip_data: "Note", model_id: "model", fast_model_id: "",
  default_context: "1m", default_effort: "medium", effort_options: ["low", "medium"], context_options: ["200k", "1m"],
  openai_endpoint: "/v1/responses", openai_extra_params_enabled: false, openai_extra_params: {},
  custom_headers_enabled: false, custom_headers: {}, anthropic_extra_params_enabled: false, anthropic_extra_params: {},
  context_window_tokens: null, max_completion_tokens: null, anthropic_max_tokens: null, thinking_budget_tokens: null,
  supports_images: false,
  ...overrides,
});

const withT = (run) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "t");
  Object.defineProperty(globalThis, "t", { configurable: true, value: (text) => text });
  try { run(); } finally {
    if (original) Object.defineProperty(globalThis, "t", original);
    else Reflect.deleteProperty(globalThis, "t");
  }
};

test("a blank display name is rejected", () => withT(() => {
  for (const name of ["", "   "]) {
    const edit = draft(null);
    edit.model.display_name = name;
    assert.throws(() => draftInput(edit, true), /显示名称不能为空/);
  }
}));

test("saving unrelated fields preserves the explicit or unset window, not the first context", () => withT(() => {
  for (const window of [null, 128_000, 1_000_000]) {
    const input = draft(window);
    const savedInput = draftInput(input, true);
    assert.equal(savedInput.context_window_tokens, window);
    assert.deepEqual(savedInput.context_options, ["200k", "1m"]);
    assert.equal(input.model.context_window_tokens, window);
  }
}));

test("rename-only edit keeps the explicit named context default", () => withT(() => {
  const edit = draftFromModel(saved());
  edit.model.display_name = "Only Renamed";
  const payload = draftInput(edit, false);
  assert.equal(payload.display_name, "Only Renamed");
  assert.equal(payload.default_context, "1m");
  assert.equal(payload.default_effort, "medium");
  assert.deepEqual(payload.context_options, ["200k", "1m"]);
  assert.deepEqual(payload.effort_options, ["low", "medium"]);
  assert.equal(payload.context_window_tokens, null);
}));

test("empty axes save legally with null defaults", () => withT(() => {
  const edit = draftFromModel(saved({
    effort_options: [], context_options: [], default_effort: null, default_context: null,
  }));
  const payload = draftInput(edit, false);
  assert.deepEqual(payload.effort_options, []);
  assert.deepEqual(payload.context_options, []);
  assert.equal(payload.default_effort, null);
  assert.equal(payload.default_context, null);
}));

test("empty axes clear stale requested defaults instead of inventing new ones", () => withT(() => {
  const edit = draftFromModel(saved({
    effort_options: [], context_options: [], default_effort: "high", default_context: "1m",
  }));
  const payload = draftInput(edit, false);
  assert.equal(payload.default_effort, null);
  assert.equal(payload.default_context, null);
}));

test("empty context axis with a positive window derives the bare token default", () => withT(() => {
  const edit = draftFromModel(saved({
    context_options: [], default_context: null, context_window_tokens: 350_000,
  }));
  const payload = draftInput(edit, false);
  assert.deepEqual(payload.context_options, []);
  assert.equal(payload.default_context, "350000");
}));

test("a positive window wins over the requested named default", () => withT(() => {
  const edit = draftFromModel(saved({ default_context: "1m", context_window_tokens: 200_000 }));
  const payload = draftInput(edit, false);
  assert.equal(payload.default_context, "200k");
}));

test("an off-axis window-derived default is loaded and saved without rewriting", () => withT(() => {
  const edit = draftFromModel(saved({ default_context: "128000", context_window_tokens: 128_000 }));
  assert.equal(edit.model.default_context, "128000", "load must not rewrite the stored explicit default");
  edit.model.display_name = "Only Renamed";
  const payload = draftInput(edit, false);
  assert.equal(payload.default_context, "128000");
  assert.equal(payload.context_window_tokens, 128_000);
}));

test("an off-axis legacy default without a window falls back to the first option like the server", () => withT(() => {
  const edit = draftFromModel(saved({ default_context: "999k" }));
  const payload = draftInput(edit, false);
  assert.equal(payload.default_context, "200k");
}));

test("a bare-token requested default matches the token-equal named option", () => withT(() => {
  const edit = draftFromModel(saved({ default_context: "1000000" }));
  const payload = draftInput(edit, false);
  assert.equal(payload.default_context, "1m");
}));

test("an off-axis requested effort falls back to the first option like the server", () => withT(() => {
  const edit = draftFromModel(saved({ default_effort: "xhigh" }));
  const payload = draftInput(edit, false);
  assert.equal(payload.default_effort, "low");
}));

test("an off-axis disabled effort default survives rename and save without becoming the first option", () => withT(() => {
  for (const disabled of ["none", "off"]) {
    const edit = draftFromModel(saved({ effort_options: ["low", "high"], default_effort: disabled }));
    assert.equal(edit.model.default_effort, disabled, "load must not rewrite the stored disabled default");
    edit.model.display_name = "Only Renamed";
    const payload = draftInput(edit, false);
    assert.equal(payload.default_effort, disabled);
    assert.deepEqual(payload.effort_options, ["low", "high"]);
  }
}));

test("a disabled effort default is normalized without being snapped to the axis", () => withT(() => {
  for (const [requested, expected] of [[" NONE ", "none"], [" OFF ", "off"]]) {
    const edit = draftFromModel(saved({ effort_options: ["low", "high"], default_effort: requested }));
    edit.model.display_name = "Only Renamed";
    assert.equal(draftInput(edit, false).default_effort, expected);
  }
}));

test("an empty effort axis clears a redundant disabled default", () => withT(() => {
  for (const disabled of ["none", "off"]) {
    const edit = draftFromModel(saved({ effort_options: [], default_effort: disabled }));
    const payload = draftInput(edit, false);
    assert.equal(payload.default_effort, null);
    assert.deepEqual(payload.effort_options, []);
  }
}));

test("an on-axis disabled default stays selected when unrelated fields change", () => withT(() => {
  const edit = draftFromModel(saved({ effort_options: ["none", "low"], default_effort: "none" }));
  edit.model.display_name = "Only Renamed";
  assert.equal(draftInput(edit, false).default_effort, "none");
}));

test("effective effort default preserves axis-level disables and the empty-axis contract", () => {
  assert.equal(effectiveEffortDefault(["low", "high"], "none"), "none");
  assert.equal(effectiveEffortDefault(["low", "high"], "off"), "off");
  assert.equal(effectiveEffortDefault(["low", "high"], " NONE "), "none");
  assert.equal(effectiveEffortDefault(["low", "high"], "xhigh"), "low");
  assert.equal(effectiveEffortDefault(["low", "high"], null), "low");
  assert.equal(effectiveEffortDefault(["none"], "none"), "none");
  assert.equal(effectiveEffortDefault([], "none"), null);
  assert.equal(effectiveEffortDefault([], null), null);
});

test("invalid context options are rejected", () => withT(() => {
  for (const options of [["0"], ["0k"], ["abc"], ["-1"], ["1.5m"], ["200k", "unknown"]]) {
    const edit = draftFromModel(saved({ context_options: options, default_context: null }));
    assert.throws(() => draftInput(edit, false), Error, JSON.stringify(options));
  }
}));

test("Custom headers require an object of strings and reach the save payload", () => withT(() => {
  assert.deepEqual(parseHeaders('{"X-Trace-Id":"abc-123","Authorization":"Bearer token","X_Empty":" ","X-Padded":" padded "}'), {
    "X-Trace-Id": "abc-123", Authorization: "Bearer token", X_Empty: " ", "X-Padded": " padded ",
  });
  assert.deepEqual(parseHeaders(""), {});
  for (const text of ["[]", "null", '"X-Test: value"', "1", "true"]) {
    assert.throws(() => parseHeaders(text), Error);
  }
  for (const text of ['{"X-Test":1}', '{"X-Test":null}', '{"X-Test":true}', '{"X-Test":["value"]}', '{"X-Test":{"value":"nested"}}']) {
    assert.throws(() => parseHeaders(text), Error);
  }
  assert.throws(() => parseHeaders("{"), Error);
  const edit = draft(null);
  edit.model.custom_headers_enabled = true;
  edit.customHeadersText = '{"X-Test":"value","X-Obs-Text":"café"}';
  assert.deepEqual(draftInput(edit, false).custom_headers, { "X-Test": "value", "X-Obs-Text": "café" });
}));

test("supports_images loads and saves verbatim", () => withT(() => {
  for (const supports_images of [false, true]) {
    const edit = draftFromModel(saved({ supports_images }));
    assert.equal(edit.model.supports_images, supports_images);
    edit.model.display_name = "Only Renamed";
    assert.equal(draftInput(edit, false).supports_images, supports_images);
  }
}));
