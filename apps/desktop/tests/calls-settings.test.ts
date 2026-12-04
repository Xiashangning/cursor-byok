import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import { formatTokenCount } from "../src/shared/utils/modelDefaults.ts";

// Compiles the production Calls views and Settings storage card and runs them
// with mocked presentation leaves and HTTP. These assertions cover provider-only
// contract (provider-only Calls, invocation identity, cache-only cleanup), not
// DOM layout or a running Tauri WebView.

type Node = { type: any; props: Record<string, any> };

const compiled = new Map<string, Promise<string>>();
async function compile(relative: string): Promise<string> {
  const entry = fileURLToPath(new URL(`../src/${relative}`, import.meta.url));
  if (!compiled.has(entry)) {
    compiled.set(entry, (async () => {
      const result = await build({
        configFile: false,
        logLevel: "silent",
        build: {
          write: false,
          minify: false,
          lib: { entry, formats: ["cjs"], fileName: "calls-settings" },
          rollupOptions: { external: (id) => id !== entry },
        },
      });
      const output = (Array.isArray(result) ? result[0] : result) as {
        output: { type: string; code?: string }[];
      };
      const code = output.output.find((item) => item.type === "chunk")?.code;
      assert.ok(code);
      return code;
    })());
  }
  return compiled.get(entry)!;
}

function jsxRuntime() {
  return {
    jsx: (type: any, props: any) => ({ type, props }),
    jsxs: (type: any, props: any) => ({ type, props }),
    Fragment: "Fragment",
  };
}

