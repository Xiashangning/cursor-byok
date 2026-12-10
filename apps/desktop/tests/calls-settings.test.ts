import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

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
  const invokes: string[] = [];
  const messages: string[] = [];
  const state = { locale: "zh-CN", resetFailure: false };
  let refreshes = 0;
  let resetGate: Promise<void> | undefined;
  let releaseReset: (() => void) | undefined;
  const inflight = new Set<Promise<unknown>>();

  const apiModule = await load("shared/api.ts", {
    "@tauri-apps/api/core": { invoke: async (command: string) => { invokes.push(command); }, isTauri: () => false },
    "./native/externalUrl": {
      openExternalUrl: async () => {},
      reserveExternalUrl: () => ({ navigate: async () => {}, close() {} }),
    },
    "./store/appStore": { appStore: { setAccessTokenRequired() {} } },
  }, {
    t: translate,
    window: {
      location: { protocol: "http:", hostname: "127.0.0.1", port: "" },
      ...(native ? { __TAURI_INTERNALS__: {} } : {}),
    },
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
    requests, invokes, messages, resetRequests, modal, button, tree: () => tree, render, flush,
    refreshes: () => refreshes,
    failReset(value: boolean) { state.resetFailure = value; },
    setLocale(locale: string) { state.locale = locale; render(); },
    pauseReset() { resetGate = new Promise<void>((resolve) => { releaseReset = resolve; }); },
    resumeReset() { releaseReset?.(); resetGate = undefined; },
    openReset() { button("完整清理").props.onClick(); render(); },
    typeReset(value: string) {
      const input = find(modal().props.children, (node) => node.type === "input");
      assert.ok(input);
      input!.props.onChange({ target: { value } });
      render();
    },
    submitReset() { modal().props.onSubmit(); render(); },
  };
}

test("web builds disable the full reset without any request", async () => {
  const f = await storageFixture({ native: false });
  assert.equal(f.button("完整清理").props.disabled, true);
  assert.equal(f.resetRequests().length, 0);
  assert.deepEqual(f.invokes, []);
});

test("Chinese full reset requires the exact word before sending one POST", async () => {
  const f = await storageFixture();
  assert.equal(f.button("完整清理").props.disabled, false);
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

test("English full reset accepts DELETE case-insensitively and rejects the Chinese word", async () => {
  const f = await storageFixture();
  f.setLocale("en-US");
  f.openReset();
  f.typeReset("delete");
  assert.equal(f.modal().props.submitDisabled, false);
  f.typeReset("  Delete  ");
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
  dialog!.props.onConfirm();
  await f.flush();
  const cleanups = f.requests.filter((request) => request.url.endsWith("/settings/storage/cleanup"));
  assert.equal(cleanups.length, 1);
  assert.equal(cleanups[0].init.method, "POST");
  assert.equal(cleanups[0].init.body, undefined);
  assert.equal(f.messages.length, 1);
  assert.ok(f.messages[0].includes("20 B"), "the toast reports the freed bytes");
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
  assert.equal(result.messages.length, 1);
  assert.ok(result.messages[0].includes("1.0 MB"), "the notice reports the freed bytes");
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