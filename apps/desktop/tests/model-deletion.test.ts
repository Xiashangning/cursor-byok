import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import type { CommitSettingsView, Model } from "../src/shared/api.ts";

(globalThis as any).t = (text: string, values: Record<string, string> = {}) =>
  text.replace(/\{(\w+)\}/g, (match, key) => values[key] ?? match);

// Execute the production modules, not copied handlers or source-text matches.
// Only API, React hook scheduling and presentation children are mocked. These
// are component-action/effect tests, not DOM, browser focus or layout tests.
type Node = { type: string; props: Record<string, any> };
const compiled = new Map<string, Promise<string>>();
async function load(path: string, mocks: Record<string, any>, hooks: Record<string, any> = {}) {
  const entry = fileURLToPath(new URL(`../src/${path}`, import.meta.url));
  if (!compiled.has(entry)) {
    compiled.set(entry, (async () => {
      const result = await build({
        configFile: false,
        logLevel: "silent",
        build: {
          write: false,
          minify: false,
          lib: { entry, formats: ["cjs"], fileName: "model-deletion" },
          rollupOptions: { external: (id) => id !== entry },
        },
      });
      const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
      const code = output.output.find((item) => item.type === "chunk")?.code;
      assert.ok(code);
      return code;
    })());
  }
  const module = { exports: {} as any };
  const locales = Object.fromEntries(["zh-CN", "en-US"].map((locale) => [locale,
    JSON.parse(readFileSync(new URL(`../src/i18n/locales/${locale}.json`, import.meta.url), "utf8")),
  ]));
  const translate = (source: string, params?: Record<string, unknown>) => {
    const locale = mocks.locale ?? "zh-CN";
    const id = createHash("sha256").update(source).digest("hex").slice(0, 16);
    const value = locales[locale][id];
    assert.ok(value, `missing ${locale} translation: ${source}`);
    return params
      ? value.replace(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g, (match: string, name: string) => String(params[name] ?? match))
      : value;
  };
  runInNewContext(await compiled.get(entry)!, {
    module, exports: module.exports, t: translate,
    window: new EventTarget(), console, Error, crypto: globalThis.crypto, AbortController,
    require: (id: string) => {
      if (id in mocks) return mocks[id];
      if (id === "react") return hooks;
      if (id === "keepalive-for-react") return { useEffectOnCreate: hooks.useEffectOnCreate };
      if (id === "react/jsx-runtime") return {
        jsx: (type: string, props: Record<string, any>) => ({ type, props }),
        jsxs: (type: string, props: Record<string, any>) => ({ type, props }), Fragment: "Fragment",
      };
      // Child components stay as named nodes so tests can invoke their actual
      // parent-provided onConfirm/onCancel/onDelete/onSubmit callbacks. Every
      // other module id must be declared: an unknown import fails loudly.
      const leaves: Record<string, Record<string, any>> = {
        "./CursorGates": {
          CursorCaGate: "CursorCaGate", CursorCaProvider: "CursorCaProvider",
          CursorModelGate: "CursorModelGate", CursorModelProvider: "CursorModelProvider",
        },
        "./CursorModelEditor": { CursorModelEditor: "CursorModelEditor" },
        "./PluginModelEditor": { PluginModelEditor: "PluginModelEditor" },
        "./CursorModelTestResult": { CursorModelTestResult: "CursorModelTestResult" },
        "../../shell/layout/PageContent": { PageContent: "PageContent" },
        "../../shell/PageActions": { PageActions: "PageActions" },
        "../../shared/ui/Button": { Button: "Button" },
        "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
        "../../shared/ui/FormControls": { FormField: "FormField", SecretTextInput: "SecretTextInput", TextInput: "TextInput" },
        "../../shared/ui/Icon": { Icon: "Icon" },
        "../../shared/ui/Modal": { Modal: "Modal" },
        "../../shared/ui/ModelSelect": { ModelSelect: "ModelSelect" },
        "../../shared/ui/Select": { Select: "Select" },
        "../../shared/ui/Switch": { Switch: "Switch" },
        "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
        "../../shared/ui/TooltipTrigger": { TooltipTrigger: "TooltipTrigger" },
        "../../shared/ui/icons": {
          addIcon: "addIcon", flatColorOrganizationIcon: "org", openAiIcon: "openai", gearIcon: "gearIcon",
        },
      };
      if (id in leaves) return leaves[id];
      if (id.endsWith(".scss")) return new Proxy({}, { get: (_t, key) => String(key) });
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

function componentHarness() {
  const slots: any[] = [];
  let cursor = 0;
  let dirty = true;
  let component: () => Node;
  let tree: Node;
  let pending: (() => void)[] = [];
  let active = true;
  const hooks = {
    useEffectOnCreate(fn: () => void | (() => void)) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = { createCleanup: fn() };
    },
    useState(initial: any) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = typeof initial === "function" ? initial() : initial;
      return [slots[index], (next: any) => {
        slots[index] = typeof next === "function" ? next(slots[index]) : next;
        dirty = true;
      }];
    },
    useRef(initial: any) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = { current: initial };
      return slots[index];
    },
    useMemo(fn: () => any, deps: any[]) {
      const index = cursor++;
      const previous = slots[index];
      if (previous && deps.every((dep, i) => Object.is(dep, previous.deps[i]))) return previous.value;
      const value = fn();
      slots[index] = { deps, value };
      return value;
    },
    useCallback(fn: () => any, deps: any[]) { return hooks.useMemo(() => fn, deps); },
    useEffect(fn: () => void | (() => void), deps: any[]) {
      const index = cursor++;
      const previous = slots[index];
      if (previous?.deps && deps.every((dep, i) => Object.is(dep, previous.deps[i]))) return;
      slots[index] = { deps, cleanup: undefined, effect: fn };
      pending.push(() => {
        previous?.cleanup?.();
        slots[index].cleanup = fn();
      });
    },
  };
  const render = () => {
    for (let pass = 0; pass < 100; pass++) {
      dirty = false;
      cursor = 0;
      pending = [];
      tree = component();
      const effects = pending;
      effects.forEach((effect) => effect());
      if (!dirty) return tree;
    }
    throw new Error("component did not settle after 100 render passes");
  };
  return {
    hooks,
    mount(fn: () => Node) { component = fn; return render(); },
    render,
    async flush() {
      // A macrotask boundary runs after the microtask queue is empty, so the
      // drain does not depend on a fixed tick count. Two consecutive quiet
      // rounds prove the effects a render started have also settled.
      let quiet = 0;
      for (let round = 0; round < 20; round++) {
        await new Promise<void>((resolve) => setImmediate(resolve));
        if (!active) return tree;
        if (dirty) { render(); quiet = 0; }
        else if (++quiet >= 2) return tree;
      }
      throw new Error("component did not settle");
    },
    node(type: string, predicate: (node: Node) => boolean = () => true): Node {
      const visit = (value: any): Node | undefined => {
        if (!value || typeof value !== "object") return;
        if (value.type === type && value.props && predicate(value)) return value;
        for (const child of Object.values(value)) {
          const found = visit(child);
          if (found) return found;
        }
      };
      const found = visit(tree);
      assert.ok(found, `missing component ${type}`);
      return found;
    },
    deactivate() {
      active = false;
      slots.forEach((slot) => {
        if (slot?.effect) { slot.cleanup?.(); slot.cleanup = undefined; slot.deps = undefined; }
      });
    },
    activate() { active = true; return render(); },
    unmount() {
      active = false;
      slots.forEach((slot) => { slot?.cleanup?.(); slot?.createCleanup?.(); });
    },
    text() { return JSON.stringify(tree); },
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (cause: Error) => void;
  const promise = new Promise<T>((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

// Payloads are constructed inside the VM context; compare their data, not the
// context-specific Object prototypes.
function plain<T>(value: T): T {
  return JSON.parse(JSON.stringify(value));
}

function model(patch: Partial<Model> & Pick<Model, "model_hash">): Model {
  return {
    model_hash: patch.model_hash,
    sort_order: patch.sort_order ?? 1,
    display_name: patch.display_name ?? patch.model_hash,
    group_name: patch.group_name ?? null,
    base_url: patch.base_url ?? "https://api.example.com/v1",
    use_full_url: patch.use_full_url ?? false,
    api_key: patch.api_key ?? "sk-test",
    tooltip_data: patch.tooltip_data ?? "",
    model_id: patch.model_id ?? "upstream-model",
    default_context: patch.default_context ?? null,
    default_effort: patch.default_effort ?? null,
    effort_options: patch.effort_options ?? [],
    context_options: patch.context_options ?? [],
    openai_endpoint: patch.openai_endpoint ?? "",
    openai_extra_params_enabled: patch.openai_extra_params_enabled ?? false,
    openai_extra_params: patch.openai_extra_params ?? {},
    custom_headers_enabled: patch.custom_headers_enabled ?? false,
    custom_headers: patch.custom_headers ?? {},
    context_window_tokens: patch.context_window_tokens ?? null,
    max_completion_tokens: patch.max_completion_tokens ?? null,
    supports_images: patch.supports_images ?? false,
    fast_model_id: patch.fast_model_id ?? "",
    created_at_ms: patch.created_at_ms ?? 0,
    updated_at_ms: patch.updated_at_ms ?? 0,
  };
}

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

function modelFromTarget(target: any, hash: string): Model {
  const headers = target.custom_headers ?? {};
  return model({
    model_hash: hash,
    sort_order: target.sort_order ?? 1,
    display_name: target.display_name,
    group_name: target.group_name ?? null,
    base_url: target.base_url,
    use_full_url: target.use_full_url ?? false,
    api_key: target.api_key?.op === "replace"
      ? (String(target.api_key.value ?? "").trim() ? "••••••••" : "")
      : "••••••••",
    tooltip_data: target.tooltip_data ?? "",
    model_id: target.model_id,
    fast_model_id: target.fast_model_id ?? "",
    default_context: target.default_context ?? null,
    default_effort: target.default_effort ?? null,
    effort_options: [...(target.effort_options ?? [])],
    context_options: [...(target.context_options ?? [])],
    openai_endpoint: target.openai_endpoint ?? "/v1/responses",
    openai_extra_params_enabled: target.openai_extra_params_enabled ?? false,
    openai_extra_params: target.openai_extra_params ?? {},
    custom_headers_enabled: target.custom_headers_enabled ?? false,
    custom_headers: Object.fromEntries(Object.entries(headers).map(([name, value]) => [
      name, typeof value === "string" ? value : "••••••••",
    ])),
    context_window_tokens: target.context_window_tokens ?? null,
    max_completion_tokens: target.max_completion_tokens ?? null,
    supports_images: target.supports_images ?? false,
  });
}

function pluginDescriptor(model: any) {
  return [{
    id: "dev.plugin", name: "Plugin", version: "1.0.0", author: null, icon: "",
    providers: [{
      id: "main", pluginId: "dev.plugin", displayName: "Provider", description: null,
      providerType: "openai", resourceType: null, hasModels: true, configured: true,
      models: [model],
    }],
    resources: [],
  }];
}

async function fixture(locale: "zh-CN" | "en-US" = "zh-CN", withPlugin = false) {
  let currentLocale = locale;
  const first = model({
    model_hash: "selected-hash",
    model_id: "upstream-a",
    display_name: "Selected",
    base_url: "https://a.example",
    api_key: "sk-a",
    custom_headers: { Authorization: "••••••••", "X-Tenant": "tenant-a" },
  });
  const second = model({
    ...first,
    model_hash: "other-hash",
    model_id: "upstream-b",
    display_name: "Other",
    api_key: "sk-b",
  });
  let models = [first, second];
  const pluginModel = {
    id: "plugin:model", pluginId: "dev.plugin", pluginName: "Plugin", providerId: "main",
    modelId: "upstream", displayName: "Plugin Model", description: null,
    quotaSummary: null, modelNote: null, icon: "", providerType: "openai",
    maxOutputTokens: null, defaultEffort: null, defaultContext: null,
    effortOptions: ["low", "high"], contextOptions: ["200k"], images: false,
    enabled: true, fastModelId: null, customHeadersEnabled: false,
    customHeaders: {}, defaultHeaders: { originator: "codex_cli_rs" },
    extraParamsEnabled: false, extraParams: {},
  };
  let plugins: any[] = withPlugin ? pluginDescriptor(pluginModel) : [];
  const pluginSavePayloads: any[] = [];
  let pluginSaveResult: any = null;
  let pluginSaveError: Error | null = null;
  let pluginRefreshFails = false;
  let settings: CommitSettingsView = {
    mode: "custom",
    model_id: first.model_hash,
    parameters: { fast: true },
    prompt: "Keep prompt",
    prompt_locale: locale,
    default_prompt: "Default",
  };
  let deletes = 0;
  let saves = 0;
  let refreshFails = false;
  let deleteFailure = false;
  let missingDelete = false;
  let deleting: Promise<void> | undefined;
  let defaultsFailure: Error | null = null;
  let writesFailure: Error | null = null;
  let reorderError: Error | null = null;
  let callReads = 0;
  const testedHashes: string[] = [];
  let updateCanonical: ((items: any[]) => Model[]) | null = null;
  const createPayloads: any[] = [];
  const updateBatches: any[] = [];
  const duplicatePayloads: any[] = [];
  const discoveryPayloads: any[] = [];
  let discoveryFailure: Error | null = null;
  const reorderPayloads: string[][] = [];
  const messages: string[] = [];
  const payloads: any[] = [];
  const message = (text: string) => { messages.push(text); };
  const api: any = {
    models: async () => [...models],
    modelDefaults: async () => {
      if (defaultsFailure) throw defaultsFailure;
      return serverDefaults();
    },
    createModels: async (inputs: any[]) => {
      createPayloads.push(plain(inputs));
      if (writesFailure) throw writesFailure;
      const created = inputs.map((input, index) => modelFromTarget(input, `created-${models.length + index + 1}`));
      models = [...models, ...created];
      return created;
    },
    updateModelsBatch: async (items: any[]) => {
      updateBatches.push(plain(items));
      if (writesFailure) throw writesFailure;
      const updated = updateCanonical
        ? updateCanonical(items)
        : items.map((item, index) => modelFromTarget(item.input, `updated-${index + 1}`));
      models = models.flatMap((existing) => {
        const index = items.findIndex((item: any) => item.current_hash === existing.model_hash);
        return index >= 0 ? [updated[index]] : [existing];
      });
      return updated;
    },
    duplicateModel: async (sourceHash: string, input: any) => {
      duplicatePayloads.push({ sourceHash, input: plain(input) });
      if (writesFailure) throw writesFailure;
      const duplicate = modelFromTarget(input, `duplicate-${models.length + 1}`);
      models = [...models, duplicate];
      return duplicate;
    },
    calls: async () => {
      callReads += 1;
      if (refreshFails) throw new Error("refresh failed");
      return [];
    },
    overview: async () => ({}), observability: async () => ({ detailed: false }), ports: async () => ({}),
    cursorHarness: async () => ({ ca: "ready" }), pluginRuntime: async () => null,
    plugins: async () => {
      if (pluginRefreshFails) throw new Error("plugin refresh failed");
      return plain(plugins);
    },
    disabledPluginModels: async () => [],
    disabledPluginAccounts: async () => [],
    async setPluginModelOverride(input: any) {
      pluginSavePayloads.push(plain(input));
      if (pluginSaveError) throw pluginSaveError;
      const saved = pluginSaveResult ?? {
        ...pluginModel,
        displayName: input.displayName || pluginModel.displayName,
      };
      plugins = pluginDescriptor(saved);
      return plain(saved);
    },
    async deleteModel(hash: string) {
      deletes++;
      if (deleteFailure) throw new Error("delete failed");
      if (missingDelete) {
        models = models.filter((model) => model.model_hash !== hash);
        if (settings.model_id === hash) {
          settings = { ...settings, mode: "direct", model_id: "", parameters: {} };
        }
        throw Object.assign(new Error(`model not found: model ${hash}`), { status: 404, code: "not_found" });
      }
      if (deleting) await deleting;
      models = models.filter((model) => model.model_hash !== hash);
      if (settings.model_id === hash) {
        // The server resets a deleted custom selection to direct and clears
        // the model fields in the same deletion transaction.
        settings = { ...settings, mode: "direct", model_id: "", parameters: {} };
      }
    },
    async reorderModels(modelHashes: string[]) {
      reorderPayloads.push([...modelHashes]);
      if (reorderError) throw reorderError;
      const byHash = new Map(models.map((model) => [model.model_hash, model]));
      const reordered = modelHashes.map((hash, index) => ({
        ...byHash.get(hash)!,
        sort_order: index + 1,
      }));
      models = reordered;
      return reordered;
    },
    commitSettings: async () => ({ ...settings }),
    discoverModels: async (input: any) => {
      discoveryPayloads.push(plain(input));
      if (discoveryFailure) throw discoveryFailure;
      return { models: ["discovered-a", "discovered-b"] };
    },
    testModel: async (hash: string) => {
      testedHashes.push(hash);
      return {
        duration_ms: 12,
        first_valid_response_ms: 10,
        output_tokens: 1,
        tokens_per_second: 1,
        tokens_estimated: false,
        output: "ok",
      };
    },
    cancelModelTest: async () => {},
    setCommitSettings: async (input: any) => {
      saves++;
      payloads.push(plain(input));
      settings = { ...settings, ...input };
      return { ...settings };
    },
  };
  const modelDraft = await import("../src/features/models/modelDraft.ts");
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
  });
  await appStore.refresh();
  const mocks = {
    locale,
    "../../shared/api": {
      api,
      configuredPluginModels: (items: any[]) => items.flatMap((plugin) =>
        plugin.providers.flatMap((provider: any) => provider.configured ? provider.models : [])
      ),
      getDisabledPluginModelIds: () => new Set(),
      pluginText: (value: string) => value,
    },
    "../../shared/store/appStore": { appStore, useAppStore: () => appStore.getSnapshot() },
    "../../shared/ui/message": { useMessage: () => message },
    "../../shared/utils/modelProvider": { modelProviderName: () => "Provider" },
    "../../i18n/store": { useI18n: () => ({ locale: currentLocale }) },
    "./CursorModelCards": { CursorModelCards: "CursorModelCards", cursorModelGroups: () => [] },
    "./CursorSettingsPanel": { CursorSettingsPanel: "CursorSettingsPanel" },
    "./modelDraft": modelDraft,
  };
  return {
    first, second, api, appStore, messages, payloads, mocks, modelDraft, pluginModel,
    createPayloads, updateBatches, duplicatePayloads, discoveryPayloads, reorderPayloads, testedHashes,
    get pluginSavePayloads() { return pluginSavePayloads; },
    setPluginSaveResult(value: any) { pluginSaveResult = value; },
    setPluginSaveError(value: Error | null) { pluginSaveError = value; },
    setPluginRefreshFails(value: boolean) { pluginRefreshFails = value; },
    set locale(value: "zh-CN" | "en-US") { currentLocale = value; mocks.locale = value; },
    get deletes() { return deletes; }, get saves() { return saves; }, get settings() { return settings; },
    get callReads() { return callReads; },
    get models() { return models; },
    set refreshFails(value: boolean) { refreshFails = value; },
    set deleteFailure(value: boolean) { deleteFailure = value; },
    set missingDelete(value: boolean) { missingDelete = value; },
    set defaultsFailure(value: Error | null) { defaultsFailure = value; },
    set writesFailure(value: Error | null) { writesFailure = value; },
    set reorderError(value: Error | null) { reorderError = value; },
    set updateCanonical(value: ((items: any[]) => Model[]) | null) { updateCanonical = value; },
    set discoveryFailure(value: Error | null) { discoveryFailure = value; },
    set deleting(value: Promise<void>) { deleting = value; },
    setServerModels(value: Model[]) { models = value; },
    async page() {
      const h = componentHarness();
      const module = await load("features/models/CursorSettingsPage.tsx", mocks, h.hooks);
      h.mount(module.CursorSettingsPage);
      return h;
    },
    async card() {
      const h = componentHarness();
      const module = await load("features/settings/CommitSettingsCard.tsx", mocks, h.hooks);
      h.mount(module.CommitSettingsCard);
      await h.flush();
      return h;
    },
  };
}

function deleteDialog(h: Awaited<ReturnType<Awaited<ReturnType<typeof fixture>>["page"]>>) {
  // The delete dialog is the only ConfirmDialog that receives a busy flag.
  return h.node("ConfirmDialog", (node) => node.props.busy !== undefined);
}

test("cancel never deletes; a pending delete disables repeated confirmation", async () => {
  const f = await fixture();
  const h = await f.page();
  h.node("CursorModelCards").props.onDelete(f.first); h.render();
  deleteDialog(h).props.onCancel(); h.render();
  assert.equal(deleteDialog(h).props.open, false);
  assert.equal(f.deletes, 0);
  const gate = deferred<void>(); f.deleting = gate.promise;
  h.node("CursorModelCards").props.onDelete(f.first); h.render();
  deleteDialog(h).props.onConfirm(); h.render();
  assert.equal(deleteDialog(h).props.busy, true);
  deleteDialog(h).props.onConfirm();
  assert.equal(f.deletes, 1);
  gate.resolve(); await h.flush();
  assert.equal(deleteDialog(h).props.open, false);
  assert.equal(f.settings.model_id, "");
});

test("delete failure retains confirmation and selection without a success message", async () => {
  const f = await fixture(); f.deleteFailure = true;
  const h = await f.page();
  h.node("CursorModelCards").props.onDelete(f.first); h.render();
  deleteDialog(h).props.onConfirm(); await h.flush();
  assert.equal(deleteDialog(h).props.open, true);
  assert.equal(deleteDialog(h).props.busy, false);
  assert.equal(f.appStore.getSnapshot().error, "delete failed");
  assert.equal(f.settings.model_id, f.first.model_hash);
  assert.equal(f.messages.length, 0);
});

test("delete success survives refresh failure and removes the stale delete target", async () => {
  const f = await fixture(); f.refreshFails = true;
  const h = await f.page();
  h.node("CursorModelCards").props.onDelete(f.first); h.render();
  deleteDialog(h).props.onConfirm(); await h.flush(); h.render();
  assert.equal(deleteDialog(h).props.open, false);
  assert.equal(f.deletes, 1);
  assert.equal(f.messages.length, 1);
  assert.equal(f.appStore.getSnapshot().error, "refresh failed", "refresh error remains separate");
  assert.equal(h.node("CursorModelCards").props.models.some((model: any) => model.model_hash === f.first.model_hash), false);
});

test("a mounted settings card reloads after deletion and saves the prompt with direct selection", async () => {
  const f = await fixture();
  const card = await f.card();
  card.node("button", (node) => node.props.children === "提示词设置").props.onClick(); card.render();
  card.node("textarea").props.onChange({ target: { value: "Edited prompt" } }); card.render();
  f.refreshFails = true;
  const initialCalls = f.callReads;
  assert.equal(await f.appStore.deleteModel(f.first.model_hash), true);
  assert.ok(f.callReads > initialCalls, "deletion refreshes Calls through the full refresh");
  card.render(); await card.flush();
  assert.equal(card.node("Modal").props.open, false, "old prompt editor must close on deletion");
  assert.doesNotMatch(card.text(), /selected-hash/);
  card.node("button", (node) => node.props.children === "提示词设置").props.onClick(); card.render();
  card.node("textarea").props.onChange({ target: { value: "New prompt after deletion" } }); card.render();
  card.node("Modal").props.onSubmit(); await card.flush();
  assert.equal(f.settings.mode, "direct");
  assert.equal(f.settings.model_id, "");
  assert.equal(f.settings.prompt, "New prompt after deletion");
  assert.equal(f.saves, 1);
  assert.deepEqual(f.payloads[0], {
    mode: "direct",
    model_id: "",
    parameters: {},
    prompt: "New prompt after deletion",
    prompt_locale: "zh-CN",
  });
});

test("deleting another model refreshes the card without switching its current Commit selection", async () => {
  const f = await fixture();
  const card = await f.card();
  assert.equal(await f.appStore.deleteModel(f.second.model_hash), true);
  card.render(); await card.flush();
  assert.equal(f.settings.model_id, f.first.model_hash);
  card.node("button", (node) => node.props.children === "提示词设置").props.onClick(); card.render();
  card.node("textarea").props.onChange({ target: { value: "Prompt for the kept model" } }); card.render();
  card.node("Modal").props.onSubmit(); await card.flush();
  assert.equal(f.settings.mode, "custom");
  assert.equal(f.settings.model_id, f.first.model_hash);
  assert.equal(f.settings.parameters.fast, true);
  assert.equal(f.settings.prompt, "Prompt for the kept model");
  assert.deepEqual(f.payloads[0], {
    mode: "custom",
    model_id: f.first.model_hash,
    parameters: { fast: true },
    prompt: "Prompt for the kept model",
    prompt_locale: "zh-CN",
  });
});

test("deletion invalidates an older Commit load, and a failed reload cannot save an old hash", async () => {
  const f = await fixture();
  const old = deferred<any>();
  f.api.commitSettings = () => old.promise;
  const card = await f.card();
  f.api.commitSettings = async () => { throw new Error("Commit reload failed"); };
  await f.appStore.deleteModel(f.first.model_hash);
  card.render(); await card.flush();
  old.resolve({
    mode: "custom",
    model_id: f.first.model_hash,
    parameters: {},
    prompt: "",
    prompt_locale: "en-US",
    default_prompt: "Default",

  });
  await card.flush();
  assert.equal(card.node("button", (node) => node.props.children === "提示词设置").props.disabled, true);
  assert.equal(card.node("button", (node) => node.props.children === "编辑").props.disabled, true);
  assert.equal(f.saves, 0, "an invalidated load must not write locale settings using the deleted hash");
  assert.doesNotMatch(card.text(), /selected-hash/);
  assert.deepEqual(f.messages, ["Commit reload failed"]);
});

test("a missing model on delete refreshes stale state, closes confirmation, and reports the missing-model error", async () => {
  const f = await fixture();
  f.missingDelete = true;
  const card = await f.card();
  const h = await f.page();
  assert.match(card.text(), /Selected/);
  const initialCalls = f.callReads;
  h.node("CursorModelCards").props.onDelete(f.first); h.render();
  deleteDialog(h).props.onConfirm(); await h.flush();

  assert.equal(f.deletes, 1);
  assert.equal(deleteDialog(h).props.open, false);
  assert.deepEqual(f.messages, [`model not found: model ${f.first.model_hash}`]);
  assert.equal(f.appStore.getSnapshot().error, `model not found: model ${f.first.model_hash}`);
  assert.equal(f.appStore.getSnapshot().models.some((model: any) => model.model_hash === f.first.model_hash), false);
  assert.ok(f.callReads > initialCalls, "stale delete refreshes models, Commit, and Calls");
  assert.equal(f.settings.mode, "direct");
  assert.equal(f.settings.model_id, "");
  card.render(); await card.flush();
  assert.doesNotMatch(card.text(), /selected-hash/);
  assert.equal(f.saves, 0);
});

test("reorder adopts the server-returned canonical models after a transient optimistic order", async () => {
  const f = await fixture();
  const gate = deferred<Model[]>();
  const requested: string[][] = [];
  f.api.reorderModels = async (hashes: string[]) => {
    requested.push([...hashes]);
    return gate.promise;
  };
  const canonical = [
    model({ ...f.second, sort_order: 1, updated_at_ms: 555 }),
    model({ ...f.first, sort_order: 2, updated_at_ms: 555 }),
  ];
  const pending = f.appStore.reorderCursorModels([f.second.model_hash, f.first.model_hash]);
  assert.deepEqual(plain(f.appStore.getSnapshot().models.map((entry: any) => [entry.model_hash, entry.sort_order])), [
    [f.second.model_hash, 1],
    [f.first.model_hash, 2],
  ]);
  assert.equal(f.appStore.getSnapshot().cursorBusy, true);
  gate.resolve(canonical);
  assert.equal(await pending, true);
  assert.deepEqual(plain(requested), [[f.second.model_hash, f.first.model_hash]]);
  assert.deepEqual(plain(f.appStore.getSnapshot().models), plain(canonical));
  assert.equal(f.appStore.getSnapshot().cursorBusy, false);
  assert.equal(f.appStore.getSnapshot().error, null);
});

test("reorder conflict restores the previous order, refreshes stored models, and reports the stale-order message", async () => {
  const f = await fixture();
  const h = await f.page();
  const stored = [
    model({ ...f.second, display_name: "Stored Second", sort_order: 1 }),
    model({ ...f.first, display_name: "Stored First", sort_order: 2 }),
  ];
  f.setServerModels(stored);
  f.reorderError = Object.assign(new Error("model conflict: model configuration changed"), {
    status: 409,
    code: "conflict",
  });
  const initialCalls = f.callReads;
  const pending = f.appStore.reorderCursorModels([f.second.model_hash, f.first.model_hash]);
  assert.equal(await pending, false);
  assert.ok(f.callReads > initialCalls, "reorder conflict refreshes Calls through the full refresh");
  assert.equal(f.appStore.getSnapshot().error, "模型配置已发生变化，请刷新后重试");
  assert.deepEqual(plain(f.appStore.getSnapshot().models.map((entry: any) => [entry.model_hash, entry.display_name])), [
    [f.second.model_hash, "Stored Second"],
    [f.first.model_hash, "Stored First"],
  ]);
  assert.equal(f.appStore.getSnapshot().cursorBusy, false);
  assert.deepEqual(plain(f.reorderPayloads), [[f.second.model_hash, f.first.model_hash]]);

  h.node("CursorModelCards").props.onReorder([f.second.model_hash, f.first.model_hash]);
  await h.flush();
  assert.equal(f.messages.at(-1), "模型配置已发生变化，请刷新后重试");
});

test("reorder conflict full refresh restores local order and ignores an older in-flight refresh", async () => {
  const f = await fixture();
  const stored = [
    model({ ...f.second, display_name: "Stored Second", sort_order: 1 }),
    model({ ...f.first, display_name: "Stored First", sort_order: 2 }),
  ];
  f.setServerModels(stored);
  f.reorderError = Object.assign(new Error("model conflict: model configuration changed"), {
    status: 409,
    code: "conflict",
  });
  const olderModels = deferred<Model[]>();
  const newerModels = deferred<Model[]>();
  let modelReads = 0;
  f.api.models = () => {
    modelReads += 1;
    if (modelReads === 1) return olderModels.promise;
    if (modelReads === 2) return newerModels.promise;
    return Promise.resolve([...f.models]);
  };
  const initialCalls = f.callReads;
  const older = f.appStore.refresh();
  assert.equal(modelReads, 1, "older refresh issued its models read");
  const pending = f.appStore.reorderCursorModels([f.second.model_hash, f.first.model_hash]);
  for (let i = 0; i < 100 && modelReads < 2; i++) await Promise.resolve();
  assert.equal(modelReads, 2, "reorder conflict started the newer full refresh");
  assert.deepEqual(plain(f.appStore.getSnapshot().models.map((entry: any) => entry.model_hash)), [
    f.first.model_hash,
    f.second.model_hash,
  ], "prior local ordering is restored while the authoritative refresh is pending");
  assert.equal(f.appStore.getSnapshot().cursorBusy, true);

  const stale = [
    model({ ...f.first, display_name: "Stale First", sort_order: 1 }),
    model({ ...f.second, display_name: "Stale Second", sort_order: 2 }),
  ];
  olderModels.resolve(stale);
  await older;
  assert.deepEqual(plain(f.appStore.getSnapshot().models.map((entry: any) => entry.model_hash)), [
    f.first.model_hash,
    f.second.model_hash,
  ], "an older refresh settling first cannot overwrite newer state");
  assert.equal(f.appStore.getSnapshot().busy, true);

  newerModels.resolve(stored);
  assert.equal(await pending, false);
  assert.ok(f.callReads > initialCalls, "reorder conflict refreshes Calls through the full refresh");
  assert.deepEqual(plain(f.appStore.getSnapshot().models.map((entry: any) => [entry.model_hash, entry.display_name])), [
    [f.second.model_hash, "Stored Second"],
    [f.first.model_hash, "Stored First"],
  ]);
  assert.equal(f.appStore.getSnapshot().error, "模型配置已发生变化，请刷新后重试");
  assert.equal(f.appStore.getSnapshot().cursorBusy, false);
  assert.equal(f.appStore.getSnapshot().busy, false);
});

type CardHarness = Awaited<ReturnType<Awaited<ReturnType<typeof fixture>>["card"]>>;
type SaveKind = "prompt" | "model";
function openDraft(card: CardHarness, kind: SaveKind, modelId: string, prompt: string) {
  const labels = kind === "prompt" ? ["提示词设置", "Prompt settings"] : ["编辑", "Edit"];
  card.node("button", (node) => labels.includes(node.props.children)).props.onClick();
  card.render();
  if (kind === "prompt") {
    card.node("textarea").props.onChange({ target: { value: prompt } });
  } else {
    // The destination is an independent two-state control. A direct view must
    // be switched to custom before a model can be selected.
    card.node("Select").props.onChange("custom");
    card.render();
    card.node("ModelSelect").props.onChange(modelId);
  }
  card.render();
}
function beginSave(card: CardHarness, kind: SaveKind, modelId: string, prompt: string) {
  openDraft(card, kind, modelId, prompt);
  if (kind === "prompt") card.node("Modal").props.onSubmit();
  else card.node("Button", (node) => node.props.variant === "primary").props.onClick();
  card.render();
}
function assertPending(card: CardHarness, kind: SaveKind, draft: string) {
  if (kind === "prompt") {
    assert.equal(card.node("Modal").props.open, true);
    assert.equal(card.node("Modal").props.busy, true);
    assert.equal(card.node("textarea").props.value, draft);
  } else {
    assert.equal(card.node("ModelSelect").props.value, draft);
    assert.equal(card.node("ModelSelect").props.disabled, true);
    assert.equal(card.node("Button", (node) => node.props.variant === "primary").props.disabled, true);
  }
}

// PUTs apply at invocation while their responses are gated, modeling a
// server-accepted save before DELETE; UI transitions run production handlers.
for (const kind of ["prompt", "model"] as const) {
  for (const order of ["before-reload", "during-new-save", "after-new-save"] as const) {
    for (const oldFails of [false, true]) {
      for (const newFails of [false, true]) {
        test(`late ${kind} PUT: ${order}, old ${oldFails ? "fails" : "succeeds"}, new ${newFails ? "fails" : "succeeds"}`, async () => {
          const f = await fixture();
          const card = await f.card();
          const originalSave = f.api.setCommitSettings;
          const old = deferred<any>();
          const newer = deferred<any>();
          const responses: any[] = [];
          f.api.setCommitSettings = (input: any) => {
            responses.push(originalSave(input));
            return responses.length === 1 ? old.promise : newer.promise;
          };
          beginSave(card, kind, f.first.model_hash, "Old draft");
          assertPending(card, kind, kind === "prompt" ? "Old draft" : f.first.model_hash);
          const oldResponse = await responses[0];
          const reload = deferred<any>();
          f.api.commitSettings = () => reload.promise;
          assert.equal(await f.appStore.deleteModel(f.first.model_hash), true);
          card.render();
          await card.flush();
          assert.equal(card.node("Modal").props.open, false);
          assert.equal(card.node("Modal").props.busy, false, "deletion releases the obsolete prompt operation");
          assert.equal(card.node("button", (node) => node.props.children === "编辑").props.disabled, true);
          assert.doesNotMatch(card.text(), /selected-hash/);
          const settleOld = async () => {
            if (oldFails) old.reject(new Error("obsolete save failed")); else old.resolve(oldResponse);
            await card.flush();
            assert.doesNotMatch(card.text(), /selected-hash/);
            assert.deepEqual(f.messages, [], "obsolete success/failure must not notify");
          };
          if (order === "before-reload") await settleOld();
          reload.resolve({ ...f.settings });
          await card.flush();
          f.api.commitSettings = async () => ({ ...f.settings });
          const newDraft = kind === "prompt" ? "New draft" : f.second.model_hash;
          beginSave(card, kind, f.second.model_hash, "New draft");
          assertPending(card, kind, newDraft);
          if (order === "during-new-save") {
            await settleOld();
            assertPending(card, kind, newDraft);
          }
          if (newFails) newer.reject(new Error("current save failed")); else newer.resolve(await responses[1]);
          await card.flush();
          const expectedMessageCount = newFails || kind === "prompt" ? 1 : 0;
          assert.equal(f.messages.length, expectedMessageCount);
          if (newFails) assert.equal(f.messages[0], "current save failed");
          const completedTree = card.text();
          if (order === "after-new-save") {
            if (oldFails) old.reject(new Error("obsolete save failed")); else old.resolve(oldResponse);
            await card.flush();
            assert.equal(card.text(), completedTree, "old completion cannot change the newly saved view/editor");
            assert.equal(f.messages.length, expectedMessageCount);
            if (newFails) assert.equal(f.messages[0], "current save failed");
          }
          assert.doesNotMatch(card.text(), /selected-hash/);
          if (kind === "prompt") {
            assert.equal(card.node("Modal").props.busy, false);
            assert.equal(card.node("Modal").props.open, newFails);
            assert.equal(card.node("textarea").props.value, "New draft");
          } else if (newFails) {
            assert.equal(card.node("ModelSelect").props.disabled, false);
            assert.equal(card.node("ModelSelect").props.value, f.second.model_hash);
          } else {
            assert.match(card.text(), /Other/);
          }
          assert.equal(f.saves, 2, "test must execute both actual save handlers");
          assert.equal(f.payloads.length, 2);
          assert.equal(f.payloads[0].mode, "custom");
          assert.equal(f.payloads[0].model_id, f.first.model_hash);
          assert.deepEqual(f.payloads[0].parameters, { fast: true });
          assert.equal(f.payloads[1].mode, kind === "model" ? "custom" : "direct");
          assert.equal(f.payloads[1].model_id, kind === "model" ? f.second.model_hash : "");
          assert.deepEqual(f.payloads[1].parameters, {});
        });
      }
    }
  }
}

for (const kind of ["prompt", "model"] as const) {
  test(`stale ${kind} handler cannot acquire a newer load's identity`, async () => {
    const f = await fixture();
    const card = await f.card();
    const old = deferred<any>();
    f.api.setCommitSettings = () => old.promise;
    beginSave(card, kind, f.first.model_hash, "Old draft");
    const staleSubmit = kind === "prompt"
      ? card.node("Modal").props.onSubmit
      : card.node("Button", (node) => node.props.variant === "primary").props.onClick;
    // Capture an idle handler as well: a busy guard alone is insufficient.
    old.resolve({ ...f.settings }); await card.flush();
    if (kind === "prompt") {
      card.node("button", (node) => node.props.children === "提示词设置").props.onClick(); card.render();
    } else {
      card.node("button", (node) => node.props.children === "编辑").props.onClick(); card.render();
    }
    const idleSubmit = kind === "prompt"
      ? card.node("Modal").props.onSubmit
      : card.node("Button", (node) => node.props.variant === "primary").props.onClick;
    await f.appStore.deleteModel(f.first.model_hash);
    card.render(); await card.flush();
    const currentTree = card.text();
    let unexpectedSaves = 0;
    f.api.setCommitSettings = async (input: any) => { unexpectedSaves++; return { ...f.settings, ...input }; };
    staleSubmit(); idleSubmit(); await card.flush();
    assert.equal(unexpectedSaves, 0);
    assert.equal(card.text(), currentTree);
    assert.doesNotMatch(card.text(), /selected-hash/);
  });
}

for (const oldFails of [false, true]) {
  test(`locale initialization PUT is invalidated by deletion: ${oldFails ? "fails" : "succeeds"}`, async () => {
    const f = await fixture();
    const old = deferred<any>();
    const initial = { ...f.settings, prompt: "", prompt_locale: "en-US" };
    f.api.commitSettings = async () => initial;
    f.api.setCommitSettings = () => old.promise;
    const card = await f.card();
    f.api.commitSettings = async () => ({ ...f.settings });
    await f.appStore.deleteModel(f.first.model_hash);
    card.render(); await card.flush();
    const reloaded = card.text();
    if (oldFails) old.reject(new Error("obsolete locale save failed")); else old.resolve(initial);
    await card.flush();
    assert.equal(card.text(), reloaded);
    assert.doesNotMatch(card.text(), /selected-hash/);
    assert.deepEqual(f.messages, []);
  });
}

for (const kind of ["prompt", "model"] as const) {
  for (const oldFails of [false, true]) {
    test(`${kind} save after cache destruction: ${oldFails ? "fails" : "succeeds"}`, async () => {
      const f = await fixture();
      const card = await f.card();
      const old = deferred<any>();
      f.api.setCommitSettings = () => old.promise;
      beginSave(card, kind, f.first.model_hash, "Old draft");
      card.unmount();
      const unmountedTree = card.text();
      if (oldFails) old.reject(new Error("obsolete unmounted save failed")); else old.resolve({ ...f.settings });
      await card.flush();
      assert.equal(card.text(), unmountedTree, "no state update is allowed after the owning load's cleanup");
      assert.deepEqual(f.messages, []);
    });
  }
}

for (const change of ["unrelated-delete", "locale", "reactivate"] as const) {
  for (const kind of ["prompt", "model"] as const) {
    test(`${change} preserves an unsaved ${kind} draft`, async () => {
      const f = await fixture();
      const card = await f.card();
      openDraft(card, kind, f.first.model_hash, "Unsaved user text");
      if (change === "unrelated-delete") await f.appStore.deleteModel(f.second.model_hash);
      else if (change === "locale") f.locale = "en-US";
      else { card.deactivate(); card.activate(); }
      card.render(); await card.flush();
      if (kind === "prompt") {
        assert.equal(card.node("Modal").props.open, true);
        assert.equal(card.node("textarea").props.value, "Unsaved user text");
      } else {
        assert.equal(card.node("ModelSelect").props.value, f.first.model_hash);
        assert.equal(card.node("ModelSelect").props.disabled, false);
      }
      assert.equal(f.saves, 0);
    });
    for (const fails of [false, true]) {
      test(`${change} retains a legal ${kind} save ${fails ? "failure" : "success"}`, async () => {
        const f = await fixture();
        const card = await f.card();
        const gate = deferred<any>();
        let input: any;
        f.api.setCommitSettings = (value: any) => { input = value; return gate.promise; };
        beginSave(card, kind, f.first.model_hash, "Legal user prompt");
        if (change === "unrelated-delete") await f.appStore.deleteModel(f.second.model_hash);
        else if (change === "locale") f.locale = "en-US";
        else card.deactivate();
        if (change !== "reactivate") { card.render(); await card.flush(); }
        assertPending(card, kind, kind === "prompt" ? "Legal user prompt" : f.first.model_hash);
        // Reactivation is deliberately AFTER settlement, not only before it.
        // A hidden Activity still owns a legal pending save.
        if (fails) gate.reject(new Error("legal save rejected"));
        else {
          const saved = { ...f.settings, ...input };
          f.api.commitSettings = async () => saved;
          gate.resolve(saved);
        }
        await card.flush();
        if (change === "reactivate") { card.activate(); await card.flush(); }
        assert.equal(f.messages.length, fails || kind === "prompt" ? 1 : 0);
        if (fails) assert.equal(f.messages[0], "legal save rejected");
        if (kind === "prompt") {
          assert.equal(card.node("Modal").props.busy, false);
          assert.equal(card.node("Modal").props.open, fails);
          assert.equal(card.node("textarea").props.value, "Legal user prompt");
        } else if (fails) {
          assert.equal(card.node("ModelSelect").props.value, f.first.model_hash);
          assert.equal(card.node("ModelSelect").props.disabled, false);
        } else assert.match(card.text(), /Selected/);
      });
    }
  }
}

for (const fails of [false, true]) {
  test(`save to a kept model survives deleting the old view's selection: ${fails ? "failure" : "success"}`, async () => {
    const f = await fixture();
    const card = await f.card();
    const gate = deferred<any>();
    let input: any;
    f.api.setCommitSettings = (value: any) => {
      input = value;
      f.payloads.push(plain(value));
      return gate.promise;
    };
    beginSave(card, "model", f.second.model_hash, "");
    await f.appStore.deleteModel(f.first.model_hash);
    card.render(); await card.flush();
    assertPending(card, "model", f.second.model_hash);
    assert.deepEqual(f.payloads[0], {
      mode: "custom",
      model_id: f.second.model_hash,
      parameters: {},
      prompt: "Keep prompt",
      prompt_locale: "zh-CN",
    });
    if (fails) gate.reject(new Error("kept model failed"));
    else {
      f.api.commitSettings = async () => ({ ...f.settings, ...input });
      gate.resolve({ ...f.settings, ...input });
    }
    await card.flush();
    assert.doesNotMatch(card.text(), /selected-hash/);
    if (fails) {
      assert.deepEqual(f.messages, ["kept model failed"]);
      assert.equal(card.node("ModelSelect").props.value, f.second.model_hash);
      assert.equal(card.node("ModelSelect").props.disabled, false);
      // The reload after failure restores the authoritative direct view so a
      // valid kept draft can actually be retried, not just displayed.
      card.node("Button", (node) => node.props.variant === "primary").props.onClick();
      card.render(); assertPending(card, "model", f.second.model_hash);
    } else assert.match(card.text(), /Other/);
  });
}

for (const kind of ["prompt", "model"] as const) {
  for (const fails of [false, true]) {
    test(`a selected deletion while hidden still rejects the old ${kind} ${fails ? "failure" : "success"}`, async () => {
      const f = await fixture();
      const card = await f.card();
      const gate = deferred<any>();
      f.api.setCommitSettings = () => gate.promise;
      beginSave(card, kind, f.first.model_hash, "Obsolete hidden draft");
      card.deactivate();
      await f.appStore.deleteModel(f.first.model_hash);
      if (fails) gate.reject(new Error("obsolete hidden failure")); else gate.resolve({ ...f.settings, model_id: f.first.model_hash });
      await card.flush();
      card.activate(); await card.flush();
      assert.doesNotMatch(card.text(), /selected-hash/);
      assert.deepEqual(f.messages, []);
      assert.equal(card.node("Modal").props.busy, false);
    });
  }
}

for (const kind of ["prompt", "model"] as const) {
  test(`a locale GET cannot overwrite a later ${kind} PUT`, async () => {
    const f = await fixture();
    const card = await f.card();
    const read = deferred<any>();
    f.api.commitSettings = () => read.promise;
    f.locale = "en-US"; card.render();
    const stale = { ...f.settings };
    const write = deferred<any>();
    let input: any;
    f.api.setCommitSettings = (value: any) => {
      input = value;
      f.payloads.push(plain(value));
      return write.promise;
    };
    beginSave(card, kind, f.second.model_hash, "Latest user prompt");
    assert.equal(f.payloads[0].mode, "custom");
    assert.equal(f.payloads[0].model_id, kind === "model" ? f.second.model_hash : f.first.model_hash);
    assert.deepEqual(f.payloads[0].parameters, kind === "model" ? {} : { fast: true });
    assert.equal(f.payloads[0].prompt, kind === "model" ? "Keep prompt" : "Latest user prompt");
    const saved = { ...f.settings, ...input };
    f.api.commitSettings = async () => saved;
    write.resolve(saved); await card.flush();
    const latest = card.text();
    read.resolve(stale); await card.flush();
    assert.equal(card.text(), latest);
    if (kind === "model") assert.match(card.text(), /Other/);
  });
}

for (const kind of ["prompt", "model"] as const) {
  for (const oldFails of [false, true]) {
    test(`late ${kind} PUT after failed reload: old ${oldFails ? "fails" : "succeeds"}`, async () => {
      const f = await fixture();
      const card = await f.card();
      const originalSave = f.api.setCommitSettings;
      const old = deferred<any>();
      let response: Promise<any> | undefined;
      f.api.setCommitSettings = (input: any) => { response = originalSave(input); return old.promise; };
      beginSave(card, kind, f.first.model_hash, "Old draft");
      const oldResponse = await response;
      assert.equal(f.payloads[0].mode, "custom");
      assert.equal(f.payloads[0].model_id, f.first.model_hash);
      assert.deepEqual(f.payloads[0].parameters, { fast: true });
      assert.equal(f.payloads[0].prompt, kind === "prompt" ? "Old draft" : "Keep prompt");
      f.api.commitSettings = async () => { throw new Error("reload failed"); };
      await f.appStore.deleteModel(f.first.model_hash);
      card.render(); await card.flush();
      if (oldFails) old.reject(new Error("obsolete save failed")); else old.resolve(oldResponse);
      await card.flush();
      assert.equal(card.node("Modal").props.open, false);
      assert.equal(card.node("Modal").props.busy, false);
      for (const label of ["提示词设置", "编辑"]) {
        assert.equal(card.node("button", (node) => node.props.children === label).props.disabled, true);
      }
      assert.doesNotMatch(card.text(), /selected-hash/);
      assert.deepEqual(f.messages, ["reload failed"]);
    });
  }
}

test("the settings gear follows add model and opens the Cursor panel", async () => {
  const f = await fixture();
  const h = await f.page();
  const actions = h.node("PageActions", (node) => JSON.stringify(node).includes("添加模型"));
  const [add, gear] = actions.props.children;
  assert.equal(add.props.children.props["aria-label"], "添加模型");
  assert.equal(gear.props.children.props["aria-label"], "Cursor 设置");

  assert.equal(h.node("CursorSettingsPanel").props.open, false);
  gear.props.children.props.onClick();
  h.render();
  assert.equal(h.node("CursorSettingsPanel").props.open, true);
});

test("adding a model seeds from server defaults and writes only on save", async () => {
  const f = await fixture();
  const h = await f.page();
  let defaultsFetches = 0;
  const originalDefaults = f.api.modelDefaults;
  f.api.modelDefaults = async () => { defaultsFetches += 1; return originalDefaults(); };
  h.node("CursorModelGate").props.onAdd();
  await h.flush();
  h.render();
  assert.equal(defaultsFetches, 1);
  assert.equal(f.createPayloads.length, 0);
  const editor = h.node("CursorModelEditor");
  assert.equal(editor.props.editingExisting, false);
  assert.equal(editor.props.draft.model.sort_order, f.models.length + 1);
  assert.equal(editor.props.draft.model.openai_endpoint, "/v1/responses");
  assert.deepEqual(editor.props.draft.apiKey, { op: "replace", value: "" });
  assert.deepEqual(JSON.parse(editor.props.draft.customHeadersText), serverDefaults().custom_headers);

  const draft = editor.props.draft;
  editor.props.onChange({
    ...draft,
    model: { ...draft.model, display_name: "Fresh", base_url: "https://fresh.example/v1", model_id: "fresh-model" },
    apiKey: { op: "replace", value: "sk-fresh" },
  });
  h.render();
  assert.equal(f.createPayloads.length, 0);
  const initialCalls = f.callReads;
  h.node("Modal", (node) => node.props.open && node.props.title === "添加模型").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(f.createPayloads.length, 1);
  const target = f.createPayloads[0][0];
  assert.equal(target.sort_order, 3);
  assert.equal(target.display_name, "Fresh");
  assert.deepEqual(target.api_key, { op: "replace", value: "sk-fresh" });
  assert.deepEqual(target.custom_headers, serverDefaults().custom_headers);
  assert.equal(h.node("Modal", (node) => node.props.title === "添加模型").props.open, false);
  const snapshot = f.appStore.getSnapshot();
  assert.ok(snapshot.models.some((model: any) => model.model_hash === "created-3" && model.display_name === "Fresh"));
  assert.equal(f.models.length, 3);
  assert.ok(f.callReads > initialCalls);
});

test("a defaults fetch failure is reported and does not open the editor", async () => {
  const f = await fixture();
  const h = await f.page();
  f.defaultsFailure = new Error("defaults failed");
  h.node("CursorModelGate").props.onAdd();
  await h.flush();
  h.render();
  assert.deepEqual(f.messages, ["defaults failed"]);
  assert.equal(h.node("Modal", (node) => node.props.title === "添加模型").props.open, false);
  assert.equal(f.createPayloads.length, 0);
});

test("duplicate opens a local prefilled editor and writes only after save", async () => {
  const f = await fixture();
  const h = await f.page();
  h.node("CursorModelCards").props.onDuplicate(f.first);
  h.render();
  assert.equal(f.duplicatePayloads.length, 0);
  const editor = h.node("CursorModelEditor");
  assert.equal(editor.props.editingExisting, true);
  assert.equal(editor.props.draft.model.display_name, "Selected 副本");
  assert.equal(editor.props.draft.model.sort_order, f.models.length + 1);
  assert.equal(editor.props.draft.model.model_id, "");
  assert.equal(editor.props.draft.model.base_url, f.first.base_url);
  assert.deepEqual(editor.props.draft.apiKey, { op: "preserve" });
  assert.deepEqual(editor.props.draft.headerState.authorization, { state: "preserve", value: "••••••••" });

  h.node("Modal", (node) => node.props.open && node.props.title === "添加模型").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(f.duplicatePayloads.length, 0);
  assert.match(f.messages[0], /模型名称不能为空/);
  assert.equal(h.node("Modal", (node) => node.props.open && node.props.title === "添加模型").props.open, true);

  const current = h.node("CursorModelEditor").props.draft;
  h.node("CursorModelEditor").props.onChange({ ...current, model: { ...current.model, model_id: "upstream-copy" } });
  h.render();
  h.node("Modal", (node) => node.props.open && node.props.title === "添加模型").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(f.duplicatePayloads.length, 1);
  const payload = f.duplicatePayloads[0];
  assert.equal(payload.sourceHash, f.first.model_hash);
  assert.equal(payload.input.model_id, "upstream-copy");
  assert.equal(payload.input.display_name, "Selected 副本");
  assert.deepEqual(payload.input.api_key, { op: "preserve" });
  assert.deepEqual(payload.input.custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
  });
  assert.equal(f.models.find((model) => model.model_hash === f.first.model_hash)?.model_id, "upstream-a");
  const snapshot = f.appStore.getSnapshot();
  assert.ok(snapshot.models.some((model: any) => model.model_hash === f.first.model_hash));
  assert.ok(snapshot.models.some((model: any) => model.model_hash === "duplicate-3" && model.model_id === "upstream-copy"));
  assert.ok(f.messages.includes("模型已复制"));
  assert.equal(h.node("Modal", (node) => node.props.title === "添加模型").props.open, false);
});

test("an identity update replaces the old hash and refreshes models, Commit, and Calls", async () => {
  const f = await fixture();
  const card = await f.card();
  assert.match(card.text(), /Selected/);
  const initialCalls = f.callReads;
  f.updateCanonical = (items) => [model({
    ...f.first,
    model_hash: "renamed-hash",
    display_name: "Renamed",
    model_id: items[0].input.model_id,
  })];
  f.api.commitSettings = async () => ({ ...f.settings, mode: "custom", model_id: "renamed-hash" });
  const h = await f.page();
  h.node("CursorModelCards").props.onEdit(f.first);
  h.render();
  const editor = h.node("CursorModelEditor");
  assert.deepEqual(editor.props.draft.apiKey, { op: "preserve" });
  h.node("CursorModelEditor").props.onChange({
    ...editor.props.draft,
    model: { ...editor.props.draft.model, display_name: "Renamed", model_id: "renamed-model" },
  });
  h.render();
  h.node("Modal", (node) => node.props.open && node.props.title === "编辑模型").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(f.updateBatches.length, 1);
  const item = f.updateBatches[0][0];
  assert.equal(item.current_hash, f.first.model_hash);
  assert.equal(item.input.model_id, "renamed-model");
  assert.deepEqual(item.input.api_key, { op: "preserve" });
  assert.deepEqual(item.input.custom_headers, {
    Authorization: { op: "preserve" },
    "X-Tenant": { op: "preserve" },
  });
  const hashes = f.appStore.getSnapshot().models.map((model: any) => model.model_hash);
  assert.ok(hashes.includes("renamed-hash"));
  assert.ok(!hashes.includes(f.first.model_hash));
  assert.ok(hashes.includes(f.second.model_hash));
  assert.ok(f.callReads > initialCalls);
  assert.equal(h.node("Modal", (node) => node.props.title === "添加模型").props.open, false);
  card.render();
  await card.flush();
  assert.match(card.text(), /Renamed/);
  assert.doesNotMatch(card.text(), /selected-hash/);
});

test("save failures show the structured message and keep the editor open without replacing models", async () => {
  const f = await fixture();
  const h = await f.page();
  h.node("CursorModelCards").props.onEdit(f.first);
  h.render();
  const before = f.appStore.getSnapshot().models.map((model: any) => model.model_hash);
  const stale = Object.assign(new Error("model configuration changed"), { status: 409, code: "conflict" });
  f.api.updateModelsBatch = async () => { throw stale; };
  h.node("Modal", (node) => node.props.open && node.props.title === "编辑模型").props.onSubmit();
  await h.flush();
  h.render();
  assert.deepEqual(f.messages, ["model configuration changed"]);
  assert.equal(h.node("Modal", (node) => node.props.open && node.props.title === "编辑模型").props.open, true);
  assert.deepEqual(f.appStore.getSnapshot().models.map((model: any) => model.model_hash), before);
  assert.equal(f.appStore.getSnapshot().error, "model configuration changed");
});

test("save and test adopts the canonical model into the open editor", async () => {
  const f = await fixture();
  const h = await f.page();
  h.node("CursorModelCards").props.onEdit(f.first);
  h.render();
  f.updateCanonical = () => [model({
    ...f.first,
    model_hash: "canonical-hash",
    display_name: "Canonical",
    model_id: "canonical-model",
    base_url: "https://canonical.example/v1",
  })];
  const editor = h.node("CursorModelEditor");
  h.node("CursorModelEditor").props.onChange({
    ...editor.props.draft,
    model: { ...editor.props.draft.model, display_name: "Edited", model_id: "canonical-model" },
  });
  h.render();
  h.node("Modal", (node) => node.props.open && node.props.title === "编辑模型").props.secondaryAction.props.onClick();
  await h.flush();
  h.render();
  assert.deepEqual(f.testedHashes, ["canonical-hash"]);
  assert.equal(h.node("Modal", (node) => node.props.title === "编辑模型").props.open, true);
  const current = h.node("CursorModelEditor").props.draft;
  assert.equal(current.model.display_name, "Canonical");
  assert.equal(current.model.model_id, "canonical-model");
  assert.equal(current.model.base_url, "https://canonical.example/v1");
  const hashes = f.appStore.getSnapshot().models.map((entry: any) => entry.model_hash);
  assert.ok(hashes.includes("canonical-hash"));
  assert.ok(!hashes.includes(f.first.model_hash));
});

test("group settings send complete atomic targets for every model", async () => {
  const f = await fixture();
  const h = await f.page();
  const group = { key: "a.example", label: "a.example", icon: {}, models: [f.first, f.second] };
  h.node("CursorModelCards").props.onGroupSettings(group);
  h.render();
  assert.equal(f.updateBatches.length, 0);
  h.node("TextInput", (node) => node.props.placeholder === "a.example")
    .props.onChange({ target: { value: " Acme " } });
  h.render();
  h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(f.updateBatches.length, 1);
  const batch = f.updateBatches[0];
  assert.equal(batch.length, 2);
  for (const [index, item] of batch.entries()) {
    const source = [f.first, f.second][index];
    assert.equal(item.current_hash, source.model_hash);
    assert.equal(item.input.group_name, "Acme");
    assert.equal(item.input.base_url, source.base_url);
    assert.equal(item.input.display_name, source.display_name);
    assert.deepEqual(item.input.api_key, { op: "preserve" });
    assert.deepEqual(item.input.custom_headers, {
      Authorization: { op: "preserve" },
      "X-Tenant": { op: "preserve" },
    });
  }
  const hashes = f.appStore.getSnapshot().models.map((model: any) => model.model_hash);
  assert.ok(hashes.includes("updated-1"));
  assert.ok(hashes.includes("updated-2"));
  assert.ok(!hashes.includes(f.first.model_hash));
  assert.ok(!hashes.includes(f.second.model_hash));
  assert.equal(h.node("Modal", (node) => node.props.title === "供应商设置").props.open, false);
});

test("a canonical-equivalent group base URL is submitted with the preserved key", async () => {
  const f = await fixture();
  const h = await f.page();
  const group = { key: "a.example", label: "a.example", icon: {}, models: [f.first, f.second] };
  h.node("CursorModelCards").props.onGroupSettings(group);
  h.render();
  h.node("TextInput", (node) => node.props.placeholder === "留空保持不变")
    .props.onChange({ target: { value: " HTTPS://A.EXAMPLE:443/ " } });
  h.render();
  h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(f.updateBatches.length, 1);
  for (const item of f.updateBatches[0]) {
    assert.equal(item.input.base_url, "HTTPS://A.EXAMPLE:443/");
    assert.deepEqual(item.input.api_key, { op: "preserve" });
    assert.deepEqual(item.input.custom_headers, {
      Authorization: { op: "preserve" },
      "X-Tenant": { op: "preserve" },
    });
  }
  assert.equal(h.node("Modal", (node) => node.props.title === "供应商设置").props.open, false);
});

test("a real group base URL change with a preserved key surfaces the server rejection", async () => {
  const f = await fixture();
  const h = await f.page();
  const group = { key: "a.example", label: "a.example", icon: {}, models: [f.first, f.second] };
  h.node("CursorModelCards").props.onGroupSettings(group);
  h.render();
  h.node("TextInput", (node) => node.props.placeholder === "留空保持不变")
    .props.onChange({ target: { value: "https://new.example/v1" } });
  h.render();
  const requests: any[] = [];
  f.api.updateModelsBatch = async (items: any[]) => {
    requests.push(plain(items));
    throw new Error("preserving the API key requires an unchanged canonical base URL");
  };
  h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(requests.length, 1);
  for (const item of requests[0]) {
    assert.equal(item.input.base_url, "https://new.example/v1");
    assert.deepEqual(item.input.api_key, { op: "preserve" });
    assert.deepEqual(item.input.custom_headers, {
      Authorization: { op: "preserve" },
      "X-Tenant": { op: "preserve" },
    });
  }
  assert.equal(f.messages.at(-1), "preserving the API key requires an unchanged canonical base URL");
  assert.equal(h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.open, true);
});

test("a group base URL change replaces the API key and keeps headers preserve", async () => {
  const f = await fixture();
  const h = await f.page();
  const group = { key: "a.example", label: "a.example", icon: {}, models: [f.first, f.second] };
  h.node("CursorModelCards").props.onGroupSettings(group);
  h.render();
  h.node("TextInput", (node) => node.props.placeholder === "留空保持不变")
    .props.onChange({ target: { value: " https://new.example/v1 " } });
  h.node("SecretTextInput", (node) => node.props.placeholder === "留空保持不变")
    .props.onChange({ target: { value: " sk-group " } });
  h.render();
  h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.onSubmit();
  await h.flush();
  h.render();
  const batch = f.updateBatches[0];
  for (const item of batch) {
    assert.equal(item.input.base_url, "https://new.example/v1");
    assert.deepEqual(item.input.api_key, { op: "replace", value: "sk-group" });
    assert.deepEqual(item.input.custom_headers, {
      Authorization: { op: "preserve" },
      "X-Tenant": { op: "preserve" },
    });
  }
});

test("a group update failure keeps the dialog open and leaves local models unchanged", async () => {
  const f = await fixture();
  const h = await f.page();
  const group = { key: "a.example", label: "a.example", icon: {}, models: [f.first, f.second] };
  h.node("CursorModelCards").props.onGroupSettings(group);
  h.render();
  h.node("TextInput", (node) => node.props.placeholder === "a.example")
    .props.onChange({ target: { value: "Blocked" } });
  h.render();
  const before = f.appStore.getSnapshot().models.map((model: any) => model.model_hash);
  f.api.updateModelsBatch = async () => { throw new Error("model conflict: target already configured"); };
  h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.onSubmit();
  await h.flush();
  h.render();
  assert.equal(f.messages.at(-1), "model conflict: target already configured");
  assert.equal(h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.open, true);
  assert.deepEqual(f.appStore.getSnapshot().models.map((model: any) => model.model_hash), before);
});

test("a mixed group keeps each model's base URL when only the group name changes", async () => {
  const f = await fixture();
  const h = await f.page();
  const otherBase = { ...f.second, base_url: "https://b.example", group_name: "Keep" };
  const group = { key: "mixed", label: "mixed", icon: {}, models: [f.first, otherBase] };
  h.node("CursorModelCards").props.onGroupSettings(group);
  h.render();
  const nameInput = h.node("TextInput", (node) => node.props.placeholder === "mixed");
  assert.equal(nameInput.props.value, "Keep");
  assert.equal(h.node("TextInput", (node) => node.props.placeholder === "留空保持不变").props.value, "");
  nameInput.props.onChange({ target: { value: "Unified" } });
  h.render();
  h.node("Modal", (node) => node.props.open && node.props.title === "供应商设置").props.onSubmit();
  await h.flush();
  h.render();
  const batch = f.updateBatches[0];
  assert.equal(batch.length, 2);
  assert.equal(batch[0].input.base_url, "https://a.example");
  assert.equal(batch[1].input.base_url, "https://b.example");
  assert.equal(batch[0].input.group_name, "Unified");
  assert.equal(batch[1].input.group_name, "Unified");
  assert.deepEqual(batch[0].input.api_key, { op: "preserve" });
  assert.deepEqual(batch[1].input.api_key, { op: "preserve" });
});

test("discovery sends explicit operations with the source hash and replacements after edits", async () => {
  const f = await fixture();
  f.first.custom_headers_enabled = true;
  const h = await f.page();
  h.node("CursorModelCards").props.onEdit(f.first);
  h.render();
  assert.equal(await h.node("CursorModelEditor").props.onDiscover(), true);
  await h.flush();
  h.render();
  assert.equal(f.discoveryPayloads.length, 1);
  const preserved = f.discoveryPayloads[0];
  assert.deepEqual(preserved, {
    base_url: f.first.base_url,
    api_key: { op: "preserve" },
    model_hash: f.first.model_hash,
    custom_headers_enabled: true,
    custom_headers: {
      Authorization: { op: "preserve" },
      "X-Tenant": { op: "preserve" },
    },
  });
  assert.equal("type" in preserved, false);
  assert.deepEqual(
    Array.from(h.node("CursorModelEditor").props.modelOptions),
    ["discovered-a", "discovered-b"],
  );

  const draft = h.node("CursorModelEditor").props.draft;
  let changed = f.modelDraft.applyApiKeyInput(draft, "••••••••", true);
  changed = f.modelDraft.applyCustomHeadersText(changed, '{"X-New":"••••••••"}');
  h.node("CursorModelEditor").props.onChange(changed);
  h.render();
  assert.equal(await h.node("CursorModelEditor").props.onDiscover(), true);
  await h.flush();
  h.render();
  const replaced = f.discoveryPayloads[1];
  assert.deepEqual(replaced.api_key, { op: "replace", value: "••••••••" });
  assert.equal(replaced.model_hash, f.first.model_hash);
  assert.deepEqual(replaced.custom_headers, { "X-New": "••••••••" });
});

test("discovery surfaces a preserved-credential rejection and waits for explicit replacement", async () => {
  const f = await fixture();
  const h = await f.page();
  h.node("CursorModelCards").props.onEdit(f.first);
  h.render();
  const editor = h.node("CursorModelEditor").props.draft;
  h.node("CursorModelEditor").props.onChange({
    ...editor,
    model: { ...editor.model, base_url: "https://changed.example/v1" },
  });
  h.render();
  f.discoveryFailure = Object.assign(
    new Error("preserving the API key requires an unchanged canonical base URL"),
    { status: 400, code: "invalid_argument" },
  );
  assert.equal(await h.node("CursorModelEditor").props.onDiscover(), false);
  await h.flush();
  h.render();
  assert.equal(
    f.messages.at(-1),
    "preserving the API key requires an unchanged canonical base URL",
  );
  assert.equal(f.discoveryPayloads.length, 1);
  assert.deepEqual(f.discoveryPayloads[0].api_key, { op: "preserve" });
  assert.equal(f.discoveryPayloads[0].model_hash, f.first.model_hash);
  assert.deepEqual(Array.from(h.node("CursorModelEditor").props.modelOptions), ["upstream-a"]);

  f.discoveryFailure = null;
  const draft = h.node("CursorModelEditor").props.draft;
  assert.deepEqual(draft.apiKey, { op: "preserve" });
  h.node("CursorModelEditor").props.onChange(
    f.modelDraft.applyApiKeyInput(draft, "sk-new", true),
  );
  h.render();
  assert.equal(await h.node("CursorModelEditor").props.onDiscover(), true);
  await h.flush();
  h.render();
  assert.deepEqual(f.discoveryPayloads[1].api_key, { op: "replace", value: "sk-new" });
  assert.equal(f.discoveryPayloads[1].model_hash, f.first.model_hash);
  assert.deepEqual(
    Array.from(h.node("CursorModelEditor").props.modelOptions),
    ["discovered-a", "discovered-b"],
  );
});

test("new model discovery uses explicit replacement with no source hash", async () => {
  const f = await fixture();
  const h = await f.page();
  h.node("CursorModelGate").props.onAdd();
  await h.flush();
  h.render();
  const draft = h.node("CursorModelEditor").props.draft;
  h.node("CursorModelEditor").props.onChange({
    ...draft,
    model: { ...draft.model, base_url: "https://fresh.example/v1" },
    apiKey: { op: "replace", value: "sk-fresh" },
  });
  h.render();
  assert.equal(await h.node("CursorModelEditor").props.onDiscover(), true);
  await h.flush();
  h.render();
  assert.deepEqual(f.discoveryPayloads[0], {
    base_url: "https://fresh.example/v1",
    api_key: { op: "replace", value: "sk-fresh" },
    model_hash: null,
    custom_headers_enabled: false,
    custom_headers: {},
  });
});

test("plugin override save adopts the canonical descriptor even when the directory refresh fails", async () => {
  const f = await fixture("zh-CN", true);
  const h = await f.page();
  h.node("CursorModelCards").props.onEditPluginModel(f.pluginModel);
  h.render();
  assert.equal(h.node("PluginModelEditor").props.model.id, f.pluginModel.id);
  const canonical = {
    ...f.pluginModel,
    displayName: "Canonical",
    customHeadersEnabled: true,
    customHeaders: { Authorization: "••••••••" },
    defaultEffort: "high",
  };
  f.setPluginSaveResult(canonical);
  f.setPluginRefreshFails(true);
  h.node("PluginModelEditor").props.onSave({
    id: f.pluginModel.id,
    displayName: "Canonical",
    tooltip: "",
    effortOptions: ["low", "high"],
    contextOptions: ["200k"],
    maxOutputTokens: null,
    defaultEffort: "high",
    defaultContext: null,
    fastModelId: "",
    supportsImages: false,
    customHeadersEnabled: true,
    customHeaders: { Authorization: "Bearer secret" },
    extraParamsEnabled: false,
    extraParams: {},
  });
  await h.flush();
  h.render();
  assert.equal(h.node("Modal").props.open, false);
  assert.equal(f.pluginSavePayloads.length, 1);
  assert.deepEqual(f.pluginSavePayloads[0].customHeaders, { Authorization: "Bearer secret" });
  const adopted = f.appStore.getSnapshot().plugins[0].providers[0].models[0];
  assert.equal(adopted.displayName, "Canonical");
  assert.deepEqual(adopted.customHeaders, { Authorization: "••••••••" });
  assert.equal(adopted.defaultEffort, "high");
  assert.equal(f.appStore.getSnapshot().error, "plugin refresh failed");
});

test("plugin override save errors keep the editor open and leave the descriptor unchanged", async () => {
  for (const [status, code, message] of [
    [400, "invalid_argument", "custom header 'Authorization' is not stored on the plugin model override"],
    [404, "not_found", "model not found: plugin model missing"],
  ] as const) {
    const f = await fixture("zh-CN", true);
    const h = await f.page();
    h.node("CursorModelCards").props.onEditPluginModel(f.pluginModel);
    h.render();
    f.setPluginSaveError(Object.assign(new Error(message), { status, code }));
    h.node("PluginModelEditor").props.onSave({ id: f.pluginModel.id });
    await h.flush();
    h.render();
    assert.equal(h.node("Modal").props.open, true);
    assert.equal(h.node("PluginModelEditor").props.model.id, f.pluginModel.id);
    assert.equal(f.messages.at(-1), message);
    assert.deepEqual(
      plain(f.appStore.getSnapshot().plugins[0].providers[0].models[0]),
      plain(f.pluginModel),
    );
    assert.equal(f.pluginSavePayloads.length, 1);
  }
});
