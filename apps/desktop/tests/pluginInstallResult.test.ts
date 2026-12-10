import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import type { PluginInstallResult } from "../src/shared/api";

// Enforce the existing server contract: Installed always serializes this field.
const installedResponse: Extract<PluginInstallResult, { status: "installed" }> = { status: "installed", id: "dev.test", name: "Test", replaced: false, modelSyncError: null };
// @ts-expect-error Installed must not silently omit modelSyncError.
const missingSyncResult: PluginInstallResult = { status: "installed", id: "dev.test", name: "Test", replaced: false };
void missingSyncResult;

type VNode = { type: any; props: Record<string, any> };
const compiled = new Map<string, Promise<string>>();
async function load(path: string, mocks: Record<string, any>, hooks: Record<string, any>, locale = "zh-CN") {
  const entry = fileURLToPath(new URL(`../src/${path}`, import.meta.url));
  if (!compiled.has(entry)) compiled.set(entry, (async () => {
    const result = await build({ configFile: false, logLevel: "silent", build: {
      write: false, minify: false, lib: { entry, formats: ["cjs"], fileName: "plugin-install" },
      rollupOptions: { external: (id) => id !== entry },
    } });
    const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
    const code = output.output.find((item) => item.type === "chunk")?.code;
    assert.ok(code);
    return code;
  })());
  const messages = JSON.parse(readFileSync(new URL(`../src/i18n/locales/${locale}.json`, import.meta.url), "utf8"));
  const module = { exports: {} as any };
  runInNewContext(await compiled.get(entry)!, {
    module, exports: module.exports, Error, console, window: new EventTarget(),
    t: (source: string, params: Record<string, unknown> = {}) => {
      const id = createHash("sha256").update(source).digest("hex").slice(0, 16);
      assert.ok(messages[id], `missing ${locale} translation: ${source}`);
      return messages[id].replace(/\{(\w+)\}/g, (_: string, key: string) => String(params[key]));
    },
    require: (id: string) => {
      if (id in mocks) return mocks[id];
      if (id === "react") return hooks;
      if (id === "react/jsx-runtime") return {
        jsx: (type: any, props: any) => ({ type, props }), jsxs: (type: any, props: any) => ({ type, props }), Fragment: "Fragment",
      };
      // Reviewable leaf stubs: assertions read these component names and their
      // props, never their rendered internals.
      const leaves: Record<string, Record<string, any>> = {
        "../theme/theme": { isThemeId: () => false },
        "../../shell/layout/PageContent": { PageContent: "PageContent" },
        "../../shell/PageActions": { PageActions: "PageActions" },
        "../../shared/ui/ActionMenu": { ActionMenu: "ActionMenu" },
        "../../shared/ui/Badge": { Badge: "Badge", StateBadge: "StateBadge" },
        "../../shared/ui/Button": { Button: "Button" },
        "../../shared/ui/EmptyState": { EmptyState: "EmptyState" },
        "../../shared/ui/Card": { Card: "Card" },
        "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
        "../../shared/ui/FormControls": { FormField: "FormField", TextInput: "TextInput" },
        "../../shared/ui/Icon": { Icon: "Icon" },
        "../../shared/ui/icons": { addIcon: "addIcon", refreshIcon: "refreshIcon", trashIcon: "trashIcon" },
        "../../shared/ui/Modal": { Modal: "Modal" },
        "../../shared/ui/Switch": { Switch: "Switch" },
        "../../shared/ui/TooltipTrigger": { TooltipTrigger: "TooltipTrigger" },
        "../../shared/ui/TruncatedButton": { TruncatedButton: "TruncatedButton" },
        "../../shared/virtual/ScrollableContent": { ScrollableContent: "ScrollableContent" },
        "./PluginResourcePanels": { PluginAddPanel: "PluginAddPanel", PluginSettingsPanel: "PluginSettingsPanel" },
        "../../shared/utils/numberFormat": { formatInteger: (value: number) => String(Math.round(value)) },
      };
      if (id in leaves) return leaves[id];
      if (id.endsWith(".scss")) return new Proxy({}, { get: (_t, key) => String(key) });
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

// Execute compiled production component handlers. Only hook scheduling and
// presentation children are replaced; this does not claim browser/layout tests.
function harness() {
  const slots: any[] = [];
  let cursor = 0;
  let renderComponent: () => VNode;
  let tree: VNode;
  const hooks = {
    useState(initial: any) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = typeof initial === "function" ? initial() : initial;
      return [slots[index], (value: any) => { slots[index] = typeof value === "function" ? value(slots[index]) : value; }];
    },
    useRef(initial: any) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = { current: initial };
      return slots[index];
    },
    useEffect() { cursor++; },
  };
  const render = () => { cursor = 0; tree = renderComponent(); return tree; };
  return {
    hooks, render,
    mount(component: () => VNode) { renderComponent = component; return render(); },
    async flush() {
      // A macrotask boundary runs only after the microtask queue is empty, so
      // the drain does not depend on a fixed tick count.
      await new Promise<void>((resolve) => setImmediate(resolve));
      return render();
    },
    node(type: string, predicate: (node: VNode) => boolean = () => true): VNode {
      function find(value: any): VNode | undefined {
        if (!value || typeof value !== "object") return;
        if ((typeof value.type === "function" ? value.type.name : value.type) === type && predicate(value)) return value;
        for (const child of Object.values(value)) { const found = find(child); if (found) return found; }
      }
      const found = find(tree);
      assert.ok(found, `missing ${type}`);
      return found;
    },
    text: () => JSON.stringify(tree),
  };
}

async function fixture(locale = "zh-CN", replacing = false) {
  const messages: string[] = [];
  const installs: [string, boolean][] = [];
  const syncs: [string, string][] = [];
  const plugin = { id: "dev.test", name: "Test", providers: [{ id: "provider", displayName: "Provider", providerType: "openai", configured: false, hasModels: true, models: [] }], resources: [] };
  let saved = replacing;
  let result: PluginInstallResult = { ...installedResponse, replaced: replacing };
  let installError: Error | null = null;
  let refreshError = false;
  let syncError = false;
  let pickedPath: string | null = "/plugin with spaces";
  const api = {
    pickPluginDirectory: async () => pickedPath,
    installPlugin: async (path: string, replace: boolean): Promise<PluginInstallResult> => {
      installs.push([path, replace]);
      if (installError) throw installError;
      if (replacing && !replace) return { status: "exists", id: plugin.id, name: plugin.name };
      saved = true;
      return result;
    },
    plugins: async () => { if (refreshError) throw new Error("refresh failed"); return saved ? [plugin] : []; },
    pluginRuntime: async () => ({ state: "ready" }),
    disabledPluginModels: async () => [], disabledPluginAccounts: async () => [],
    syncPluginModels: async (pluginId: string, providerId: string) => {
      syncs.push([pluginId, providerId]);
      if (syncError) throw new Error("sync retry failed");
      return { models: 1 };
    },
  };
  const { appStore } = await load("shared/store/appStore.ts", {
    "../api": {
      api,
      disabledStateEpochs: () => ({ models: 0, accounts: 0 }),
      updateCachedDisabledStates: () => {},
    },
    "../settings/desktopSettings": {
      readDesktopSettings: async () => {
        throw new Error("desktop settings unavailable");
      },
      updateDesktopSettings: async () => ({}),
    },
    "../theme/theme": { appliedTheme: () => "default-dark", isThemeId: () => false },
  }, {}, locale);
  await appStore.refreshPluginRuntime();
  await appStore.refreshPlugins();
  const mocks = {
    "../../shared/api": { api, pluginText: (value: string) => value, getDisabledPluginModelIds: () => new Set() },
    "../../shared/store/appStore": { appStore, useAppStore: () => appStore.getSnapshot() },
    "../../shared/ui/message": { useMessage: () => (message: string) => messages.push(message) },
    "../../i18n/store": { useI18n: () => ({ locale }) },
  };
  const page = harness();
  const { PluginManagementPage } = await load("features/plugins/PluginManagementPage.tsx", mocks, page.hooks, locale);
  page.mount(PluginManagementPage);
  return {
    page, appStore, messages, installs, syncs,
    set result(value: PluginInstallResult) { result = value; },
    set installError(value: Error) { installError = value; },
    set refreshError(value: boolean) { refreshError = value; },
    set pickedPath(value: string | null) { pickedPath = value; },
    set syncError(value: boolean) { syncError = value; },
    async choose() { page.node("button", (node) => node.props["aria-label"] === (locale === "en-US" ? "Add plugin" : "添加插件")).props.onClick(); await page.flush(); },
    async confirm() { page.node("ConfirmDialog").props.onConfirm(); await page.flush(); },
    async settings() {
      const panel = page.node("PluginSettingsPanel");
      const settings = harness();
      const module = await load("features/plugins/PluginResourcePanels.tsx", mocks, settings.hooks, locale);
      settings.mount(() => module.PluginSettingsPanel(panel.props));
      return settings;
    },
  };
}

for (const locale of ["zh-CN", "en-US"]) {
  for (const replacing of [false, true]) {
    test(`plugin install ${locale}, replace=${replacing}: partial success preserves error and retries models without reinstall`, async () => {
      const f = await fixture(locale, replacing);
      f.result = { ...installedResponse, replaced: replacing, modelSyncError: "provider: catalog unavailable" };
      await f.choose();
      if (replacing) {
        assert.equal(f.page.node("ConfirmDialog").props.open, true);
        assert.equal(f.messages.length, 0);
        await f.confirm();
      }
      assert.equal(f.messages.length, 1);
      assert.ok(f.messages[0].includes("provider: catalog unavailable"));
      assert.equal(f.page.node("ConfirmDialog").props.open, false);
      assert.match(f.page.text(), /provider: catalog unavailable/);
      assert.equal(f.page.node("PluginSettingsPanel").props.plugin.id, "dev.test", "unconfigured plugin with no accounts must still expose sync");
      const modal = () => f.page.node("Modal");
      assert.equal(modal().props.open, true);
      modal().props.onClose(); f.page.render();
      assert.equal(modal().props.open, false);
      // Persistent partial-success action reopens the existing settings panel.
      const warning = f.page.node("EmptyState", (node) => node.props.alert === true);
      assert.match(JSON.stringify(warning), /catalog unavailable/);
      f.page.node("Button", (node) => node.props.children === (locale === "en-US" ? "Sync models" : "同步模型")).props.onClick();
      await f.page.flush();
      assert.equal(modal().props.open, true);
      const settings = await f.settings();
      f.syncError = true;
      settings.node("ProviderRow").props.onSync(); await settings.flush();
      assert.match(settings.text(), /sync retry failed/);
      f.syncError = false;
      settings.node("ProviderRow").props.onSync(); await settings.flush();
      assert.doesNotMatch(settings.text(), /sync retry failed/);
      assert.deepEqual(f.syncs, [["dev.test", "provider"], ["dev.test", "provider"]]);
      assert.deepEqual(f.installs, replacing ? [["/plugin with spaces", false], ["/plugin with spaces", true]] : [["/plugin with spaces", false]]);
    });

    test(`plugin install ${locale}, replace=${replacing}: normal success does not report a sync error`, async () => {
      const f = await fixture(locale, replacing);
      await f.choose(); if (replacing) await f.confirm();
      assert.equal(f.messages.length, 1);
      assert.equal(f.page.node("ConfirmDialog").props.open, false);
      assert.doesNotMatch(f.page.text(), /install-model-sync-error/);
      assert.equal(f.syncs.length, 0);
    });
  }
}

for (const replacing of [false, true]) {
  test(`plugin install replace=${replacing}: refresh failure cannot turn installed+sync-error into install failure`, async () => {
    const f = await fixture("zh-CN", replacing);
    f.result = { ...installedResponse, replaced: replacing, modelSyncError: "initial model sync failed" };
    if (replacing) { await f.choose(); f.refreshError = true; await f.confirm(); }
    else { f.refreshError = true; await f.choose(); }
    assert.equal(f.page.node("ConfirmDialog").props.open, false);
    assert.equal(f.messages.length, 1);
    assert.ok(f.messages[0].includes("initial model sync failed"));
    assert.equal(f.appStore.getSnapshot().error, "refresh failed");
    assert.match(f.page.text(), /initial model sync failed/);
    const installCount = f.installs.length;
    f.refreshError = false;
    f.page.node("Button", (node) => node.props.children === "同步模型").props.onClick(); await f.page.flush();
    assert.equal(f.page.node("PluginSettingsPanel").props.plugin.id, "dev.test");
    assert.equal(f.installs.length, installCount);
  });

  test(`plugin install replace=${replacing}: actual install failure reports failure and keeps replacement retry`, async () => {
    const f = await fixture("zh-CN", replacing);
    if (replacing) await f.choose();
    f.installError = new Error("install failed");
    if (replacing) await f.confirm(); else await f.choose();
    assert.deepEqual(f.messages, ["install failed"]);
    assert.equal(f.page.node("ConfirmDialog").props.open, replacing);
    assert.doesNotMatch(f.page.text(), /install-model-sync-error/);
  });
}

test("plugin install: dismissing the partial-success alert never reinstalls", async () => {
  const f = await fixture();
  f.result = { ...installedResponse, modelSyncError: "catalog failed" };
  await f.choose();
  f.page.node("Button", (node) => node.props.children === "关闭").props.onClick(); f.page.render();
  assert.doesNotMatch(f.page.text(), /install-model-sync-error/);
  assert.deepEqual(f.installs, [["/plugin with spaces", false]]);
});

test("plugin install: a non-null empty modelSyncError stays a partial success", async () => {
  const f = await fixture();
  f.result = { ...installedResponse, modelSyncError: "" };
  await f.choose();
  assert.equal(f.messages.length, 1);
  const alert = f.page.node("EmptyState", (node) => node.props.alert === true);
  assert.match(JSON.stringify(alert), /插件已安装，但模型同步失败/);
  assert.equal(f.page.node("PluginSettingsPanel").props.plugin.id, "dev.test");
});

test("plugin install: picker cancellation never installs or refreshes models", async () => {
  const f = await fixture(); f.pickedPath = null;
  await f.choose();
  assert.deepEqual(f.installs, []);
  assert.deepEqual(f.messages, []);
  assert.deepEqual(f.syncs, []);
});