async function load(relative: string, mocks: Record<string, any>, globals: Record<string, any> = {}) {
  const module = { exports: {} as any };
  runInNewContext(await compile(relative), {
    module,
    exports: module.exports,
    t: (text: string) => text,
    console,
    Error,
    window: { location: { protocol: "http:", hostname: "127.0.0.1", port: "" } },
    ...globals,
    require: (id: string) => {
      if (id in mocks) return mocks[id];
      if (id === "react/jsx-runtime") return jsxRuntime();
      if (id.endsWith(".scss")) return {};
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

function find(value: any, predicate: (node: Node) => boolean): Node | undefined {
  if (!value || typeof value !== "object") return;
  if (value.type && value.props && predicate(value)) return value;
  for (const child of Object.values(value)) {
    const found = find(child, predicate);
    if (found) return found;
  }
}

function findAll(value: any, predicate: (node: Node) => boolean, out: Node[] = []): Node[] {
  if (!value || typeof value !== "object") return out;
  if (value.type && value.props && predicate(value)) out.push(value);
  for (const child of Object.values(value)) findAll(child, predicate, out);
  return out;
}

const call = {
  call_id: "call-1",
  invocation_id: "invocation-1",
  conversation_id: "conversation-1",
  provider_call_index: 1,
  model_hash: "model-hash",
  provider_type: "openai-chat",
  provider_url: "https://provider.invalid/v1",
  request_type: "openai-chat",
  request_url: "https://provider.invalid/v1/chat",
  model_id: "upstream",
  display_name: "Provider Model",
  status: "completed",
  finish_reason: "stop",
  created_at_ms: 1_700_000_000_000,
  request_started_at_ms: 1_700_000_000_001,
  response_headers_at_ms: 1_700_000_000_002,
  first_event_at_ms: 1_700_000_000_003,
  first_text_at_ms: 1_700_000_000_004,
  first_valid_response_at_ms: 1_700_000_000_003,
  finished_at_ms: 1_700_000_000_005,
  ttfb_ms: 2,
  ttft_ms: 3,
  ttfr_ms: 2,
  duration_ms: 4,
  input_tokens: 10,
  output_tokens: 4,
  total_tokens: 14,
  cache_read_tokens: 2,
  cache_write_tokens: 1,
  reasoning_tokens: 3,
  usage: null,
  message_count: 3,
  tool_count: 2,
  request_bytes: 20,
  response_bytes: 7,
  stream_event_count: 1,
  http_status: 200,
  error_kind: null,
  error_message: null,
  detailed: false,
  reasoning_effort: "high",
  context_window_tokens: 200_000,
  fast: true,
};

test("Calls table shows invocation identity and no trace/route columns", async () => {
  const { CallTable } = await load("features/calls/CallTable.tsx", {
    "../../shared/ui/DataTable": { DataTable: "DataTable" },
    "../../shared/ui/Icon": { Icon: "Icon" },
    "../../shared/ui/TooltipTrigger": { TooltipTrigger: "TooltipTrigger" },
    "../../shared/ui/icons": { eyeIcon: "eye" },
    "../../shared/utils/modelDefaults": { formatTokenCount },
    "../../shared/ui/Controls.module.scss": {},
  });
  const tree = CallTable({ calls: [call], onDetails() {} });
  assert.equal(tree.type, "DataTable");
  const headers = tree.props.columns.map((column: any) => column.header);
  assert.deepEqual(
    [...headers.slice(0, 8)],
    ["状态", "时间", "显示名称", "模型名称", "思考强度", "上下文窗口", "Fast", "Finish Reason"],
    "the primary call columns keep the product order",
  );
  assert.ok(headers.includes("Invocation ID"));
  assert.ok(headers.includes("Call ID"));
  for (const removed of ["Run ID", "调用类型", "路由", "Cursor 官方", "未判定"]) {
    assert.ok(!headers.includes(removed), `unexpected column ${removed}`);
  }
  const invocation = tree.props.columns.find((column: any) => column.key === "invocation_id");
  assert.equal(invocation.render(call), "invocation-1");
  const context = tree.props.columns.find((column: any) => column.key === "context_window");
  assert.equal(context.render(call), "200k");
  assert.equal(context.title(call), "200000");
  const fast = tree.props.columns.find((column: any) => column.key === "fast");
  assert.equal(fast.render(call), "是");

  const status = tree.props.columns.find((column: any) => column.key === "status");
  assert.ok(
    JSON.stringify(status.render(call)).includes("HTTP 200"),
    "completed calls expose their HTTP status on hover",
  );
  const failed = {
    ...call,
    status: "error",
    http_status: 500,
    error_kind: "provider",
    error_message: "upstream rejected the request",
  };
  const failedText = JSON.stringify(status.render(failed));
  assert.ok(failedText.includes("HTTP 500"));
  assert.ok(failedText.includes("Error Kind: provider"));
  assert.ok(failedText.includes("Error Message: upstream rejected the request"));
  assert.ok(
    !JSON.stringify(status.render({ ...call, http_status: null })).includes("TooltipTrigger"),
    "a running call without a response or error does not open an empty tooltip",
  );
});

test("Call detail has exactly provider tabs and no trace payload", async () => {
  const { CallDetails } = await load("features/calls/CallDetails.tsx", {
    "../../shared/ui/JsonEditor": { JsonEditor: "JsonEditor" },
    "../../shared/ui/Tabs": { Tabs: "Tabs" },
  });
  const detail = {
    call,
    request: { headers: { accept: "application/json" }, body: { model: "upstream" }, byte_count: 20 },
    response_chunks: [{ seq: 0, received_offset_ms: 1, data: "data", byte_count: 4 }],
    // A stale server would still be ignored: the view has no trace tab or field.
    cursor_trace: { trace: { request_id: "legacy" }, artifacts: [] },
  };
  const tree = CallDetails({ detail } as any);
  const tabs = find(tree, (node) => node.type === "Tabs");
  assert.ok(tabs);
  assert.deepEqual(
    [...tabs!.props.items.map((item: any) => item.label)],
    ["调用信息", "请求", "响应流"],
  );
  const labels = findAll(tree, (node) => node.type === "dt").map((node) => node.props.children);
  assert.ok(labels.includes("Invocation ID"));
  assert.ok(labels.includes("Conversation ID"));
  for (const removed of ["Run ID", "调用类型", "路由"]) {
    assert.ok(!labels.includes(removed), `unexpected detail field ${removed}`);
  }
  const rendered = JSON.stringify(tree);
  assert.ok(!rendered.includes("Cursor 追踪"));
  assert.ok(!rendered.includes("legacy"));
});

test("api.cleanStorage posts no cleanup mode", async () => {
  const requests: Array<{ url: string; init: any }> = [];
  const apiModule = await load("shared/api.ts", {
    "@tauri-apps/api/core": { invoke: async () => undefined, isTauri: () => false },
    "./native/externalUrl": {
      openExternalUrl: async () => {},
      reserveExternalUrl: () => ({ navigate: async () => {}, close() {} }),
    },
    "./store/appStore": { appStore: { setAccessTokenRequired() {} } },
  }, {
    fetch: async (url: string, init: any) => {
      requests.push({ url, init });
      return { ok: true, status: 200, json: async () => ({ storage: { bytes: 1, cache_bytes: 0, total_bytes: 1 }, freed_bytes: 1 }) };
    },
  });
  await apiModule.api.cleanStorage();
  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, "/__byok-api__/api/settings/storage/cleanup");
  assert.equal(requests[0].init.method, "POST");
  assert.equal(requests[0].init.body, undefined);
});

const translate = (source: string, params?: Record<string, unknown>) => params
  ? source.replace(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g, (_match, name) => String(params[name]))
  : source;

async function storageFixture({ native = true } = {}) {
  const requests: Array<{ url: string; init: any }> = [];
  const messages: string[] = [];
  const state = { locale: "zh-CN", resetFailure: false };
  let refreshes = 0;
  let resetGate: Promise<void> | undefined;
  let releaseReset: (() => void) | undefined;
  const inflight = new Set<Promise<unknown>>();

  const apiModule = await load("shared/api.ts", {
    "@tauri-apps/api/core": { invoke: async () => undefined, isTauri: () => false },
    "./native/externalUrl": {
      openExternalUrl: async () => {},
      reserveExternalUrl: () => ({ navigate: async () => {}, close() {} }),
    },
    "./store/appStore": { appStore: { setAccessTokenRequired() {} } },
  }, {
    t: translate,
    fetch: (url: string, init: any) => {
      const call = (async () => {
        requests.push({ url, init });
        if (url.endsWith("/settings/storage/statistics")) {
          return { ok: true, status: 200, json: async () => ({ bytes: 100, cache_bytes: 200, total_bytes: 300 }) };
        }
        if (url.endsWith("/settings/storage/cleanup")) {
          return { ok: true, status: 200, json: async () => ({ storage: { bytes: 80, cache_bytes: 0, total_bytes: 80 }, freed_bytes: 20 }) };
        }
        if (url.endsWith("/desktop/storage-reset")) {
          if (resetGate) await resetGate;
          if (state.resetFailure) return { ok: false, status: 500, text: async () => "reset failed" };
          return { ok: true, status: 204 };
        }
        throw new Error(`unexpected storage request: ${url}`);
      })();
      inflight.add(call);
      call.finally(() => inflight.delete(call));
      return call;
    },
  });
  const { formatBytes } = await load("features/settings/formatBytes.ts", {});

  const slots: any[] = [];
  let cursor = 0;
  let tree: Node;
  const effects: Array<() => void> = [];
  const hooks = {
    useState(initial: any) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = initial;
      return [slots[index], (value: any) => { slots[index] = typeof value === "function" ? value(slots[index]) : value; }];
    },
    useEffect(effect: () => void, deps: any[]) {
      const index = cursor++;
      if (index in slots && deps.every((value, i) => Object.is(value, slots[index][i]))) return;
      slots[index] = deps;
      effects.push(effect);
    },
  };
  const { StorageSettingsCard } = await load("features/settings/StorageSettingsCard.tsx", {
    react: hooks,
    "../../shared/api": apiModule,
    "../../shared/native/appLifecycle": { hasNativeAppLifecycle: () => native },
    "../../shared/store/appStore": { appStore: { refresh: async () => { refreshes += 1; } } },
    "../../i18n/store": {
      useI18n: () => ({ preference: "system", locale: state.locale }),
    },
    "../../shared/ui/Button": { Button: "Button" },
    "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
    "../../shared/ui/Modal": { Modal: "Modal" },
    "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
    "../../shared/ui/message": { useMessage: () => (text: string) => messages.push(text) },
    "./formatBytes": { formatBytes },
  }, { t: translate, window: { location: { protocol: "http:", hostname: "127.0.0.1", port: "" } } });

  function render() {
    cursor = 0;
    tree = StorageSettingsCard();
    effects.splice(0).forEach((effect) => effect());
  }
  function button(text: string) {
    const result = find(tree, (node) => node.props.children === text);
    assert.ok(result, `missing storage button: ${text}`);
    return result!;
  }
  function modal() {
    const result = find(tree, (node) => node.type === "Modal");
    assert.ok(result);
    return result!;
  }
  function resetRequests() {
    return requests.filter((request) => request.url.endsWith("/desktop/storage-reset"));
  }
  const drain = () => new Promise<void>((resolve) => setImmediate(resolve));
  async function flush() {
    for (let round = 0; round < 20; round++) {
      if (inflight.size) await Promise.allSettled([...inflight]);
      await drain();
      render();
      if (!inflight.size) return;
    }
    throw new Error("storage requests did not settle");
  }

  render();
  await flush();
  return {
    requests, messages, resetRequests, modal, button, tree: () => tree, render, flush,
    refreshes: () => refreshes,
    failReset(value: boolean) { state.resetFailure = value; },
    setLocale(locale: string) { state.locale = locale; render(); },
    pauseReset() { resetGate = new Promise<void>((resolve) => { releaseReset = resolve; }); },
    resumeReset() { releaseReset?.(); resetGate = undefined; },
    openReset() { button("清空并重启").props.onClick(); render(); },
    typeReset(value: string) {
      const input = find(modal().props.children, (node) => node.type === "input");
      assert.ok(input);
      input!.props.onChange({ target: { value } });
      render();
    },
    submitReset() { modal().props.onSubmit(); render(); },
    text() { return JSON.stringify(tree); },
  };
}

test("storage statistics, cache cleanup and the web-disabled full reset share one card", async () => {
  const f = await storageFixture({ native: false });
  const labels = findAll(f.tree(), (node) => node.type === "dt").map((node) => node.props.children);
  assert.deepEqual(labels, ["应用数据", "数据库", "网页缓存"]);
  assert.ok(f.button("清理缓存"));
  assert.equal(f.button("清空并重启").props.disabled, true);
  assert.ok(f.text().includes("完整清空需要在桌面应用中执行。"));
  assert.equal(f.resetRequests().length, 0);
});

test("Chinese full reset requires the exact word before sending one POST", async () => {
  const f = await storageFixture();
  assert.equal(f.button("清空并重启").props.disabled, false);
  f.openReset();
  assert.equal(f.modal().props.submitDisabled, true, "an empty phrase cannot submit");
  f.typeReset("清 空");
  assert.equal(f.modal().props.submitDisabled, true, "spacing inside the word is not trimmed away");
  f.typeReset(" 清空 ");
  assert.equal(f.modal().props.submitDisabled, false, "surrounding whitespace is trimmed");

  f.pauseReset();
  f.submitReset();
  assert.equal(f.modal().props.busy, true);
  assert.equal(f.resetRequests().length, 1);
  assert.equal(f.resetRequests()[0].init.method, "POST");
  f.modal().props.onSubmit();
  f.render();
  assert.equal(f.resetRequests().length, 1, "a busy dialog cannot submit twice");

  f.resumeReset();
  await f.flush();
  assert.equal(f.modal().props.busy, true, "success keeps the dialog locked while the app exits");
  assert.deepEqual(f.messages, [], "the restart result is reported once, not by the old page");
});

test("English full reset accepts CLEAR case-insensitively and rejects the Chinese word", async () => {
  const f = await storageFixture();
  f.setLocale("en-US");
  f.openReset();
  assert.ok(f.text().includes("输入 CLEAR 以确认"));
  f.typeReset("clear");
  assert.equal(f.modal().props.submitDisabled, false);
  f.typeReset("  Clear  ");
  assert.equal(f.modal().props.submitDisabled, false);
  f.typeReset("清空");
  assert.equal(f.modal().props.submitDisabled, true);
});

test("failed full reset reports the reason and unlocks the dialog", async () => {
  const f = await storageFixture();
  f.failReset(true);
  f.openReset();
  f.typeReset("清空");
  f.submitReset();
  await f.flush();
  assert.equal(f.modal().props.busy, false);
  const alert = find(f.modal().props.children, (node) => node.props.role === "alert");
  assert.ok(alert);
  assert.equal(alert!.props.children, "reset failed");
  assert.deepEqual(f.messages, [], "a failure is not reported as a success toast");
});

test("cache cleanup deletes request bodies without a reset mode", async () => {
  const f = await storageFixture();
  f.button("清理缓存").props.onClick();
  f.render();
  const dialog = find(f.tree(), (node) => node.type === "ConfirmDialog");
  assert.ok(dialog);
  assert.equal(dialog!.props.open, true);
  const text = JSON.stringify(dialog!.props.children);
  assert.ok(text.includes("删除调用正文和网页缓存"));
  assert.ok(!text.includes("清除缓存和调用记录"));
  dialog!.props.onConfirm();
  await f.flush();
  const cleanups = f.requests.filter((request) => request.url.endsWith("/settings/storage/cleanup"));
  assert.equal(cleanups.length, 1);
  assert.equal(cleanups[0].init.method, "POST");
  assert.equal(cleanups[0].init.body, undefined);
  assert.deepEqual(f.messages, ["缓存已清理，释放 20 B"]);
  assert.equal(f.refreshes(), 1);
});

async function noticeFixture({ native = true, result = null as any, reject = false } = {}) {
  const messages: string[] = [];
  const counters = { takes: 0, refreshes: 0 };
  const effects: Array<() => void> = [];
  const { formatBytes } = await load("features/settings/formatBytes.ts", {});
  const mocks: Record<string, any> = {
    react: {
      useEffect(effect: () => void) { effects.push(effect); },
      useRef: (initial: any) => ({ current: initial }),
    },
    "react-router-dom": { HashRouter: "HashRouter", Navigate: "Navigate", Route: "Route", Routes: "Routes" },
    "./shared/ui/Tooltip": { TooltipProvider: "TooltipProvider" },
    "./shared/ui/MessageProvider": { MessageProvider: "MessageProvider" },
    "./shared/ui/message": { useMessage: () => (text: string) => messages.push(text) },
    "./shell/AppFrame": { AppFrame: "AppFrame" },
    "./shell/AppLayout": { AppLayout: "AppLayout" },
    "./shell/AccessTokenGate": { AccessTokenGate: "AccessTokenGate" },
    "./features/calls/CallsPage": { CallsPage: "CallsPage" },
    "./features/calls/CallDetailsPage": { CallDetailsPage: "CallDetailsPage" },
    "./features/models/CursorSettingsPage": { CursorSettingsPage: "CursorSettingsPage" },
    "./features/home/HomePage": { HomePage: "HomePage" },
    "./features/plugins/PluginManagementPage": { PluginManagementPage: "PluginManagementPage" },
    "./features/settings/SettingsPage": { SettingsPage: "SettingsPage" },
    "./features/settings/formatBytes": { formatBytes },
    "./shared/api": {
      api: {
        takeStorageResetResult: async () => {
          counters.takes += 1;
          if (reject) throw new Error("result read failed");
          return result;
        },
      },
    },
    "./shared/native/appLifecycle": { hasNativeAppLifecycle: () => native },
    "./shared/store/appStore": {
      appStore: { refresh: async () => { counters.refreshes += 1; } },
      useAppStore: () => ({ error: null }),
    },
  };
  const { StorageResetNotice } = await load("App.tsx", mocks, {
    t: translate,
    window: { location: { protocol: "http:", hostname: "127.0.0.1", port: "" } },
  });
  StorageResetNotice();
  effects.splice(0).forEach((effect) => effect());
  for (let round = 0; round < 5; round++) await new Promise<void>((resolve) => setImmediate(resolve));
  return { messages, ...counters };
}

test("a completed reset reports freed space once and refreshes the app", async () => {
  const result = await noticeFixture({ result: { status: "succeeded", message: null, freed_bytes: 1_048_576 } });
  assert.deepEqual(result.messages, ["完整清空完成，释放 1.0 MB"]);
  assert.equal(result.takes, 1, "the result is read once, not polled");
  assert.equal(result.refreshes, 1);
});

test("a failed reset reports its message and refreshes the app", async () => {
  const result = await noticeFixture({ result: { status: "failed", message: "维护未完成", freed_bytes: 0 } });
  assert.deepEqual(result.messages, ["维护未完成"]);
  assert.equal(result.refreshes, 1);
});

test("no reset result stays silent", async () => {
  const result = await noticeFixture({ result: null });
  assert.deepEqual(result.messages, []);
  assert.equal(result.refreshes, 0);
  assert.equal(result.takes, 1);
});

test("web builds never read a desktop reset result", async () => {
  const result = await noticeFixture({ native: false, result: { status: "succeeded", message: null, freed_bytes: 1 } });
  assert.equal(result.takes, 0);
  assert.deepEqual(result.messages, []);
  assert.equal(result.refreshes, 0);
});

test("an unreadable reset result is reported without a success message", async () => {
  const result = await noticeFixture({ reject: true });
  assert.deepEqual(result.messages, ["result read failed"]);
  assert.equal(result.refreshes, 0);
});