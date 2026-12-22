import assert from "node:assert/strict";
import test from "node:test";
import {
  applyApiKeyInput,
  applyCustomHeadersText,
  discoveryInput,
  draftFromDefaults,
  draftFromModel,
  draftInput,
  duplicateDraft,
  parseHeaders,
  targetFromModel,
} from "../src/features/models/modelDraft.ts";

const withT = (run) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "t");
  Object.defineProperty(globalThis, "t", {
    configurable: true,
    value: (text, values = {}) => text.replace(/\{(\w+)\}/g, (match, key) => values[key] ?? match),
  });
  try { run(); } finally {
    if (original) Object.defineProperty(globalThis, "t", original);
    else Reflect.deleteProperty(globalThis, "t");
  }
};

const serverDefaults = () => ({
  sort_order: 0,
  group_name: null,
  base_url: "",
  use_full_url: false,
  tooltip_data: "",
  model_id: "",
  fast_model_id: "",
  default_context: null,
  default_effort: null,
  effort_options: ["low", "medium", "high", "xhigh", "max"],
  context_options: ["200k", "356k", "800k", "1m"],
  openai_endpoint: "/v1/responses",
  openai_extra_params_enabled: false,
  openai_extra_params: {},
  custom_headers_enabled: false,
  custom_headers: {
    "User-Agent": "codex_cli_rs/0.172.0 (external, cli)",
    originator: "codex_cli_rs",
  },
  context_window_tokens: null,
  max_completion_tokens: null,
  supports_images: false,
});

const saved = (overrides = {}) => ({
  model_hash: "hash",
  created_at_ms: 1,
  updated_at_ms: 2,
  sort_order: 1,
  display_name: "Saved",
  group_name: null,
  base_url: "https://example.com/v1",
  use_full_url: false,
  api_key: "••••••••",
  tooltip_data: "Note",
  model_id: "model",
  fast_model_id: "",
  default_context: "1m",
  default_effort: "medium",
  effort_options: ["low", "medium"],
  context_options: ["200k", "1m"],
  openai_endpoint: "/v1/responses",
  openai_extra_params_enabled: false,
  openai_extra_params: {},
  custom_headers_enabled: false,
  custom_headers: {},
  context_window_tokens: null,
  max_completion_tokens: null,
  supports_images: false,
  ...overrides,
});

const targetKeys = [
  "api_key", "base_url", "context_options", "context_window_tokens", "custom_headers",
  "custom_headers_enabled", "default_context", "default_effort", "display_name",
  "effort_options", "fast_model_id", "group_name", "max_completion_tokens", "model_id",
  "openai_endpoint", "openai_extra_params", "openai_extra_params_enabled", "sort_order",
  "supports_images", "tooltip_data", "use_full_url",
];

test("server defaults seed a new draft verbatim with explicit replace key and literal headers", () => withT(() => {
  const defaults = serverDefaults();
  const draft = draftFromDefaults(defaults);
  assert.deepEqual(draft.model.effort_options, defaults.effort_options);
  assert.deepEqual(draft.model.context_options, defaults.context_options);
  assert.equal(draft.model.openai_endpoint, "/v1/responses");
  assert.equal(draft.model.default_context, null);
  assert.equal(draft.model.default_effort, null);
  assert.deepEqual(JSON.parse(draft.customHeadersText), defaults.custom_headers);
  assert.equal(draft.apiKey.op, "replace");
  assert.equal(draft.apiKey.value, "");
  assert.deepEqual(Object.values(draft.headerState).map((entry) => entry.state), ["replace", "replace"]);

  draft.model.display_name = "New";
  draft.model.base_url = " https://new.example/v1 ";
  draft.model.model_id = " gpt-new ";
  draft.apiKey = { op: "replace", value: " sk-new " };
  const target = draftInput(draft, true);
  assert.deepEqual(Object.keys(target).sort(), targetKeys);
  assert.equal(target.display_name, "New");
  assert.equal(target.base_url, "https://new.example/v1");
  assert.equal(target.model_id, "gpt-new");
  assert.deepEqual(target.api_key, { op: "replace", value: "sk-new" });
  assert.deepEqual(target.custom_headers, {
    "User-Agent": "codex_cli_rs/0.172.0 (external, cli)",
    originator: "codex_cli_rs",
  });
}));

