import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Compile production NetworkSettings, appStore and api; mock presentation/hook
// scheduling and the HTTP peer only. These verify actions and wire payloads,
// not DOM layout, focus or a running native proxy.
type Node = { type: string; props: Record<string, any> };
const compiled = new Map<string, Promise<string>>();
async function load(path: string, mocks: Record<string, any>, globals: Record<string, any> = {}) {
  const entry = fileURLToPath(new URL(`../src/${path}`, import.meta.url));
  if (!compiled.has(entry)) compiled.set(entry, (async () => {
    const result = await build({
      configFile: false, logLevel: "silent",
      build: { write: false, minify: false, lib: { entry, formats: ["cjs"], fileName: "settings-ports" }, rollupOptions: { external: (id) => id !== entry } },
    });
    const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
    const code = output.output.find((item) => item.type === "chunk")?.code;
    assert.ok(code);
    return code;
  })());
  const module = { exports: {} as any };
  runInNewContext(await compiled.get(entry)!, {
    module, exports: module.exports, t: (text: string) => text,
    console, Error,
    window: { location: { protocol: "http:", hostname: "127.0.0.1" } },
    ...globals,
    require: (id: string) => {
      if (id in mocks) return mocks[id];
      if (id === "react/jsx-runtime") return {
        jsx: (type: string, props: any) => ({ type, props }),
        jsxs: (type: string, props: any) => ({ type, props }), Fragment: "Fragment",
      };
      // Presentation children stay as named nodes so the assertions can read the
      // props NetworkSettings passes. Every other module id must be declared by
      // the test: an unknown import fails loudly instead of rendering a string.
      if (id.startsWith("../assets/") || id.startsWith("../../assets/")) return id;
      const leaves: Record<string, Record<string, string>> = {
        "./AccessTokenSettingsCard": { AccessTokenSettingsCard: "AccessTokenSettingsCard" },
        "./AppApiSettingsCard": { AppApiSettingsCard: "AppApiSettingsCard" },
        "./ProxySettingsCard": { ProxySettingsCard: "ProxySettingsCard" },
        "../../shared/ui/Button": { Button: "Button" },
        "../../shared/ui/FormControls": { FormField: "FormField", TextInput: "TextInput" },
        "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
      };
      if (id in leaves) return leaves[id];
      if (id === "@tauri-apps/api/core") {
        return { invoke: () => { throw new Error("native invoke is not available in this test"); }, isTauri: () => false };
      }
      if (id === "./native/externalUrl") {
        return { openExternalUrl: async () => {}, reserveExternalUrl: () => ({ navigate: async () => {}, close() {} }) };
      }
      if (id.endsWith(".scss")) return {};
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

async function fixture(initial: { service_port_fixed?: boolean; service_port?: number; proxy_port?: number } = {}, runtimePort = "", panel = false) {
  let open = false;
  let tab = { mode: "custom", address: "https://initial.tab.example" };
  const writes: unknown[] = [];
  let ports = { proxy_port: 41001, service_port: 41002, ...initial };
  let proxy = { mode: "default", address: "", auth_enabled: false, username: "", has_password: false };
  let failure = false;
  let release: (() => void) | undefined;
  let gate: Promise<void> | undefined;
  let settingsReadGate: Promise<void> | undefined;
  let releaseSettingsRead: (() => void) | undefined;
  const requests: { method: string; body: Record<string, number> }[] = [];
  const messages: string[] = [];
  // Every fake request is tracked, so `flush()` waits for real work instead of
  // a fixed number of microtask ticks that silently under-drains.
  const inflight = new Set<Promise<unknown>>();
  const globals = {
    fetch: (url: string, init: RequestInit) => {
      const call = (async () => {
        if (url === "/__byok-api__/api/settings/tab") {
          if (init.method === "PUT") {
            tab = JSON.parse(String(init.body));
            writes.push(tab);
          }
          const snapshot = { ...tab };
          if (init.method !== "PUT" && settingsReadGate) await settingsReadGate;
          return { ok: true, status: 200, json: async () => snapshot };
        }
        if (url === "/__byok-api__/api/settings/proxy") {
          if (init.method === "PUT") {
            const body = JSON.parse(String(init.body));
            writes.push(body);
            const { password, ...input } = body;
            proxy = {
              ...proxy,
              ...input,
              has_password: password === undefined ? proxy.has_password : Boolean(password),
            };
            return { ok: true, status: 200, json: async () => ({ ...proxy }) };
          }
          if (settingsReadGate) await settingsReadGate;
          return { ok: true, status: 200, json: async () => ({ ...proxy }) };
        }
        assert.equal(url, "/__byok-api__/api/settings/ports");
        const body = JSON.parse(String(init.body));
        requests.push({ method: init.method!, body });
        if (gate) await gate;
        if (failure) return { ok: false, status: 500, text: async () => "port write failed" };
        ports = { ...ports, ...body };
        return { ok: true, status: 200, json: async () => ({ ...ports }) };
      })();
      inflight.add(call);
      call.finally(() => inflight.delete(call));
      return call;
    },
  };
  const apiModule = await load("shared/api.ts", { "./store/appStore": { appStore: { setAccessTokenRequired() {} } } }, globals);
  const storeModule = await load("shared/store/appStore.ts", {
    "../api": apiModule,
    "../settings/desktopSettings": {
      readDesktopSettings: async () => {
        throw new Error("desktop settings unavailable");
      },
      updateDesktopSettings: async () => ({}),
    },
    "../theme/theme": { appliedTheme: () => "default-dark", isThemeId: () => false },
    react: { useSyncExternalStore: (_subscribe: any, snapshot: () => any) => snapshot() },
  });
  const { appStore } = storeModule;
  await appStore.updatePorts(ports);
  requests.length = 0;

  const slots: any[] = [];
  let cursor = 0;
  let component: () => Node;
  let tree: Node;
  const effects: { index: number; setup: () => void | (() => void) }[] = [];
  const effectCleanups = new Map<number, () => void>();
  const hooks = {
    useState(initial: any) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = initial;
      return [slots[index], (value: any) => { slots[index] = typeof value === "function" ? value(slots[index]) : value; }];
    },
    useRef(initial: any) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = { current: initial };
      return slots[index];
    },
    useEffect(setup: () => void | (() => void), deps: any[]) {
      const index = cursor++;
      if (index in slots && deps.every((value, i) => Object.is(value, slots[index][i]))) return;
      slots[index] = deps;
      effects.push({ index, setup });
    },
  };
  const { NetworkSettings } = await load("features/settings/NetworkSettings.tsx", {
    react: hooks,
    "../../shared/store/appStore": { ...storeModule, useAppStore: () => appStore.getSnapshot() },
    "../../shared/api": apiModule,
    "../../shared/ui/message": { useMessage: () => (text: string) => messages.push(text) },
  }, {
    window: { location: { protocol: "http:", hostname: "127.0.0.1", port: runtimePort } },
  });
  component = NetworkSettings;
  if (panel) {
    const { CursorSettingsPanel } = await load("features/models/CursorSettingsPanel.tsx", {
      react: hooks, "../../shared/api": apiModule,
      "../../shared/ui/message": { useMessage: () => (text: string) => messages.push(text) },
      "../../shared/ui/Modal": { Modal: "Modal" },
      "./CursorTabSettingsCard": { CursorTabSettingsCard: "CursorTabSettingsCard" },
      "./CursorCleanupCard": { CursorCleanupCard: "CursorCleanupCard" },
    });
    component = () => CursorSettingsPanel({ open, onClose() {} });
  }
  function render() {
    cursor = 0;
    tree = component();
    for (const { index, setup } of effects.splice(0)) {
      effectCleanups.get(index)?.();
      const cleanup = setup();
      if (typeof cleanup === "function") effectCleanups.set(index, cleanup);
      else effectCleanups.delete(index);
    }
  }
  function hide() {
    // Activity preserves state slots but destroys effects. Removing only the
    // dependency slots makes the next render activate the real effects again.
    for (const [index, cleanup] of effectCleanups) {
      cleanup();
      delete slots[index];
    }
    effectCleanups.clear();
  }
  function find(value: any, predicate: (node: Node) => boolean): Node | undefined {
    if (!value || typeof value !== "object") return;
    if (value.props && predicate(value)) return value;
    for (const child of Object.values(value)) { const result = find(child, predicate); if (result) return result; }
  }
  function card() {
    const result = find(tree, (node) => node.type === "TitledCard" && node.props.title === "端口设置");
    assert.ok(result);
    return result;
  }
  function button(text: string) {
    const result = find(card(), (node) => node.props.children === text);
    assert.ok(result, `missing port button: ${text}`);
    return result;
  }
  function input(field: "proxy_port" | "service_port") {
    const parent = find(card(), (node) => node.type === "FormField" && node.props.label === (field === "proxy_port" ? "代理端口" : "服务端口"));
    assert.ok(parent);
    return parent.props.children as Node;
  }
  function appApiServicePort(): number {
    const result = find(tree, (node) => node.type === "AppApiSettingsCard");
    assert.ok(result, "missing AppApiSettingsCard");
    return result.props.servicePort;
  }
  function settingsCard(type: "ProxySettingsCard" | "CursorTabSettingsCard") {
    const result = find(tree, (node) => node.type === type);
    assert.ok(result, `missing ${type}`);
    return result;
  }
  // A macrotask boundary runs only after the microtask queue is empty, so this
// drains every continuation without a fixed tick count or a wall-clock wait.
  const drain = () => new Promise<void>((resolve) => setImmediate(resolve));
  async function flush() {
    for (let round = 0; round < 20; round++) {
      if (inflight.size) await Promise.allSettled([...inflight]);
      await drain();
      render();
      if (!inflight.size) return;
    }
    throw new Error("settings requests did not settle");
  }
  render();
  return {
    requests, messages, appStore, render, find, input, button, flush, appApiServicePort, settingsCard, hide,
    edit() { button("编辑").props.onClick(); render(); },
    change(field: "proxy_port" | "service_port", value: string) { input(field).props.onChange({ target: { value } }); render(); },
    async save() { button("保存").props.onClick(); await flush(); },
    async external(patch: Record<string, number>) { await appStore.updatePorts(patch); requests.length = 0; render(); },
    remote(patch: Record<string, number>) { ports = { ...ports, ...patch }; },
    writes,
    setOpen(value: boolean) { open = value; render(); },
    remoteTab(address: string) { tab = { mode: "custom", address }; },
    remoteProxy(patch: Record<string, unknown>) { proxy = { ...proxy, ...patch }; },
    fail(value: boolean) { failure = value; },
    pause() { gate = new Promise<void>((resolve) => { release = resolve; }); },
    resume() { release?.(); gate = undefined; },
    pauseSettingsReads() {
      settingsReadGate = new Promise<void>((resolve) => { releaseSettingsRead = resolve; });
    },
    resumeSettingsReads() {
      releaseSettingsRead?.();
      settingsReadGate = undefined;
    },
  };
}

for (const field of ["proxy_port", "service_port"] as const) {
  test(`production UI/store/API sends only edited ${field} after external refresh`, async () => {
    const f = await fixture();
    const other = field === "proxy_port" ? "service_port" : "proxy_port";
    f.edit();
    f.change(field, "42002");
    await f.external({ [other]: 43001 });
    assert.equal(f.input(field).props.value, "42002");
    assert.equal(f.input(other).props.value, "43001");
    await f.save();
    assert.deepEqual(f.requests, [{ method: "PATCH", body: { [field]: 42002 } }]);
    assert.equal(f.appStore.getSnapshot().ports[other], 43001);
    assert.equal(f.appStore.getSnapshot().ports[field], 42002);
    f.edit();
    assert.equal(f.button("保存").props.disabled, true);
    await f.save();
    assert.equal(f.requests.length, 1);
  });
}

test("stale UI snapshot never sends the unseen runtime port", async () => {
  const f = await fixture(); f.edit(); f.change("service_port", "42002");
  f.remote({ proxy_port: 43001 });
  assert.equal(f.appStore.getSnapshot().ports.proxy_port, 41001);
  await f.save();
  assert.deepEqual(f.requests, [{ method: "PATCH", body: { service_port: 42002 } }]);
  assert.equal(f.appStore.getSnapshot().ports.proxy_port, 43001);
  assert.equal(f.appStore.getSnapshot().ports.service_port, 42002);
});

test("both touched fields are explicit; zero survives and reverting remains explicit", async () => {
  const f = await fixture();
  f.edit();
  f.change("proxy_port", "0");
  f.change("service_port", "65535");
  f.change("service_port", "41002");
  await f.save();
  assert.deepEqual(f.requests, [{ method: "PATCH", body: { proxy_port: 0, service_port: 41002 } }]);
  assert.equal(f.appStore.getSnapshot().ports.proxy_port, 0);
});

test("cancelled and successful edits clear drafts; failed saves retain them for retry", async () => {
  const f = await fixture();
  f.edit();
  f.change("service_port", "42002");
  f.button("取消").props.onClick(); f.render(); f.edit();
  assert.equal(f.input("service_port").props.value, "41002");
  assert.equal(f.button("保存").props.disabled, true);
  f.change("proxy_port", "43001");
  f.fail(true); await f.save();
  assert.equal(f.input("proxy_port").props.value, "43001");
  assert.equal(f.appStore.getSnapshot().error, "port write failed");
  assert.equal(f.appStore.getSnapshot().ports.proxy_port, 41001);
  f.fail(false); await f.save();
  assert.deepEqual(f.requests.map((request) => request.body), [{ proxy_port: 43001 }, { proxy_port: 43001 }]);
  f.edit();
  assert.equal(f.input("proxy_port").props.value, "43001");
  assert.equal(f.button("保存").props.disabled, true);
});

test("empty or invalid edits never call the API", async () => {
  const f = await fixture(); f.edit();
  assert.equal(f.button("保存").props.disabled, true);
  await f.save();
  for (const value of ["", " ", "-1", "65536", "1.5", "NaN"]) {
    f.change("service_port", value); await f.save();
    assert.equal(f.input("service_port").props.value, value);
  }
  assert.deepEqual(f.requests, []);
});

test("inputs and actions are disabled during the active save", async () => {
  const f = await fixture(); f.edit(); f.change("service_port", "42002");
  f.pause(); f.button("保存").props.onClick(); f.render();
  assert.equal(f.input("proxy_port").props.disabled, true);
  assert.equal(f.input("service_port").props.disabled, true);
  assert.equal(f.button("取消").props.disabled, true);
  assert.equal(f.button("保存中…").props.disabled, true);
  f.resume(); await f.flush();
  assert.deepEqual(f.requests, [{ method: "PATCH", body: { service_port: 42002 } }]);
  assert.equal(f.appStore.getSnapshot().ports.service_port, 42002);
});

test("fixed service port is read-only and never sent", async () => {
  const f = await fixture({ service_port_fixed: true });
  f.edit();
  assert.equal(f.input("service_port").props.disabled, true);
  f.change("proxy_port", "43001");
  await f.save();
  assert.deepEqual(f.requests, [{ method: "PATCH", body: { proxy_port: 43001 } }]);
  assert.equal(f.appStore.getSnapshot().ports.service_port, 41002);
  assert.equal(f.appStore.getSnapshot().ports.service_port_fixed, true);
  f.edit();
  assert.equal(f.input("service_port").props.value, "41002");
});

test("zero service port is rejected locally without a request", async () => {
  const f = await fixture();
  f.edit();
  f.change("service_port", "0");
  await f.save();
  assert.deepEqual(f.requests, []);
  assert.equal(f.messages.length, 1, "the UI reports the rejection");
  assert.equal(f.input("service_port").props.value, "0");
});

test("saved zero service port uses the running window port for the app API address", async () => {
  const f = await fixture({ service_port: 0 }, "43210");
  assert.equal(f.appStore.getSnapshot().ports.service_port, 0);
  assert.equal(f.appApiServicePort(), 43210);
});

test("proxy reactivation preserves dirty credentials; cancel, save and clean reload clear plaintext", async () => {
  const f = await fixture();
  const proxy = () => f.settingsCard("ProxySettingsCard").props;
  await f.flush();
  const remote = { mode: "custom", address: "http://server.proxy:8080", auth_enabled: true, username: "server-user" };
  const draft = { ...remote, address: "http://draft.proxy:7890", username: "draft-user", password: "draft-secret" };
  proxy().onEdit(); f.render();
  proxy().onDraftChange(draft); f.render();
  f.pauseSettingsReads(); f.hide(); f.render();
  f.remoteProxy({ ...remote, has_password: true });
  f.resumeSettingsReads(); await f.flush();
  assert.deepEqual({ ...proxy().draft }, draft);
  assert.deepEqual({ ...proxy().settings }, { ...remote, has_password: true });
  proxy().onCancel(); f.render();
  assert.equal(proxy().editing, false);
  assert.deepEqual({ ...proxy().draft }, { ...remote, password: "" });
  assert.deepEqual(f.writes, []);

  proxy().onEdit(); f.render();
  proxy().onDraftChange(draft); f.render();
  proxy().onSave(); await f.flush();
  assert.deepEqual(f.writes, [draft]);
  const saved = { ...remote, address: draft.address, username: draft.username };
  assert.equal(proxy().editing, false);
  assert.deepEqual({ ...proxy().settings }, { ...saved, has_password: true });
  assert.deepEqual({ ...proxy().draft }, { ...saved, password: "" });
  f.remoteProxy(remote); f.hide(); f.render(); await f.flush();
  assert.deepEqual({ ...proxy().draft }, { ...remote, password: "" });
});

test("TAB reopen preserves dirty input, cancel restores latest GET, save sends trimmed PUT", async () => {
  const f = await fixture({}, "", true);
  const tab = () => f.settingsCard("CursorTabSettingsCard").props;
  const initial = { mode: "custom", address: "https://initial.tab.example" };
  const draft = { mode: "custom", address: " https://edited.tab.example " };
  const latest = { mode: "custom", address: "https://latest.tab.example" };
  f.setOpen(true); await f.flush();
  assert.deepEqual({ ...tab().draft }, initial);
  tab().onEdit(); f.render();
  tab().onDraftChange(draft); f.render();
  f.setOpen(false); f.remoteTab(latest.address); f.pauseSettingsReads(); f.setOpen(true);
  f.resumeSettingsReads(); await f.flush();
  assert.deepEqual({ ...tab().draft }, draft);
  assert.deepEqual({ ...tab().settings }, latest);
  tab().onCancel(); f.render();
  assert.equal(tab().editing, false);
  assert.deepEqual({ ...tab().draft }, latest);
  assert.deepEqual(f.writes, []);

  tab().onEdit(); f.render();
  tab().onDraftChange(draft); f.render();
  tab().onSave(); await f.flush();
  const saved = { mode: "custom", address: "https://edited.tab.example" };
  assert.deepEqual(f.writes, [saved]);
  assert.equal(tab().editing, false);
  assert.deepEqual({ ...tab().draft }, saved);
  f.remoteTab(initial.address); f.setOpen(false); f.setOpen(true); await f.flush();
  assert.deepEqual({ ...tab().draft }, initial);
});

test("a TAB GET delivered after a successful PUT cannot replace saved settings or draft", async () => {
  const f = await fixture({}, "", true);
  const tab = () => f.settingsCard("CursorTabSettingsCard").props;
  const { CursorTabSettingsCard } = await load("features/models/CursorTabSettingsCard.tsx", {
    "../../shared/ui/Select": { Select: "Select" },
  });
  f.setOpen(true); await f.flush();
  assert.equal(tab().settings.address, "https://initial.tab.example");
  f.setOpen(false); f.pauseSettingsReads(); f.setOpen(true);
  const edit = CursorTabSettingsCard(tab()).props.action;
  assert.equal(edit.props.children, "编辑");
  assert.equal(edit.props.disabled, false);
  const saved = { mode: "custom", address: "https://saved.tab.example" };
  edit.props.onClick(); f.render();
  tab().onDraftChange(saved); f.render();
  tab().onSave();
  await new Promise<void>((resolve) => setImmediate(resolve));
  f.render();
  assert.equal(tab().editing, false);
  assert.deepEqual({ ...tab().settings }, saved);
  f.resumeSettingsReads(); await f.flush();
  assert.ok(f.find(CursorTabSettingsCard(tab()), node => node.type === "span" && node.props.children === saved.address), "read mode displays the saved address");
  assert.deepEqual({ ...tab().settings }, saved);
  assert.deepEqual({ ...tab().draft }, saved);
});