test("draftFromModel loads stored values verbatim without default merging or derivation", () => {
  const model = saved({
    default_context: "128000",
    default_effort: "off",
    effort_options: [],
    context_options: [],
    context_window_tokens: 128_000,
    custom_headers_enabled: false,
    custom_headers: { Authorization: "••••••••", "X-Tenant": "tenant-a" },
  });
  const draft = draftFromModel(model);
  assert.equal(draft.customHeadersText, JSON.stringify(model.custom_headers, null, 2));
  assert.equal(draft.model.default_context, "128000");
  assert.equal(draft.model.default_effort, "off");
  assert.equal(draft.model.context_window_tokens, 128_000);
  assert.equal(draft.model.custom_headers_enabled, false);
  assert.deepEqual(draft.model.effort_options, []);
  assert.notEqual(draft.model.effort_options, model.effort_options);
  assert.doesNotMatch(draft.customHeadersText, /User-Agent|originator/);
  assert.deepEqual(draft.headerState, {
    authorization: { state: "preserve", value: "••••••••" },
    "x-tenant": { state: "preserve", value: "tenant-a" },
  });
  assert.deepEqual(draft.apiKey, { op: "preserve" });
});

test("an untouched existing draft sends explicit preserve operations for key and headers", () => withT(() => {
  const draft = draftFromModel(saved({
    custom_headers: { Authorization: "••••••••", "X-Tenant": "tenant-a" },
  }));
  draft.model.display_name = " Only Renamed ";
  const target = draftInput(draft, false);
  assert.deepEqual(Object.keys(target).sort(), targetKeys);
  assert.equal(target.display_name, "Only Renamed");
  assert.deepEqual(target.api_key, { op: "preserve" });
  assert.deepEqual(target.custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
  });
  assert.equal(target.default_context, "1m");
  assert.equal(target.default_effort, "medium");
  assert.deepEqual(target.context_options, ["200k", "1m"]);
  assert.deepEqual(target.effort_options, ["low", "medium"]);
  assert.equal(target.context_window_tokens, null);
}));

test("explicit defaults and windows are preserved verbatim during unrelated edits", () => withT(() => {
  const edit = draftFromModel(saved({
    default_context: "128000",
    context_window_tokens: 128_000,
    effort_options: ["low", "high"],
    default_effort: "none",
  }));
  edit.model.display_name = "Renamed";
  const payload = draftInput(edit, false);
  assert.equal(payload.default_context, "128000");
  assert.equal(payload.context_window_tokens, 128_000);
  assert.equal(payload.default_effort, "none");
  assert.deepEqual(payload.effort_options, ["low", "high"]);

  const empty = draftFromModel(saved({
    effort_options: [], context_options: [], default_effort: "off", default_context: "999k",
  }));
  const emptyPayload = draftInput(empty, false);
  assert.deepEqual(emptyPayload.effort_options, []);
  assert.deepEqual(emptyPayload.context_options, []);
  assert.equal(emptyPayload.default_effort, "off");
  assert.equal(emptyPayload.default_context, "999k");
}));

test("API key input switches explicitly between preserve and literal replace", () => withT(() => {
  const existing = draftFromModel(saved());
  assert.deepEqual(existing.apiKey, { op: "preserve" });
  const typed = applyApiKeyInput(existing, "sk-new", true);
  assert.deepEqual(typed.apiKey, { op: "replace", value: "sk-new" });
  assert.deepEqual(draftInput(typed, false).api_key, { op: "replace", value: "sk-new" });
  assert.deepEqual(applyApiKeyInput(typed, "", true).apiKey, { op: "preserve" });

  const literalMarker = applyApiKeyInput(existing, "••••••••", true);
  assert.deepEqual(literalMarker.apiKey, { op: "replace", value: "••••••••" });
  assert.deepEqual(draftInput(literalMarker, false).api_key, { op: "replace", value: "••••••••" });

  const fresh = draftFromDefaults(serverDefaults());
  assert.deepEqual(fresh.apiKey, { op: "replace", value: "" });
  fresh.model.display_name = "New";
  fresh.model.base_url = "https://new.example";
  fresh.model.model_id = "gpt-new";
  assert.throws(() => draftInput(fresh, true), /API Key/);
  assert.throws(() => draftInput(fresh, false), /API Key/);
  const preservedNew = { ...fresh, apiKey: { op: "preserve" } };
  assert.throws(() => draftInput(preservedNew, true), /API Key/);
}));

test("header text edits update per-header preserve/replace decisions explicitly", () => withT(() => {
  const draft = draftFromModel(saved({
    custom_headers: { Authorization: "••••••••", "X-Tenant": "tenant-a" },
  }));
  const formatted = JSON.stringify({ Authorization: "••••••••", "X-Tenant": "tenant-a" }, null, 4);
  const whitespaceOnly = applyCustomHeadersText(draft, formatted);
  assert.deepEqual(draftInput(whitespaceOnly, false).custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
  });

  const edited = applyCustomHeadersText(draft, JSON.stringify({
    Authorization: "Bearer new",
    "X-Tenant": "tenant-a",
  }));
  assert.deepEqual(draftInput(edited, false).custom_headers, {
    Authorization: "Bearer new",
    "X-Tenant": { op: "preserve" },
  });

  const literalMarker = applyCustomHeadersText(draft, JSON.stringify({
    Authorization: "literal-marker",
    "X-Tenant": "tenant-a",
  }));
  const editedToMarker = applyCustomHeadersText(literalMarker, JSON.stringify({
    Authorization: "••••••••",
    "X-Tenant": "tenant-a",
  }));
  assert.deepEqual(draftInput(editedToMarker, false).custom_headers, {
    Authorization: "••••••••",
    "X-Tenant": { op: "preserve" },
  });

  const added = applyCustomHeadersText(draft, JSON.stringify({
    Authorization: "••••••••",
    "X-New": "••••••••",
  }));
  assert.deepEqual(draftInput(added, false).custom_headers, {
    Authorization: { op: "preserve" },
    "X-New": "••••••••",
  });

  const removed = applyCustomHeadersText(draft, JSON.stringify({ "X-Tenant": "tenant-a" }));
  assert.deepEqual(draftInput(removed, false).custom_headers, {
    "X-Tenant": { op: "preserve" },
  });
  const cleared = applyCustomHeadersText(removed, "{}");
  assert.deepEqual(draftInput(cleared, false).custom_headers, {});

  const readded = applyCustomHeadersText(cleared, JSON.stringify({ "X-Tenant": "tenant-a" }));
  assert.deepEqual(draftInput(readded, false).custom_headers, { "X-Tenant": { op: "preserve" } });

  const removedSecret = applyCustomHeadersText(draft, JSON.stringify({ "X-Tenant": "tenant-a" }));
  const readdedSecret = applyCustomHeadersText(removedSecret, JSON.stringify({
    Authorization: "••••••••",
    "X-Tenant": "tenant-a",
  }));
  assert.deepEqual(draftInput(readdedSecret, false).custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
  });
}));

test("invalid header JSON keeps state while typing and reports local syntax feedback", () => withT(() => {
  const draft = draftFromModel(saved({ custom_headers: { Authorization: "••••••••" } }));
  const partial = applyCustomHeadersText(draft, '{"Authorization":');
  assert.equal(partial.customHeadersText, '{"Authorization":');
  assert.deepEqual(partial.headerState, draft.headerState);
  assert.throws(() => draftInput(partial, false), /自定义 Headers 必须是有效 JSON/);

  const nonString = applyCustomHeadersText(draft, '{"Authorization":1}');
  assert.deepEqual(nonString.headerState, draft.headerState);
  assert.throws(() => draftInput(nonString, false), /自定义 Headers 的值必须都是字符串/);

  const restored = applyCustomHeadersText(partial, '{"Authorization":"••••••••"}');
  assert.deepEqual(draftInput(restored, false).custom_headers, { Authorization: { op: "preserve" } });
}));

test("case-insensitive header names keep preserve when only the key casing changes", () => withT(() => {
  const draft = draftFromModel(saved({ custom_headers: { Authorization: "••••••••" } }));
  const renamed = applyCustomHeadersText(draft, '{"authorization":"••••••••"}');
  assert.deepEqual(draftInput(renamed, false).custom_headers, { authorization: { op: "preserve" } });
}));

test("Custom headers require an object of strings", () => withT(() => {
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
}));

test("targetFromModel builds a complete preserve target without local normalization", () => {
  const model = saved({
    display_name: " Saved Name ",
    tooltip_data: " Note ",
    custom_headers: {
      Authorization: "••••••••",
      "X-Tenant": "tenant-a",
      "User-Agent": "codex-cli",
    },
  });
  const target = targetFromModel(model);
  assert.deepEqual(Object.keys(target).sort(), targetKeys);
  assert.equal(target.display_name, " Saved Name ");
  assert.equal(target.tooltip_data, " Note ");
  assert.deepEqual(target.api_key, { op: "preserve" });
  assert.deepEqual(target.custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
    "User-Agent": { op: "preserve" },
  });
  assert.notEqual(target.effort_options, model.effort_options);
  assert.notEqual(target.context_options, model.context_options);
});

test("duplicateDraft copies source values locally with preserve secrets and a cleared model id", () => withT(() => {
  const source = saved({
    display_name: "Saved",
    model_id: "upstream-a",
    custom_headers: { Authorization: "••••••••", "X-Tenant": "tenant-a" },
  });
  const draft = duplicateDraft(source, "Saved 副本", 5);
  assert.equal(draft.model.display_name, "Saved 副本");
  assert.equal(draft.model.sort_order, 5);
  assert.equal(draft.model.model_id, "");
  assert.equal(draft.model.base_url, source.base_url);
  assert.deepEqual(draft.apiKey, { op: "preserve" });
  assert.equal(draft.customHeadersText, JSON.stringify(source.custom_headers, null, 2));
  assert.throws(() => draftInput(draft, false), /模型名称不能为空/);
  draft.model.model_id = "upstream-b";
  const target = draftInput(draft, false);
  assert.equal(target.model_id, "upstream-b");
  assert.deepEqual(target.api_key, { op: "preserve" });
  assert.deepEqual(target.custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
  });
  assert.equal(source.model_id, "upstream-a", "the source model is not mutated");
}));

test("a blank display name is rejected", () => withT(() => {
  for (const name of ["", "   "]) {
    const edit = draftFromModel(saved({ display_name: name }));
    assert.throws(() => draftInput(edit, false), /显示名称不能为空/);
  }
}));

test("required connection fields are checked", () => withT(() => {
  for (const overrides of [{ base_url: " " }, { model_id: " " }]) {
    const edit = draftFromModel(saved(overrides));
    assert.throws(() => draftInput(edit, false), /服务器地址或完整请求 URL、API Key 和模型名称不能为空/);
  }
  const edit = draftFromModel(saved());
  edit.openAIExtraParamsText = "[]";
  assert.throws(() => draftInput(edit, false), /OpenAI 额外参数 必须是 JSON 对象/);
  edit.openAIExtraParamsText = '{"temperature":0.2}';
  assert.deepEqual(draftInput(edit, false).openai_extra_params, { temperature: 0.2 });
}));

test("invalid context options are rejected", () => withT(() => {
  for (const options of [["0"], ["0k"], ["abc"], ["-1"], ["1.5m"], ["200k", "unknown"]]) {
    const edit = draftFromModel(saved({ context_options: options, default_context: null }));
    assert.throws(() => draftInput(edit, false), Error, JSON.stringify(options));
  }
}));

test("max completion tokens must be a positive integer when set", () => withT(() => {
  for (const value of [0, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
    const edit = draftFromModel(saved());
    edit.model.max_completion_tokens = value;
    assert.throws(() => draftInput(edit, false), /必须是大于 0 的整数/, String(value));
  }
  const edit = draftFromModel(saved());
  assert.equal(draftInput(edit, false).max_completion_tokens, null);
  edit.model.max_completion_tokens = 4096;
  assert.equal(draftInput(edit, false).max_completion_tokens, 4096);
}));

test("supports_images loads and saves verbatim", () => withT(() => {
  for (const supports_images of [false, true]) {
    const edit = draftFromModel(saved({ supports_images }));
    assert.equal(edit.model.supports_images, supports_images);
    edit.model.display_name = "Only Renamed";
    assert.equal(draftInput(edit, false).supports_images, supports_images);
  }
}));

test("discovery input uses explicit operations and source hash without a model type", () => withT(() => {
  const draft = draftFromModel(saved({
    custom_headers_enabled: true,
    custom_headers: { Authorization: "••••••••", "X-Tenant": "tenant-a" },
  }));
  const untouched = discoveryInput(draft, "hash");
  assert.deepEqual(Object.keys(untouched).sort(), [
    "api_key", "base_url", "custom_headers", "custom_headers_enabled", "model_hash",
  ]);
  assert.equal("type" in untouched, false);
  assert.deepEqual(untouched.api_key, { op: "preserve" });
  assert.equal(untouched.model_hash, "hash");
  assert.deepEqual(untouched.custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
  });

  let edited = {
    ...draft,
    model: { ...draft.model, base_url: " https://new.example/v1 " },
  };
  edited = applyApiKeyInput(edited, "••••••••", true);
  edited = applyCustomHeadersText(edited, '{"Authorization":"Bearer new","X-New":"••••••••"}');
  const payload = discoveryInput(edited, "hash");
  assert.deepEqual(payload.api_key, { op: "replace", value: "••••••••" });
  assert.equal(payload.base_url, "https://new.example/v1");
  assert.deepEqual(payload.custom_headers, {
    Authorization: "Bearer new",
    "X-New": "••••••••",
  });

  const disabled = {
    ...edited,
    model: { ...edited.model, custom_headers_enabled: false },
    customHeadersText: "not json",
  };
  assert.deepEqual(discoveryInput(disabled, null).custom_headers, {});
  assert.equal(discoveryInput(disabled, null).model_hash, null);

  const fresh = draftFromDefaults(serverDefaults());
  fresh.model.base_url = "https://new.example";
  fresh.apiKey = { op: "replace", value: " sk-new " };
  assert.deepEqual(discoveryInput(fresh, null).api_key, { op: "replace", value: "sk-new" });
  assert.equal(discoveryInput(fresh, null).model_hash, null);

  const copy = duplicateDraft(saved({
    custom_headers_enabled: true,
    custom_headers: { Authorization: "••••••••" },
  }), "Copy", 2);
  assert.equal(copy.model.model_id, "");
  assert.deepEqual(discoveryInput(copy, "hash").api_key, { op: "preserve" });
  assert.deepEqual(discoveryInput(copy, "hash").custom_headers, {
    Authorization: { op: "preserve" },
  });
}));
