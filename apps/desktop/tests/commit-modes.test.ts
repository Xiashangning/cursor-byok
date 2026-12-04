import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import type {
  CommitSettingsView,
  Model,
  PluginDescriptor,
  PluginModelDescriptor,
} from "../src/shared/api.ts";

// Executes the real CommitSettingsCard: `direct` forwards to Cursor, `custom`
// runs one configured model, and an unresolved selection stays visible but
// cannot be saved. TAB is out of scope.

type Node = { type: any; props: Record<string, any> };
const compiled = new Map<string, Promise<string>>();

/** CSS Modules expose the class name as the export key; tests read that key. */
const cssModule = new Proxy({}, { get: (_target, key) => String(key) });

/** Per-mount overrides: the shared disabled-model cache, plugin reload hook,
 *  window event target and store module. */
type CardContext = {
  disabledPluginModels?: Iterable<string>;
  onRefreshPlugins?: () => void | Promise<void>;
  window?: EventTarget;
  appStore?: any;
  api?: any;
};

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
          lib: { entry, formats: ["cjs"], fileName: "commit-modes" },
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

const zh = JSON.parse(
  readFileSync(new URL("../src/i18n/locales/zh-CN.json", import.meta.url), "utf8"),
) as Record<string, string>;
const en = JSON.parse(
  readFileSync(new URL("../src/i18n/locales/en-US.json", import.meta.url), "utf8"),
) as Record<string, string>;

function translateIn(locale: string, source: string): string {
  const id = createHash("sha256").update(source).digest("hex").slice(0, 16);
  const value = (locale === "en-US" ? en : zh)[id];
  assert.ok(value, `missing ${locale} translation: ${source}`);
  return value;
}

function translate(source: string): string {
  return translateIn("zh-CN", source);
}

function model(patch: Partial<Model> & Pick<Model, "model_hash">): Model {
  return {
    model_hash: patch.model_hash,
    sort_order: patch.sort_order ?? 1,
    display_name: patch.display_name ?? patch.model_hash,
    group_name: patch.group_name ?? null,
    type: patch.type ?? "openai",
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
    anthropic_extra_params_enabled: patch.anthropic_extra_params_enabled ?? false,
    anthropic_extra_params: patch.anthropic_extra_params ?? {},
    context_window_tokens: patch.context_window_tokens ?? null,
    max_completion_tokens: patch.max_completion_tokens ?? null,
    anthropic_max_tokens: patch.anthropic_max_tokens ?? null,
    thinking_budget_tokens: patch.thinking_budget_tokens ?? null,
    supports_images: patch.supports_images ?? false,
    fast_model_id: patch.fast_model_id ?? "",
    created_at_ms: patch.created_at_ms ?? 0,
    updated_at_ms: patch.updated_at_ms ?? 0,
  };
}

const usable = model({ model_hash: "hash-usable", display_name: "Usable", model_id: "usable-1" });
const anthropic = model({
  model_hash: "hash-anthropic",
  display_name: "Anthropic",
  type: "anthropic",
  base_url: "https://api.anthropic.com",
  model_id: "claude-test",
});
const draft = model({ model_hash: "hash-draft", model_id: "" });
const missingKey = model({ model_hash: "hash-no-key", api_key: "" });
const missingUrl = model({ model_hash: "hash-no-url", base_url: "" });
const builtins = [usable, anthropic, draft, missingKey, missingUrl];

function pluginModel(
  patch: Partial<PluginModelDescriptor> & Pick<PluginModelDescriptor, "id">,
): PluginModelDescriptor {
  return {
    id: patch.id,
    pluginId: patch.pluginId ?? "qoder",
    pluginName: patch.pluginName ?? "Qoder",
    providerId: patch.providerId ?? "qoder",
    modelId: patch.modelId ?? "deepseek-chat",
    displayName: patch.displayName ?? "DeepSeek Chat",
    description: patch.description ?? null,
    quotaSummary: patch.quotaSummary ?? null,
    modelNote: patch.modelNote ?? null,
    icon: patch.icon ?? "",
    providerType: patch.providerType ?? "openai",
    maxOutputTokens: patch.maxOutputTokens ?? null,
    defaultEffort: patch.defaultEffort ?? null,
    defaultContext: patch.defaultContext ?? null,
    effortOptions: patch.effortOptions ?? [],
    contextOptions: patch.contextOptions ?? [],
    images: patch.images ?? false,
    enabled: patch.enabled ?? true,
    fastModelId: patch.fastModelId ?? null,
    customHeadersEnabled: patch.customHeadersEnabled ?? false,
    customHeaders: patch.customHeaders ?? {},
    defaultHeaders: patch.defaultHeaders ?? {},
    extraParamsEnabled: patch.extraParamsEnabled ?? false,
    extraParams: patch.extraParams ?? {},
  };
}

const pluginLive = pluginModel({ id: "qoder/model-live", displayName: "Qoder Live" });
const pluginDisabled = pluginModel({ id: "qoder/model-off", displayName: "Qoder Off", enabled: false });
const pluginIdle = pluginModel({ id: "qoder/model-idle", displayName: "Qoder Idle" });

const plugins: PluginDescriptor[] = [
  {
    id: "qoder",
    name: "Qoder",
    version: "1.0.0",
    author: "BYOK",
    icon: "",
    providers: [
      {
        id: "qoder",
        pluginId: "qoder",
        displayName: { "zh-CN": "Qoder 账号", "en-US": "Qoder account" },
        description: null,
        providerType: "openai",
        resourceType: "account",
        hasModels: true,
        configured: true,
        models: [pluginLive, pluginDisabled],
      },
      {
        id: "qoder-idle",
        pluginId: "qoder",
        displayName: "Qoder 未配置",
        description: null,
        providerType: "openai",
        resourceType: "account",
        hasModels: true,
        configured: false,
        models: [pluginIdle],
      },
    ],
    resources: [],
  },
];

const baseView: CommitSettingsView = {
  mode: "direct",
  model_id: "",
  parameters: {},
  prompt: "",
  prompt_locale: "zh-CN",
  default_prompt: "DEFAULT COMMIT PROMPT",
};

function snapshot() {
  return { models: builtins, plugins };
}

// Compile the real api module and drive its fetch wrapper, so the test proves
// the wire shape the desktop sends and accepts.
const API_ROOT = "/__byok-api__/api";

type FetchCall = { url: string; method: string; body: unknown };

async function loadApi(responses: Array<{ status?: number; body: unknown }>) {
  const code = await compile("shared/api.ts");
  const calls: FetchCall[] = [];
  const pending = [...responses];
  const fetch = async (url: string, init?: RequestInit) => {
    calls.push({
      url,
      method: init?.method ?? "GET",
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
    });
    const next = pending.shift();
    assert.ok(next, `unexpected request to ${url}`);
    return {
      ok: (next.status ?? 200) < 400,
      status: next.status ?? 200,
      statusText: "OK",
      text: async () => JSON.stringify(next.body),
      json: async () => next.body,
    };
  };
  const module = { exports: {} as any };
  runInNewContext(code, {
    module,
    exports: module.exports,
    t: (source: string) => source,
    console,
    Error,
    Promise,
    Set,
    Map,
    Object,
    Array,
    JSON,
    Math,
    Number,
    String,
    Boolean,
    URL,
    URLSearchParams,
    fetch,
    window: {
      location: { protocol: "http:", hostname: "127.0.0.1", origin: "http://127.0.0.1" },
      dispatchEvent: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
    },
    CustomEvent: class extends Event {},
    document: { documentElement: {}, createElement: () => ({}), body: { append: () => {} } },
    "__TAURI_INTERNALS__": undefined,
    require: (id: string) => {
      if (id === "../i18n/runtime") return {};
      if (id === "@tauri-apps/api/core") return { invoke: async () => null };
      if (id === "./native/externalUrl") {
        return { openExternalUrl: async () => {}, reserveExternalUrl: () => () => {} };
      }
      if (id === "./store/appStore") {
        return { appStore: { setAccessTokenRequired: () => {} } };
      }
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return { api: module.exports.api, calls };
}

function find(value: any, type: string, predicate: (node: Node) => boolean = () => true): Node[] {
  const found: Node[] = [];
  const visit = (node: any) => {
    if (!node || typeof node !== "object") return;
    if (typeof node.type === "string" && node.type === type && node.props && predicate(node)) {
      found.push(node);
    }
    for (const child of Object.values(node)) visit(child);
  };
  visit(value);
  return found;
}

// Values created inside the VM context carry that context's Object prototype,
// so compare their data rather than their identity.
function plain<T>(value: T): T {
  return JSON.parse(JSON.stringify(value));
}

function localized(value: unknown, locale: string): string {
  if (!value) return "";
  if (typeof value === "string") return value;
  const record = value as Record<string, string>;
  return record[locale] ?? record["en-US"] ?? Object.values(record)[0] ?? "";
}

function cardRequire(
  store: any,
  api: any,
  hooks: any,
  locale: string,
  message: (text: string) => void,
  context: CardContext = {},
) {
  return (id: string) => {
    if (id === "react") return hooks;
    if (id === "react/jsx-runtime") {
      return {
        jsx: (type: any, props: Record<string, any>) => ({ type, props }),
        jsxs: (type: any, props: Record<string, any>) => ({ type, props }),
        Fragment: "Fragment",
      };
    }
    if (id === "keepalive-for-react") {
      return { useEffectOnCreate: hooks.useEffectOnCreate ?? (() => {}) };
    }
    if (id === "../../shared/api") {
      if (context.api) return context.api;
      return {
        api,
        pluginText: (value: unknown, target: string) => localized(value, target),
        // The shared disabled-model cache is a live module singleton backed by
        // the plugin API; these tests drive the descriptor's own state.
        getDisabledPluginModelIds: () =>
          new Set<string>(context.disabledPluginModels ?? []),
      };
    }
    if (id === "../../i18n/store") return { useI18n: () => ({ locale, preference: "system" }) };
    if (id === "../../shared/store/appStore") {
      if (context.appStore) return context.appStore;
      return {
        useAppStore: () => store,
        appStore: {
          getSnapshot: () => store,
          // The card must reuse this existing reload action when plugin
          // availability changes; the test records the call.
          refreshPlugins: () => context.onRefreshPlugins?.(),
        },
      };
    }
    if (id === "../../shared/ui/Button") return { Button: "Button" };
    if (id === "../../shared/ui/Modal") return { Modal: "Modal" };
    if (id === "../../shared/ui/ModelSelect") return { ModelSelect: "ModelSelect" };
    if (id === "../../shared/ui/Select") return { Select: "Select" };
    if (id === "../../shared/ui/TitledCard") return { TitledCard: "TitledCard" };
    if (id === "../../shared/ui/message") return { useMessage: () => message };
    if (id === "../../shared/ui/icons") {
      return {
        claudeIcon: "claude",
        flatColorOrganizationIcon: "org",
        openAiIcon: "openai",
      };
    }
    if (id === "../../shared/utils/modelProvider") {
      return { modelProviderName: (value: Model) => value.group_name || value.base_url };
    }
    if (id.endsWith(".scss")) return cssModule;
    throw new Error(`unmocked module import in test harness: ${id}`);
  };
}

async function loadCard(
  store: any,
  api: any,
  hooks: any = {},
  locale = "zh-CN",
  message: (text: string) => void = () => {},
  code?: string,
  context: CardContext = {},
) {
  const source = code ?? await compile("features/settings/CommitSettingsCard.tsx");
  const module = { exports: {} as any };
  runInNewContext(source, {
    module,
    exports: module.exports,
    t: (source: string) => translateIn(locale, source),
    console,
    Error,
    Promise,
    Set,
    Map,
    Object,
    Array,
    JSON,
    Math,
    Number,
    String,
    Boolean,
    window: context.window ?? new EventTarget(),
    require: cardRequire(store, api, hooks, locale, message, context),
  });
  return module.exports;
}

type MountOptions = {
  view: CommitSettingsView;
  editing: boolean;
  modeDraft: CommitSettingsView["mode"];
  modelDraft: string;
  store?: ReturnType<typeof snapshot>;
  locale?: "zh-CN" | "en-US";
  code?: string;
};

/** Mounts the real card and drives it to the editor state through its own
 *  controls, never by seeding hook slots. */
async function mount(options: MountOptions) {
  const store = options.store ?? snapshot();
  const locale = options.locale ?? "zh-CN";
  const payloads: any[] = [];
  const api = {
    commitSettings: async () => options.view,
    setCommitSettings: async (payload: any) => {
      payloads.push(payload);
      return { ...options.view, ...payload };
    },
  };
  const h = liveHarness();
  const module = await loadCard(store, api, h.hooks, locale, () => {}, options.code);
  h.mount(module.CommitSettingsCard);
  await h.flush();
  if (options.editing) {
    const edit = find(h.tree(), "button", (node) => node.props.children === translateIn(locale, "编辑"))[0];
    assert.ok(edit, "read mode exposes the edit action");
    edit.props.onClick();
    h.render();
    if (options.modeDraft !== options.view.mode) {
      const select = find(h.tree(), "Select")[0];
      assert.ok(select, "edit mode exposes the destination selector");
      select.props.onChange(options.modeDraft);
      h.render();
    }
    if (options.modelDraft !== options.view.model_id && options.modeDraft === "custom") {
      const select = find(h.tree(), "ModelSelect")[0];
      assert.ok(select, "custom edit mode exposes the model selector");
      select.props.onChange(options.modelDraft);
      h.render();
    }
  }
  return {
    module,
    tree: () => h.tree(),
    render: () => h.render(),
    payloads,
    save: async () => {
      const button = find(h.tree(), "Button", (node) => node.props.variant === "primary").at(-1);
      assert.ok(button, "save button must exist while editing");
      button.props.onClick();
      await h.flush();
      return button;
    },
  };
}

/** An `EventTarget` that reports how many listeners are registered per type. */
function trackedWindow() {
  const target = new EventTarget();
  const counts = new Map<string, number>();
  const add = target.addEventListener.bind(target);
  const remove = target.removeEventListener.bind(target);
  target.addEventListener = ((type: string, listener: any, options?: any) => {
    counts.set(type, (counts.get(type) ?? 0) + 1);
    add(type, listener, options);
  }) as typeof target.addEventListener;
  target.removeEventListener = ((type: string, listener: any, options?: any) => {
    counts.set(type, Math.max(0, (counts.get(type) ?? 0) - 1));
    remove(type, listener, options);
  }) as typeof target.removeEventListener;
  return { target, count: (type: string) => counts.get(type) ?? 0 };
}

function liveHarness() {
  const slots: any[] = [];
  let cursor = 0;
  let dirty = true;
  let hidden = false;
  let component: () => Node;
  let tree: Node;
  let pending: (() => void)[] = [];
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
    useMemo(fn: () => any) {
      return fn();
    },
    useCallback(fn: any) {
      return fn;
    },
    useEffect(fn: () => void | (() => void), deps?: any[]) {
      const index = cursor++;
      const previous = slots[index];
      if (previous?.deps && deps && deps.every((dep, i) => Object.is(dep, previous.deps[i]))) return;
      slots[index] = { deps, cleanup: undefined };
      pending.push(() => {
        previous?.cleanup?.();
        slots[index].cleanup = fn();
      });
    },
    useLayoutEffect() {},
    useSyncExternalStore(_subscribe: any, read: any) {
      return read();
    },
  };
  const render = () => {
    if (hidden) return tree;
    for (let pass = 0; pass < 100; pass++) {
      dirty = false;
      cursor = 0;
      pending = [];
      tree = component();
      const effects = pending;
      effects.forEach((effect) => effect());
      if (!dirty) return tree;
    }
    throw new Error("CommitSettingsCard did not settle after 100 render passes");
  };
  return {
    hooks,
    mount(callback: () => Node) {
      component = callback;
      return render();
    },
    render,
    async flush() {
      // A macrotask boundary runs after the microtask queue is empty, so the
      // drain does not depend on a fixed tick count. Two consecutive quiet
      // rounds prove the effects a render started have also settled.
      let quiet = 0;
      for (let round = 0; round < 20; round++) {
        await new Promise<void>((resolve) => setImmediate(resolve));
        if (hidden) return tree;
        if (dirty) { render(); quiet = 0; }
        else if (++quiet >= 2) return tree;
      }
      throw new Error("component tree did not settle");
    },
    /** Mirrors the store notifying `useSyncExternalStore` subscribers. */
    notify() {
      dirty = true;
      return render();
    },
    /** Models React 19 `<Activity mode="hidden">`: state survives, effects are
     *  destroyed on hide and re-run on reveal. */
    hide() {
      slots.forEach((slot) => {
        if (!slot || typeof slot !== "object") return;
        slot.cleanup?.();
        slot.cleanup = undefined;
        slot.deps = undefined;
      });
      hidden = true;
    },
    reveal() {
      hidden = false;
      dirty = true;
      return render();
    },
    /** Runs the same cleanups React runs when the cached page is destroyed. */
    unmount() {
      hidden = true;
      slots.forEach((slot) => {
        if (!slot || typeof slot !== "object") return;
        slot.cleanup?.();
        slot.createCleanup?.();
        slot.cleanup = undefined;
        slot.deps = undefined;
      });
    },
    node(type: string, predicate: (node: Node) => boolean = () => true): Node {
      const found = find(tree, type, predicate)[0];
      assert.ok(found, `missing component ${type}`);
      return found;
    },
    tree: () => tree,
    text() {
      return JSON.stringify(tree);
    },
  };
}

async function mountLive(
  initial: CommitSettingsView,
  options: {
    locale?: "zh-CN" | "en-US";
    store?: ReturnType<typeof snapshot>;
    disabledPluginModels?: Iterable<string>;
    onRefreshPlugins?: () => void | Promise<void>;
  } = {},
) {
  const store = options.store ?? snapshot();
  const { target: window, count: listenerCount } = trackedWindow();
  let current = { ...initial };
  const payloads: any[] = [];
  const messages: string[] = [];
  const refreshes: number[] = [];
  let reads = 0;
  const api = {
    commitSettings: async () => {
      reads++;
      return { ...current };
    },
    setCommitSettings: async (payload: any) => {
      payloads.push(plain(payload));
      current = { ...current, ...payload };
      return { ...current };
    },
  };
  const h = liveHarness();
  const module = await loadCard(
    store,
    api,
    h.hooks,
    options.locale ?? "zh-CN",
    (text) => messages.push(text),
    undefined,
    {
      window,
      disabledPluginModels: options.disabledPluginModels,
      onRefreshPlugins: async () => {
        refreshes.push(1);
        await options.onRefreshPlugins?.();
        // The real store notifies subscribers after replacing the snapshot.
        h.notify();
      },
    },
  );
  h.mount(module.CommitSettingsCard);
  await h.flush();
  return {
    h,
    module,
    window,
    store,
    payloads,
    messages,
    reads: () => reads,
    refreshes: () => refreshes.length,
    listeners: listenerCount,
    current: () => current,
    setView: (next: CommitSettingsView) => { current = { ...next }; },
  };
}

test("the settings endpoint accepts custom and rejects the retired destinations", async () => {
  const custom = await loadApi([
    {
      body: {
        mode: "custom",
        model_id: "qoder/model-live",
        parameters: { fast: true },
        prompt: "",
        prompt_locale: "zh-CN",
        default_prompt: "DEFAULT",
      },
    },
    {
      body: {
        mode: "custom",
        model_id: "qoder/model-live",
        parameters: { fast: true },
        prompt: "",
        prompt_locale: "zh-CN",
        default_prompt: "DEFAULT",
      },
    },
  ]);
  const view = await custom.api.setCommitSettings({
    mode: "custom",
    model_id: "qoder/model-live",
    parameters: { fast: true },
    prompt: "",
    prompt_locale: "zh-CN",
  });
  assert.equal(view.mode, "custom");
  assert.equal(view.model_id, "qoder/model-live");
  assert.equal(view.public_url, undefined, "the view has no public endpoint field");
  assert.deepEqual(custom.calls, [{
    url: `${API_ROOT}/settings/commit`,
    method: "PUT",
    body: {
      mode: "custom",
      model_id: "qoder/model-live",
      parameters: { fast: true },
      prompt: "",
      prompt_locale: "zh-CN",
    },
  }]);

  const rejected = await loadApi([{
    status: 400,
    body: { message: "unknown variant `third_party`, expected `direct` or `custom`" },
  }]);
  await assert.rejects(
    rejected.api.setCommitSettings({
      // A stale client sending the retired destination must surface the
      // server's refusal rather than silently succeeding.
      mode: "third_party" as any,
      model_id: "hash-usable",
      parameters: {},
      prompt: "",
      prompt_locale: "zh-CN",
    }),
    /expected `direct` or `custom`/,
  );
  assert.equal(rejected.calls.length, 1);
});

test("a stale custom selection still loads instead of failing the locale write", async () => {
  const store = snapshot();
  let current: CommitSettingsView = {
    mode: "custom",
    model_id: "qoder/model-off",
    parameters: { fast: true },
    prompt: "",
    prompt_locale: "en-US",
    default_prompt: "DEFAULT",
  };
  const payloads: any[] = [];
  const messages: string[] = [];
  const api = {
    commitSettings: async () => ({ ...current }),
    setCommitSettings: async (payload: any) => {
      payloads.push(plain(payload));
      // The server fail-closes an unresolvable custom destination.
      if (payload.mode === "custom" && payload.model_id === "qoder/model-off") {
        throw new Error("commit model 'qoder/model-off' is not configured or is disabled");
      }
      current = { ...current, ...payload };
      return { ...current };
    },
  };
  const h = liveHarness();
  const module = await loadCard(store, api, h.hooks, "zh-CN", (text) => messages.push(text));
  h.mount(module.CommitSettingsCard);
  await h.flush();

  assert.equal(payloads.length, 0, "a disabled model is never rewritten just to change the prompt locale");
  assert.deepEqual(messages, [], "opening settings must not surface a save error");
  assert.ok(h.text().includes("qoder/model-off"));
  assert.equal(h.node("button", (node) => node.props.children === "编辑").props.disabled, false);
});

test("the TAB selector keeps its two independent options", async () => {
  const tab = await compile("features/settings/TabSettingsCard.tsx");
  const rendered = { exports: {} as any };
  runInNewContext(tab, {
    module: rendered,
    exports: rendered.exports,
    t: translate,
    console,
    Error,
    Object,
    Array,
    JSON,
    String,
    require: (id: string) => {
      if (id === "react/jsx-runtime") {
        return {
          jsx: (type: any, props: Record<string, any>) => ({ type, props }),
          jsxs: (type: any, props: Record<string, any>) => ({ type, props }),
          Fragment: "Fragment",
        };
      }
      if (id === "../../shared/assets/icons/cursor.svg") return { default: "cursor.svg" };
      // Reviewable leaf stubs: the assertions read the option labels, not the
      // rendered internals of these components.
      const leaves: Record<string, Record<string, string>> = {
        "../../shared/ui/Button": { Button: "Button" },
        "../../shared/ui/FormControls": { TextInput: "TextInput" },
        "../../shared/ui/Icon": { Icon: "Icon" },
        "../../shared/ui/Select": { Select: "Select" },
        "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
      };
      if (id in leaves) return leaves[id];
      if (id.endsWith(".scss")) return cssModule;
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  const tree = rendered.exports.TabSettingsCard({
    settings: { mode: "custom", address: "https://tab.example" },
    draft: { mode: "custom", address: "https://tab.example" },
    editing: true,
    saving: false,
    onDraftChange: () => {},
    onEdit: () => {},
    onCancel: () => {},
    onSave: () => {},
  });
  const select = find(tree, "Select")[0];
  assert.deepEqual(
    plain(select.props.options.map((option: any) => option.value)),
    ["direct", "custom"],
    "TAB keeps 直连/自定义 and is unaffected by the Commit contract",
  );
});

test("custom destinations are configured built-ins plus enabled plugin models", async () => {
  const module = await loadCard(snapshot(), {});
  const options = module.customCommitModelOptions(builtins, plugins, "zh-CN");
  assert.deepEqual(
    plain(options.map((option: any) => option.value)),
    ["hash-usable", "hash-anthropic", "qoder/model-live"],
    "drafts, incomplete built-ins, disabled plugin models and unconfigured providers are excluded",
  );
  assert.deepEqual(
    plain(options.map((option: any) => option.group)),
    ["https://api.example.com/v1", "https://api.anthropic.com", "Qoder 账号"],
    "plugin rows are grouped by the provider display name",
  );
  assert.equal(options[0].label, "Usable（usable-1）");
  assert.equal(options[2].label, "Qoder Live");

  const liveDisabled = module.customCommitModelOptions(
    builtins,
    plugins,
    "zh-CN",
    new Set(["qoder/model-live"]),
  );
  assert.deepEqual(
    plain(liveDisabled.map((option: any) => option.value)),
    ["hash-usable", "hash-anthropic"],
    "disabling a plugin model removes it without refetching the plugin list",
  );
});

test("the payload clears the model outside custom mode", async () => {
  const mounted = await mount({
    view: baseView,
    editing: true,
    modeDraft: "direct",
    modelDraft: "",
  });
  const build = mounted.module.commitSettingsPayload;
  assert.deepEqual(
    plain(build("direct", usable.model_hash, { context: "1m" }, "  message  ", "DEFAULT", "zh-CN")),
    { mode: "direct", model_id: "", parameters: {}, prompt: "message", prompt_locale: "zh-CN" },
  );
  assert.deepEqual(
    plain(build("custom", usable.model_hash, { context: "1m" }, "message", "DEFAULT", "zh-CN")),
    {
      mode: "custom",
      model_id: usable.model_hash,
      parameters: { context: "1m" },
      prompt: "message",
      prompt_locale: "zh-CN",
    },
  );
  assert.deepEqual(
    plain(build("custom", "qoder/model-live", { fast: true }, "DEFAULT", "DEFAULT", "zh-CN")),
    {
      mode: "custom",
      model_id: "qoder/model-live",
      parameters: { fast: true },
      prompt: "",
      prompt_locale: "zh-CN",
    },
  );
});

test("direct edit offers exactly two destinations and no model selector", async () => {
  const mounted = await mount({
    view: baseView,
    editing: true,
    modeDraft: "direct",
    modelDraft: "",
  });
  const select = find(mounted.tree(), "Select")[0];
  assert.deepEqual(
    plain(select.props.options.map((option: any) => option.value)),
    ["direct", "custom"],
  );
  assert.equal(find(mounted.tree(), "ModelSelect").length, 0);
  await mounted.save();
  assert.deepEqual(plain(mounted.payloads[0]), {
    mode: "direct",
    model_id: "",
    parameters: {},
    prompt: "",
    prompt_locale: "zh-CN",
  });
});

test("custom edit renders the grouped selector with built-in and plugin models", async () => {
  const view = {
    ...baseView,
    mode: "custom" as const,
    model_id: usable.model_hash,
    parameters: { context: "1m" },
  };
  const mounted = await mount({
    view,
    editing: true,
    modeDraft: "custom",
    modelDraft: usable.model_hash,
  });
  const select = find(mounted.tree(), "ModelSelect")[0];
  assert.ok(select, "custom edit renders the real ModelSelect");
  assert.equal(select.props.mode, "single");
  assert.deepEqual(
    plain(select.props.options.map((option: any) => option.value)),
    ["hash-usable", "hash-anthropic", "qoder/model-live"],
  );
  await mounted.save();
  assert.deepEqual(plain(mounted.payloads[0]), {
    mode: "custom",
    model_id: usable.model_hash,
    parameters: { context: "1m" },
    prompt: "",
    prompt_locale: "zh-CN",
  });
});

test("switching the destination shows or hides the model selector", async () => {
  const mounted = await mount({
    view: baseView,
    editing: true,
    modeDraft: "direct",
    modelDraft: "",
  });
  find(mounted.tree(), "Select")[0].props.onChange("custom");
  const customTree = mounted.render();
  assert.equal(find(customTree, "ModelSelect").length, 1);
  assert.ok(!JSON.stringify(customTree).includes("public_url"));

  find(customTree, "Select")[0].props.onChange("direct");
  const directTree = mounted.render();
  assert.equal(find(directTree, "ModelSelect").length, 0);
});

test("custom cannot be saved without a live model", async () => {
  const empty = await mount({
    view: baseView,
    editing: true,
    modeDraft: "custom",
    modelDraft: "",
  });
  const emptySave = find(empty.tree(), "Button", (node) => node.props.variant === "primary").at(-1);
  assert.ok(emptySave);
  assert.equal(emptySave.props.disabled, true);

  const stale = await mount({
    view: { ...baseView, mode: "custom", model_id: "removed-model" },
    editing: true,
    modeDraft: "custom",
    modelDraft: "removed-model",
  });
  const staleSave = find(stale.tree(), "Button", (node) => node.props.variant === "primary").at(-1);
  assert.ok(staleSave);
  assert.equal(staleSave.props.disabled, true, "an unusable selection must not be saved");
  assert.equal(stale.payloads.length, 0);
});

test("live GET drives the card and the locale auto-write keeps custom", async () => {
  const live = await mountLive({
    mode: "custom",
    model_id: "qoder/model-live",
    parameters: { fast: true },
    prompt: "",
    prompt_locale: "en-US",
    default_prompt: "DEFAULT",
  });

  assert.equal(live.reads(), 1, "the real load effect performed the GET");
  assert.equal(live.payloads.length, 1, "empty prompt with a different locale writes the default prompt");
  assert.deepEqual(live.payloads[0], {
    mode: "custom",
    model_id: "qoder/model-live",
    parameters: { fast: true },
    prompt: "",
    prompt_locale: "zh-CN",
  });
  assert.equal(live.current().mode, "custom");
  assert.ok(live.h.text().includes("Qoder Live"), "loaded view renders the stored plugin model");
  assert.equal(find(live.h.tree(), "ModelSelect").length, 0, "read mode never renders the model selector");
});

test("live prompt save keeps the custom destination", async () => {
  const live = await mountLive({
    mode: "custom",
    model_id: usable.model_hash,
    parameters: { context: "1m" },
    prompt: "Keep prompt",
    prompt_locale: "zh-CN",
    default_prompt: "DEFAULT",
  });
  assert.equal(live.payloads.length, 0, "a non-empty prompt in the same locale needs no rewrite");

  live.h.node("button", (node) => node.props.children === "提示词设置").props.onClick();
  live.h.render();
  live.h.node("textarea").props.onChange({ target: { value: "Edited prompt" } });
  live.h.render();
  live.h.node("Modal").props.onSubmit();
  await live.h.flush();

  assert.deepEqual(live.payloads[0], {
    mode: "custom",
    model_id: usable.model_hash,
    parameters: { context: "1m" },
    prompt: "Edited prompt",
    prompt_locale: "zh-CN",
  });
  assert.equal(live.messages.length, 1);
  assert.equal(live.current().mode, "custom");
});

test("live model switch clears stale parameters and accepts plugin ids", async () => {
  const live = await mountLive({
    mode: "custom",
    model_id: usable.model_hash,
    parameters: { context: "1m", fast: true },
    prompt: "Keep prompt",
    prompt_locale: "zh-CN",
    default_prompt: "DEFAULT",
  });

  live.h.node("button", (node) => node.props.children === "编辑").props.onClick();
  live.h.render();
  const select = find(live.h.tree(), "ModelSelect")[0];
  assert.ok(select.props.options.some((option: any) => option.value === "qoder/model-live"));
  select.props.onChange("qoder/model-live");
  live.h.render();
  live.h.node("Button", (node) => node.props.variant === "primary").props.onClick();
  await live.h.flush();

  assert.deepEqual(live.payloads[0], {
    mode: "custom",
    model_id: "qoder/model-live",
    parameters: {},
    prompt: "Keep prompt",
    prompt_locale: "zh-CN",
  });
  assert.equal(live.current().model_id, "qoder/model-live");
  assert.ok(live.h.text().includes("Qoder Live"));
});

test("a stale custom selection is recoverable through the editor", async () => {
  const live = await mountLive({
    mode: "custom",
    model_id: "removed-model",
    parameters: { fast: true },
    prompt: "Keep prompt",
    prompt_locale: "zh-CN",
    default_prompt: "DEFAULT",
  });
  assert.ok(live.h.text().includes("removed-model"));

  live.h.node("button", (node) => node.props.children === "编辑").props.onClick();
  live.h.render();
  const save = live.h.node("Button", (node) => node.props.variant === "primary");
  assert.equal(save.props.disabled, true, "the unavailable id cannot be persisted again");

  find(live.h.tree(), "ModelSelect")[0].props.onChange(anthropic.model_hash);
  live.h.render();
  live.h.node("Button", (node) => node.props.variant === "primary").props.onClick();
  await live.h.flush();

  assert.deepEqual(live.payloads[0], {
    mode: "custom",
    model_id: anthropic.model_hash,
    parameters: {},
    prompt: "Keep prompt",
    prompt_locale: "zh-CN",
  });
  assert.equal(live.payloads.some((payload: any) => payload.mode === "direct"), false);
});

// Disabling a provider's last account drops it as configured. The mutation site
// reloads the catalog; the card only renders candidates from the store snapshot.

const pluginProvider = (configured: boolean, models: PluginModelDescriptor[]) => ({
  id: "qoder",
  pluginId: "qoder",
  displayName: { "zh-CN": "Qoder 账号", "en-US": "Qoder account" },
  description: null,
  providerType: "openai",
  resourceType: "account",
  hasModels: true,
  configured,
  models,
});

/** Store snapshot whose plugin providers are recomputed from `configured`, the
 *  same flag the server derives from remaining enabled accounts. */
function pluginStore(configured: boolean, models: PluginModelDescriptor[]) {
  return {
    models: builtins,
    plugins: [{
      id: "qoder",
      name: "Qoder",
      version: "1.0.0",
      author: "BYOK",
      icon: "",
      providers: [pluginProvider(configured, models)],
      resources: [accountResource()],
    }],
  };
}

/** One account record, so the plugin page renders the real `ResourceRow` switch. */
function accountRecord(id: string) {
  return {
    id,
    state: { status: "ready" as const },
    displayName: id === "account-1" ? "a@b.c" : `${id}@b.c`,
    tier: "PRO",
    metrics: [
      { id: "weekly", label: { "zh-CN": "周额度" }, unit: "percent" as const, value: 42 },
      { id: "window", label: { "zh-CN": "5 小时窗口" }, unit: "percent" as const, value: 7 },
      { id: "reset", label: { "zh-CN": "重置卡" }, unit: "count" as const, value: 3, total: 5 },
    ],
    createdAtMs: 1_700_000_000_000,
  };
}

function accountResource(ids: string[] = ["account-1"]): PluginDescriptor["resources"][number] {
  return {
    type: "account",
    displayName: { "zh-CN": "账号", "en-US": "Account" },
    add: [],
    import: null,
    actions: [],
    canRefresh: false,
    canRemove: false,
    resources: ids.map(accountRecord),
  };
}

const accountModels = [
  pluginModel({ id: "qoder/model-live", displayName: "Qoder Live" }),
  pluginModel({ id: "qoder/model-second", displayName: "Qoder Second" }),
];

/** Replaces the store snapshot after the card's reload, like `refreshPlugins`. */
function swapSnapshot(store: any, next: ReturnType<typeof pluginStore>) {
  store.models = next.models;
  store.plugins = next.plugins;
}

test("the card renders candidates straight from the store snapshot", async () => {
  // Candidacy is derived from `provider.configured` in the snapshot; the card
  // does not own plugin reloads. These two cases pin that rendering contract for
  // an unavailable and a restored provider.
  const configured = await mount({
    view: { ...baseView, mode: "custom", model_id: usable.model_hash },
    editing: true,
    modeDraft: "custom",
    modelDraft: usable.model_hash,
    store: pluginStore(true, accountModels),
  });
  assert.deepEqual(
    plain(find(configured.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value)),
    ["hash-usable", "hash-anthropic", "qoder/model-live", "qoder/model-second"],
    "a configured provider contributes both enabled plugin models",
  );

  const unconfigured = await mount({
    view: { ...baseView, mode: "custom", model_id: usable.model_hash },
    editing: true,
    modeDraft: "custom",
    modelDraft: usable.model_hash,
    store: pluginStore(false, accountModels),
  });
  assert.deepEqual(
    plain(find(unconfigured.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value)),
    ["hash-usable", "hash-anthropic"],
    "a provider with no usable account contributes no candidates",
  );
});

test("an unavailable stored selection stays visible and unsavable", async () => {
  // Same snapshot contract, but the persisted id is the one that vanished.
  // The card must not substitute another model or switch to direct.
  for (const editing of [false, true]) {
    const mounted = await mount({
      view: {
        ...baseView,
        mode: "custom",
        model_id: "qoder/model-live",
        parameters: { context: "1m" },
      },
      editing,
      modeDraft: "custom",
      modelDraft: editing ? "qoder/model-live" : "",
      store: pluginStore(false, accountModels),
    });
    const state = editing ? "edit" : "read";
    assert.ok(mounted.tree().props, `${state}: the card renders`);
    assert.ok(
      JSON.stringify(mounted.tree()).includes("qoder/model-live"),
      `${state}: the stored id is still shown`,
    );
    if (editing) {
      assert.equal(
        find(mounted.tree(), "ModelSelect")[0].props.value,
        "qoder/model-live",
        "the draft keeps the stored id",
      );
      assert.equal(
        find(mounted.tree(), "Button", (node) => node.props.variant === "primary").at(-1)!.props.disabled,
        true,
        "the unavailable id cannot be saved",
      );
    }
    assert.deepEqual(mounted.payloads, [], `${state}: rendering never writes`);
  }
});

test("the card no longer owns plugin reloads", async () => {
  // `refreshPlugins()` re-dispatches the disabled lists, so a card
  // that reloaded on those events would re-enter itself. Ownership sits with
  // the mutation site instead; the card must not refresh on either event.
  const store = pluginStore(true, accountModels);
  const live = await mountLive(
    { ...baseView, mode: "custom", model_id: usable.model_hash },
    { store, onRefreshPlugins: () => { swapSnapshot(store, pluginStore(false, accountModels)); } },
  );
  assert.equal(live.refreshes(), 0, "mount must not reload");

  for (const event of ["cursor_plugin_accounts_changed", "cursor_plugin_models_changed"]) {
    live.window.dispatchEvent(new Event(event));
    live.window.dispatchEvent(new Event(event));
  }
  assert.equal(live.listeners("cursor_plugin_accounts_changed"), 0,
    "the card never subscribes to account events");
  await live.h.flush();
  assert.equal(live.refreshes(), 0, "plugin events must not trigger a card-owned reload");
  assert.equal(live.payloads.length, 0, "and never a write");

  live.h.unmount();
  assert.equal(live.listeners("cursor_plugin_models_changed"), 0,
    "unmount removes the model listener");
  const afterUnmount = live.refreshes();
  live.window.dispatchEvent(new Event("cursor_plugin_accounts_changed"));
  assert.equal(live.refreshes(), afterUnmount, "no handler survives unmount");
});

// Integration: real shared/api.ts and appStore.ts in one module cache. A stubbed
// store cannot reveal that refreshPlugins() dispatches the events its own
// listener consumes; only `fetch` and the DOM/Tauri edges are replaced.

type RealStack = {
  api: any;
  store: any;
  window: EventTarget;
  calls: Array<{ url: string; method: string }>;
  /** Mutates the fixtures the fake HTTP layer serves. */
  setAccountAvailable: (available: boolean) => void;
  setPluginModels: (models: PluginModelDescriptor[]) => void;
  /** Replaces the built-in models the fake `/models` endpoint serves. */
  setServerModels: (models: Model[]) => void;
  /** Seeds the server-persisted disabled account list before the first load. */
  setServerDisabledAccounts: (ids: string[]) => void;
  /** Seeds the account records the catalog serves, in render order. */
  setServerAccounts: (ids: string[]) => void;
  /** The persisted disabled list the fake server would apply right now. */
  serverDisabledAccounts: () => string[];
  /** Account PUTs in issue order, with their captured bodies. */
  accountPuts: () => Array<{ body: string[]; status: "pending" | "applied" | "rejected" }>;
  failNextPluginReload: () => void;
  /** Makes the next `/models` read fail, to produce a full-refresh failure that
   *  is not a plugin-directory failure. */
  failNextModelsRefresh: () => void;
  /** Holds the next `/models` read; the response keeps the list the server
   *  served when the request was issued. Returns the release function. */
  holdNextModelsRead: () => () => void;
  /** The state the fake `/plugins/runtime` reports; the store reads the catalog
   *  only when it observes the transition into `ready`. */
  setPluginRuntimeState: (state: "initializing" | "ready") => void;
  /** Holds the next account PUT until released, in PUT issue order, so a test can
   *  observe the caller while the write is uncommitted. Returns the release function. */
  holdNextAccountWrite: () => () => void;
  /** Holds the next lazy `/plugins/disabled-accounts` read. The response keeps
   *  the list the server served when the request was issued. */
  holdNextAccountRead: () => () => void;
  /** Holds the next lazy `/plugins/disabled-models` read, likewise stale. */
  holdNextModelRead: () => () => void;
  /** Seeds the server-persisted disabled model list before the first load. */
  setServerDisabledModels: (ids: string[]) => void;
  /** The persisted disabled model list the fake server would apply right now. */
  serverDisabledModels: () => string[];
  /** Model PUTs in issue order, with their captured bodies. */
  modelPuts: () => Array<{ body: string[]; status: "pending" | "applied" | "rejected" }>;
  /** Holds the next model PUT; the previous write settles before the next one
   *  is sent. Returns the release function. */
  holdNextModelWrite: () => () => void;
  failNextModelWrite: () => void;
  /** Holds the next `/plugins` read. The response keeps the catalog the server
   *  served when the request was issued; `fail` turns that held response into a
   *  late failure instead. */
  holdNextCatalogRead: () => { release: () => void; fail: () => void };
  /** Makes the next `/settings/ports` PATCH fail, to produce an error that a
   *  plugin reload must not clear. */
  failNextPortPatch: (message?: string) => void;
  failNextAccountWrite: () => void;
  /** `/plugins` reads. A toggle may read the catalog exactly once, and only
   *  after its own PUT has been applied by the fake server. */
  catalogGets: () => number;
  refreshCalls: () => number;
  /** Live listeners currently registered on the shared window, by event type. */
  listenerCount: (type: string) => number;
  close: () => void;
};

async function loadRealStack(): Promise<RealStack> {
  const [apiCode, storeCode] = await Promise.all([
    compile("shared/api.ts"),
    compile("shared/store/appStore.ts"),
  ]);

  const { target: window, count: listenerCount } = trackedWindow();
  (window as any).location = { protocol: "http:", hostname: "127.0.0.1", origin: "http://127.0.0.1" };

  // `accountAvailable === false` leaves the provider without a usable account, so
  // the server stops treating it as configured, same as disabling its last account.
  let accountAvailable = true;
  let pluginModels = accountModels;
  let resourceIds = ["account-1"];
  let disabledAccounts: string[] = [];
  let disabledModels: string[] = [];
  let serverModels = builtins;
  let failNext = false;
  let failNextAccountWrite = false;
  let failNextModelWrite = false;
  let failNextPort = false;
  let portFailureMessage = "ports write failed";
  let failNextModels = false;
  let pluginRuntimeState: "initializing" | "ready" = "ready";
  let catalogGets = 0;
  const accountPuts: Array<{ body: string[]; status: "pending" | "applied" | "rejected" }> = [];
  const modelPuts: Array<{ body: string[]; status: "pending" | "applied" | "rejected" }> = [];
  // A write or a lazy read can be held independently, so the test decides when
  // each response settles and can force the adversarial order deterministically.
  const held = () => {
    let open!: () => void;
    const closed = new Promise<void>((resolve) => { open = resolve; });
    return { closed, open };
  };
  const accountWriteGates: Array<ReturnType<typeof held>> = [];
  const modelWriteGates: Array<ReturnType<typeof held>> = [];
  const catalogReads: Array<{ gate: ReturnType<typeof held>; fail: boolean }> = [];
  let accountReadGate: ReturnType<typeof held> | null = null;
  let modelReadGate: ReturnType<typeof held> | null = null;
  let modelsReadGate: ReturnType<typeof held> | null = null;

  const calls: Array<{ url: string; method: string }> = [];
  // Past this many catalog fetches the fake HTTP layer fails, so a self-sustaining
  // refresh loop ends through the store's error path instead of hanging the harness.
  const CATALOG_FETCH_LIMIT = 5;
  let catalogFetches = 0;
  const jsonResponse = (body: unknown, status = 200) => ({
    ok: status < 400,
    status,
    statusText: "OK",
    text: async () => JSON.stringify(body),
    json: async () => body,
  });

  const fetchStub = async (url: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    calls.push({ url, method });
    if (String(url).endsWith("/plugins")) {
      catalogGets += 1;
      catalogFetches += 1;
      if (catalogFetches > CATALOG_FETCH_LIMIT) {
        return jsonResponse({ message: "catalog fetch loop guard" }, 500);
      }
      // The snapshot is what the server held when the read was issued: a read
      // that resolves later still carries that older catalog.
      const served = [{
        id: "qoder", name: "Qoder", version: "1.0.0", author: "BYOK", icon: "",
        providers: [pluginProvider(
          accountAvailable && resourceIds.some((id) => !disabledAccounts.includes(id)),
          pluginModels,
        )],
        resources: [accountResource(resourceIds)],
      }];
      const reservation = catalogReads.shift();
      if (reservation) {
        await reservation.gate.closed;
        if (reservation.fail) return jsonResponse({ message: "catalog response failed late" }, 500);
      }
      if (failNext) { failNext = false; return jsonResponse({ message: "plugin catalog unavailable" }, 500); }
      return jsonResponse(served);
    }
    if (String(url).includes("/plugins/disabled-models")) {
      if (method === "PUT") {
        const body: string[] = JSON.parse(String(init?.body ?? "{}")).modelIds ?? [];
        const put: { body: string[]; status: "pending" | "applied" | "rejected" } =
          { body: [...body], status: "pending" };
        modelPuts.push(put);
        const gate = modelWriteGates.shift();
        if (gate) await gate.closed;
        if (failNextModelWrite) {
          failNextModelWrite = false;
          put.status = "rejected";
          return jsonResponse({ message: "model write rejected" }, 500);
        }
        disabledModels = [...body];
        put.status = "applied";
        return jsonResponse(disabledModels);
      }
      const served = [...disabledModels];
      const gate = modelReadGate;
      if (gate) modelReadGate = null;
      if (gate) await gate.closed;
      return jsonResponse(served);
    }
    if (String(url).includes("/plugins/disabled-accounts")) {
      if (method === "PUT") {
        // Model the server applying the write at the end of the request: the
        // catalog keeps serving the previous list until this resolves.
        const body: string[] = JSON.parse(String(init?.body ?? "{}")).accountIds ?? [];
        const put: { body: string[]; status: "pending" | "applied" | "rejected" } =
          { body: [...body], status: "pending" };
        accountPuts.push(put);
        const gate = accountWriteGates.shift();
        if (gate) await gate.closed;
        if (failNextAccountWrite) {
          failNextAccountWrite = false;
          put.status = "rejected";
          return jsonResponse({ message: "account write rejected" }, 500);
        }
        disabledAccounts = [...body];
        put.status = "applied";
        return jsonResponse(disabledAccounts);
      }
      // The body is what the server held when the read was issued: a read that
      // resolves later still carries that older snapshot.
      const served = [...disabledAccounts];
      const gate = accountReadGate;
      if (gate) accountReadGate = null;
      if (gate) await gate.closed;
      return jsonResponse(served);
    }
    if (String(url).includes("/settings/commit")) {
      return jsonResponse({
        mode: "custom", model_id: "qoder/model-live", parameters: {},
        prompt: "Keep prompt", prompt_locale: "zh-CN", default_prompt: "DEFAULT",
      });
    }
    // The real `appStore.refresh()` loads built-in models alongside the plugin
    // catalog; serve them so candidates exercise the production path. A held
    // read returns the list the server held when the request was issued.
    if (String(url).endsWith("/models")) {
      const served = serverModels;
      const fail = failNextModels;
      failNextModels = false;
      const gate = modelsReadGate;
      modelsReadGate = null;
      if (gate) await gate.closed;
      if (fail) return jsonResponse({ message: "models unavailable" }, 500);
      return jsonResponse(served);
    }
    if (String(url).endsWith("/llm-calls?limit=200")) return jsonResponse([]);
    if (String(url).includes("/overview")) {
      return jsonResponse({
        metrics: {
          llm_calls: 0, successful_calls: 0, failed_calls: 0, token_usage: 0,
          prompt_tokens: 0, input_tokens: 0, cache_read_tokens: 0,
          cache_write_tokens: 0, output_tokens: 0,
        },
        token_usage_granularity: "day",
        token_usage_series: [],
      });
    }
    if (String(url).endsWith("/settings/observability")) return jsonResponse({ detailed: false });
    if (String(url).endsWith("/settings/ports")) {
      if (method === "PATCH" && failNextPort) {
        failNextPort = false;
        return jsonResponse({ message: portFailureMessage }, 500);
      }
      return jsonResponse({ proxy_port: 0, service_port: 0 });
    }
    if (String(url).endsWith("/harness/cursor/status")) {
      return jsonResponse({ ca: "ready", integration: "disabled", configured_models: 0 });
    }
    if (String(url).endsWith("/plugins/runtime")) {
      return jsonResponse({ state: pluginRuntimeState, version: "test" });
    }
    return jsonResponse({});
  };

  const cache = new Map<string, { exports: any }>();
  const documentStub = {
    documentElement: {},
    createElement: () => ({ click() {}, remove() {} }),
    body: { append() {} },
  };
  const evalModule = (id: string, code: string) => {
    const cached = cache.get(id);
    if (cached) return cached.exports;
    const module = { exports: {} as any };
    cache.set(id, module);
    runInNewContext(code, {
      module,
      exports: module.exports,
      console,
      Error,
      Promise,
      Set,
      Map,
      Object,
      Array,
      JSON,
      Math,
      Number,
      String,
      Boolean,
      Date,
      URL,
      URLSearchParams,
      reflect: undefined,
      fetch: fetchStub,
      window,
      CustomEvent: class extends Event {},
      document: documentStub,
      "__TAURI_INTERNALS__": undefined,
      require: (spec: string) => {
        if (spec === "../api") return evalModule("api", apiCode);
        if (spec === "./store/appStore") return evalModule("store", storeCode);
        if (spec === "../theme/theme") {
          return { appliedTheme: () => "default-dark", isThemeId: () => true, applyTheme: () => {} };
        }
        if (spec === "../settings/desktopSettings") {
          return {
            readDesktopSettings: async () => ({
              silent_start: false,
              show_dock_icon: true,
              theme: "default-dark",
              locale: "system",
            }),
            updateDesktopSettings: async () => ({}),
          };
        }
        if (spec === "./native/externalUrl") {
          return { openExternalUrl: async () => {}, reserveExternalUrl: () => () => {} };
        }
        if (spec === "@tauri-apps/api/core") return { invoke: async () => null };
        if (spec === "react") return { useSyncExternalStore: (_s: any, read: any) => read() };
        if (spec === "../i18n/runtime") return {};
        throw new Error(`unexpected require: ${spec}`);
      },
    });
    return module.exports;
  };

  // Production import order: the store is imported first and pulls api in,
  // so the circular `api -> appStore` binding resolves exactly as it does at
  // runtime.
  const storeModule = evalModule("store", storeCode);
  const apiModule = evalModule("api", apiCode);

  const refreshPlugins = storeModule.appStore.refreshPlugins.bind(storeModule.appStore);
  let refreshCalls = 0;
  storeModule.appStore.refreshPlugins = async () => {
    refreshCalls += 1;
    return refreshPlugins();
  };

  return {
    api: apiModule,
    store: storeModule,
    window,
    calls,
    setAccountAvailable: (available) => { accountAvailable = available; },
    setPluginModels: (models) => { pluginModels = models; },
    setServerDisabledAccounts: (ids) => { disabledAccounts = [...ids]; },
    setServerDisabledModels: (ids) => { disabledModels = [...ids]; },
    setServerModels: (models) => { serverModels = models; },
    setServerAccounts: (ids) => { resourceIds = [...ids]; },
    serverDisabledAccounts: () => [...disabledAccounts],
    serverDisabledModels: () => [...disabledModels],
    accountPuts: () => accountPuts.map((put) => ({ body: [...put.body], status: put.status })),
    modelPuts: () => modelPuts.map((put) => ({ body: [...put.body], status: put.status })),
    failNextPluginReload: () => { failNext = true; },
    failNextModelsRefresh: () => { failNextModels = true; },
    holdNextModelsRead: () => {
      const gate = held();
      modelsReadGate = gate;
      return gate.open;
    },
    setPluginRuntimeState: (state) => { pluginRuntimeState = state; },
    holdNextAccountWrite: () => {
      const gate = held();
      accountWriteGates.push(gate);
      return gate.open;
    },
    holdNextModelWrite: () => {
      const gate = held();
      modelWriteGates.push(gate);
      return gate.open;
    },
    holdNextCatalogRead: () => {
      const gate = held();
      const reservation = { gate, fail: false };
      catalogReads.push(reservation);
      return {
        release: gate.open,
        fail: () => { reservation.fail = true; gate.open(); },
      };
    },
    holdNextAccountRead: () => {
      const gate = held();
      accountReadGate = gate;
      return gate.open;
    },
    holdNextModelRead: () => {
      const gate = held();
      modelReadGate = gate;
      return gate.open;
    },
    failNextAccountWrite: () => { failNextAccountWrite = true; },
    failNextModelWrite: () => { failNextModelWrite = true; },
    failNextPortPatch: (message = "ports write failed") => {
      failNextPort = true;
      portFailureMessage = message;
    },
    catalogGets: () => catalogGets,
    refreshCalls: () => refreshCalls,
    /** Live listeners currently registered on the shared window, by event type. */
    listenerCount,
    close: () => { cache.clear(); },
  };
}

type RealStackMount = {
  stack: RealStack;
  h: ReturnType<typeof liveHarness>;
  card: any;
  pluginPage: any;
};

/** Mounts the real Commit card and plugin panel against one real store; the
 *  seed values stand in for an earlier plugin load. */
async function mountRealPages(
  seed: {
    disabledAccounts?: string[];
    accounts?: string[];
    prepare?: (stack: RealStack) => void;
  } = {},
): Promise<RealStackMount> {
  const stack = await loadRealStack();
  if (seed.accounts) stack.setServerAccounts(seed.accounts);
  if (seed.disabledAccounts) {
    stack.setServerDisabledAccounts(seed.disabledAccounts);
    stack.api.updateCachedDisabledStates([], seed.disabledAccounts);
  }
  seed.prepare?.(stack);
  // The real `refresh()` loads models, plugins, calls, overview and settings
  // through the production code paths.
  await stack.store.appStore.refresh();
  const h = liveHarness();
  const card = await loadCard({}, {}, h.hooks, "zh-CN", () => {}, undefined, {
    window: stack.window,
    api: stack.api,
    appStore: stack.store,
  });
  h.mount(card.CommitSettingsCard);
  await h.flush();
  return { stack, h, card, pluginPage: null };
}

const jsxRuntime = {
  jsx: (type: any, props: Record<string, any>) => ({ type, props }),
  jsxs: (type: any, props: Record<string, any>) => ({ type, props }),
  Fragment: "Fragment",
};

/** Loads the real plugin settings panel so `toggleAccount` runs production code. */
async function loadPluginPanel(stack: RealStack, h: any) {
  return loadModuleWith("features/plugins/PluginResourcePanels.tsx", (id) => {
    if (id === "react") return h.hooks;
    if (id === "react/jsx-runtime") return jsxRuntime;
    if (id === "../../shared/api") return stack.api;
    if (id === "../../shared/store/appStore") return stack.store;
    if (id === "../../i18n/store") return { useI18n: () => ({ locale: "zh-CN" }) };
    if (id === "../../shared/ui/message") return { useMessage: () => () => {} };
    if (id === "../../shared/utils/numberFormat") {
      return { formatInteger: (value: number) => String(Math.round(value)) };
    }
    // Reviewable leaf stubs: the assertions drive these components' props, not
    // their rendered internals.
    const leaves: Record<string, Record<string, string>> = {
      "../../shared/ui/Button": { Button: "Button" },
      "../../shared/ui/Card": { Card: "Card" },
      "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
      "../../shared/ui/FormControls": { FormField: "FormField", TextInput: "TextInput" },
      "../../shared/ui/Icon": { Icon: "Icon" },
      "../../shared/ui/icons": { refreshIcon: "refreshIcon", trashIcon: "trashIcon" },
      "../../shared/ui/Modal": { Modal: "Modal" },
      "../../shared/ui/Switch": { Switch: "Switch" },
      "../../shared/ui/TooltipTrigger": { TooltipTrigger: "TooltipTrigger" },
    };
    if (id in leaves) return leaves[id];
    if (id.endsWith(".scss")) return cssModule;
    throw new Error(`unmocked module import in test harness: ${id}`);
  }, stack.window);
}

/** Invokes same-module components that the JSX mock would otherwise leave as
 *  uninvoked functions, each with its own hook slots, then runs their effects. */
function deepHarness() {
  type Instance = { state: any[]; deps: any[][]; cleanups: Array<(() => void) | undefined> };
  const instances = new Map<(...args: any[]) => any, Instance>();
  const effectQueue: Array<{ instance: Instance; index: number; run: () => any; deps?: any[] }> = [];
  let dirty = true;
  let hidden = false;
  let tree: any;
  let component: (() => any) | null = null;

  // One dispatcher shared by every component in the module. While a component
  // body runs, `rendering` points at that component's own slot array, so nested
  // components (ResourceList -> ResourceRow) keep independent state.
  let rendering: Instance | null = null;
  let cursor = 0;
  const instanceFor = (type: (...args: any[]) => any): Instance => {
    let instance = instances.get(type);
    if (!instance) {
      instance = { state: [], deps: [], cleanups: [] };
      instances.set(type, instance);
    }
    return instance;
  };

  const hooks = {
    useState(initial: any) {
      const self = rendering!;
      const index = cursor++;
      if (!(index in self.state)) {
        self.state[index] = typeof initial === "function" ? initial() : initial;
      }
      return [self.state[index], (next: any) => {
        const value = typeof next === "function" ? next(self.state[index]) : next;
        if (!Object.is(value, self.state[index])) {
          self.state[index] = value;
          dirty = true;
        }
      }];
    },
    useRef(initial: any) {
      const self = rendering!;
      const index = cursor++;
      if (!(index in self.state)) self.state[index] = { current: initial };
      return self.state[index];
    },
    useMemo(fn: () => any) { return fn(); },
    useCallback(fn: any) { return fn; },
    useEffect(run: () => void | (() => void), deps?: any[]) {
      effectQueue.push({ instance: rendering!, index: cursor++, run, deps });
    },
    useLayoutEffect() {},
    useSyncExternalStore(_subscribe: any, read: any) { return read(); },
  };

  const expand = (node: any): any => {
    if (Array.isArray(node)) return node.map(expand);
    if (!node || typeof node !== "object") return node;
    if (typeof node.type === "function") {
      const type = node.type;
      const instance = instanceFor(type);
      const previousRendering = rendering;
      const previousCursor = cursor;
      rendering = instance;
      cursor = 0;
      let result: any;
      try {
        result = type(node.props ?? {});
      } finally {
        rendering = previousRendering;
        cursor = previousCursor;
      }
      return expand(result);
    }
    const props = node.props;
    if (!props) return node;
    // `PageContent` receives its sections as data, not as children. Expand each
    // section's content too, or a page module's own components would never run.
    const sections = Array.isArray(props.sections)
      ? props.sections.map((section: any) =>
          section && typeof section === "object" && "content" in section
            ? { ...section, content: expand(section.content) }
            : section)
      : props.sections;
    return {
      ...node,
      props: { ...props, children: expand(props.children), action: expand(props.action), sections },
    };
  };

  const runEffects = () => {
    for (const entry of effectQueue.splice(0)) {
      const previousDeps = entry.instance.deps[entry.index];
      const same = previousDeps && entry.deps && entry.deps.length === previousDeps.length
        && entry.deps.every((dep, index) => Object.is(dep, previousDeps[index]));
      if (same) continue;
      entry.instance.cleanups[entry.index]?.();
      entry.instance.deps[entry.index] = entry.deps ?? [];
      entry.instance.cleanups[entry.index] = entry.run() as (() => void) | undefined;
    }
  };

  const render = () => {
    if (hidden || !component) return tree;
    for (let pass = 0; pass < 100; pass++) {
      dirty = false;
      effectQueue.length = 0;
      tree = expand(component());
      runEffects();
      if (!dirty) return tree;
    }
    throw new Error("the mounted page did not settle after 100 render passes");
  };

  const dropEffects = (clearState: boolean) => {
    instances.forEach((instance) => {
      instance.cleanups.forEach((cleanup) => cleanup?.());
      instance.cleanups = [];
      instance.deps = [];
    });
    if (clearState) instances.clear();
  };

  return {
    hooks,
    mount(callback: () => any) {
      component = callback;
      return render();
    },
    render,
    async flush() {
      // A macrotask boundary runs after the microtask queue is empty, so the
      // drain does not depend on a fixed tick count. Two consecutive quiet
      // rounds prove the effects a render started have also settled.
      let quiet = 0;
      for (let round = 0; round < 20; round++) {
        await new Promise<void>((resolve) => setImmediate(resolve));
        if (hidden) return tree;
        if (dirty) { render(); quiet = 0; }
        else if (++quiet >= 2) return tree;
      }
      throw new Error("component tree did not settle");
    },
    tree: () => tree,
    /** Activity `hidden`: every effect is destroyed, state is kept. */
    hide() {
      dropEffects(false);
      hidden = true;
    },
    reveal() {
      hidden = false;
      dirty = true;
      return render();
    },
    unmount() {
      hidden = true;
      dropEffects(true);
    },
  };
}

/** Mounts the real `PluginSettingsPanel` with the fixture plugin. */
async function mountPluginPage(stack: RealStack) {
  const h = deepHarness();
  const module = await loadPluginPanel(stack, h);
  const plugin = stack.store.appStore.getSnapshot().plugins[0];
  // Wrap in an element so `expand` gives PluginSettingsPanel its own instance.
  h.mount(() => ({ type: module.PluginSettingsPanel, props: { plugin } }));
  await h.flush();
  return h;
}

/** Applies the same `{name}` substitution the real `t()` performs. */
function interpolate(text: string, params?: Record<string, unknown>): string {
  if (!params) return text;
  let result = text;
  for (const [key, value] of Object.entries(params)) result = result.split(`{${key}}`).join(String(value));
  return result;
}

async function loadModuleWith(
  relative: string,
  requireImpl: (id: string) => any,
  window: EventTarget = new EventTarget(),
): Promise<any> {
  const code = await compile(relative);
  const module = { exports: {} as any };
  runInNewContext(code, {
    module,
    exports: module.exports,
    t: (source: string, params?: Record<string, unknown>) => interpolate(translate(source), params),
    console,
    Error,
    Promise,
    Set,
    Map,
    Object,
    Array,
    JSON,
    Math,
    Number,
    String,
    Boolean,
    Date,
    window,
    require: requireImpl,
  });
  return module.exports;
}

/** Mounts the real `PluginManagementPage` with the fixture plugins, expanding
 *  the page's section content and the real settings panel it opens. */
async function mountManagementPage(stack: RealStack) {
  const h = deepHarness();
  const panel = await loadPluginPanel(stack, h);
  const module = await loadModuleWith("features/plugins/PluginManagementPage.tsx", (id) => {
    if (id === "react") return h.hooks;
    if (id === "react/jsx-runtime") return jsxRuntime;
    if (id === "../../shared/api") return stack.api;
    if (id === "../../shared/store/appStore") return stack.store;
    if (id === "../../i18n/store") return { useI18n: () => ({ locale: "zh-CN" }) };
    if (id === "../../shared/ui/message") return { useMessage: () => () => {} };
    if (id === "./PluginResourcePanels") return panel;
    if (id === "../../shared/utils/numberFormat") {
      return { formatInteger: (value: number) => String(Math.round(value)) };
    }
    // Reviewable leaf stubs: the assertions drive these components' props, not
    // their rendered internals.
    const leaves: Record<string, Record<string, string>> = {
      "../../shell/layout/PageContent": { PageContent: "PageContent" },
      "../../shell/PageActions": { PageActions: "PageActions" },
      "../../shared/ui/ActionMenu": { ActionMenu: "ActionMenu" },
      "../../shared/ui/Button": { Button: "Button" },
      "../../shared/ui/Card": { Card: "Card" },
      "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
      "../../shared/ui/Icon": { Icon: "Icon" },
      "../../shared/ui/icons": { addIcon: "addIcon" },
      "../../shared/ui/Modal": { Modal: "Modal" },
      "../../shared/ui/TooltipTrigger": { TooltipTrigger: "TooltipTrigger" },
      "../../shared/ui/TruncatedButton": { TruncatedButton: "TruncatedButton" },
    };
    if (id in leaves) return leaves[id];
    if (id.endsWith(".scss")) return cssModule;
    throw new Error(`unmocked module import in test harness: ${id}`);
  }, stack.window);
  h.mount(() => ({ type: module.PluginManagementPage, props: {} }));
  await h.flush();
  return h;
}

/** Text rendered by a single element's children (numbers included). */
function elementText(node: unknown): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(elementText).join("");
  if (!node || typeof node !== "object") return "";
  const props = (node as Node).props;
  return props ? elementText(props.children) : "";
}

/** Text rendered anywhere in the tree, including section data. */
function treeText(node: unknown): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(treeText).join("\n");
  if (!node || typeof node !== "object") return "";
  return Object.values(node).map(treeText).join("\n");
}

test("the settings page observes no plugin event while hidden", async () => {
  // React 19 `<Activity>` destroys the hidden subtree's effects, so ownership of
  // the refresh sits at the mutation site; this test pins that lifecycle.
  const { stack, h } = await mountRealPages();
  try {
    const before = stack.refreshCalls();
    assert.equal(stack.listenerCount("cursor_plugin_models_changed"), 1,
      "the mounted card owns exactly one model listener");
    h.hide();
    assert.equal(stack.listenerCount("cursor_plugin_models_changed"), 0,
      "hiding destroys the card's effect, so its listener is gone");
    stack.window.dispatchEvent(new Event("cursor_plugin_accounts_changed"));
    assert.equal(stack.refreshCalls(), before, "a hidden page runs no effects");
    h.reveal();
    await h.flush();
    assert.equal(stack.listenerCount("cursor_plugin_models_changed"), 1,
      "revealing re-runs the effect and restores its listener");
    assert.equal(stack.refreshCalls(), before, "revealing alone does not reload");
  } finally {
    h.unmount();
    stack.close();
  }
});

// The card must show no money or estimate. Match symbols and CJK money words as
// substrings, ASCII words on word boundaries, and never by numeric pattern.
const MONEY_SYMBOLS = ["$", "¥", "￥", "€", "£"];
const MONEY_WORDS = ["USD", "CNY", "RMB", "price", "cost", "currency", "estimate"];
const MONEY_CJK = [
  "金额", "货币", "单价", "价格", "费用", "成本", "估算", "价值估算", "美元", "人民币",
];

const MONEY_WORD_PATTERNS = MONEY_WORDS.map((word) =>
  new RegExp(`\\b${word}\\b`, "i"));

function moneyMarkersIn(text: string): string[] {
  const found: string[] = [];
  for (const symbol of MONEY_SYMBOLS) if (text.includes(symbol)) found.push(symbol);
  for (const [index, pattern] of MONEY_WORD_PATTERNS.entries()) {
    if (pattern.test(text)) found.push(MONEY_WORDS[index]);
  }
  for (const word of MONEY_CJK) if (text.includes(word)) found.push(word);
  return found;
}

// Text the card displays: children, labels/titles/value text, a11y labels and
// option labels. Class names, component names and icon ids are excluded.
function displayedText(tree: unknown): string {
  const found: string[] = [];
  const visit = (node: unknown) => {
    if (typeof node === "string") { found.push(node); return; }
    if (Array.isArray(node)) { node.forEach(visit); return; }
    if (!node || typeof node !== "object") return;
    const props = (node as Node).props;
    if (!props) return;
    for (const name of ["label", "title", "value", "ariaLabel"] as const) {
      if (typeof props[name] === "string") found.push(props[name]);
    }
    if (Array.isArray(props.options)) {
      for (const option of props.options) {
        if (option && typeof option.label === "string") found.push(option.label);
      }
    }
    visit(props.children);
    visit(props.action);
  };
  visit(tree);
  return found.join("\n");
}

test("refreshing plugins does not re-enter its own account events", async () => {
  // refreshPlugins() ends in updateCachedDisabledStates(), which dispatches the
  // same event; one explicit refresh must settle without re-entering.
  const { stack, h } = await mountRealPages();
  try {
    const before = stack.refreshCalls();
    const getCallsBefore = stack.catalogGets();
    await stack.store.appStore.refreshPlugins();
    await h.flush();

    assert.equal(stack.refreshCalls() - before, 1,
      "one explicit refresh runs exactly one reload");
    assert.equal(stack.catalogGets() - getCallsBefore, 1,
      "one reload issues exactly one /plugins GET");
    await h.flush();
    assert.equal(stack.refreshCalls() - before, 1,
      "the reload's own account event must not start another reload");
    assert.equal(stack.catalogGets() - getCallsBefore, 1,
      "and must not issue a second catalog read");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("an account toggled on the plugin page updates the hidden Commit card", async () => {
  // Activity hides the page and destroys its effects, so the mutation owner must
  // refresh the shared store instead of relying on a page-level listener.
  const { stack, h } = await mountRealPages();
  try {
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      true,
      "fixture starts configured",
    );
    // The settings page is hidden exactly like `Activity mode="hidden"` hides a
    // keep-alive page: its effects are gone, so it cannot observe any event.
    h.hide();
    stack.setAccountAvailable(false);

    // The plugin page is the page the user is actually looking at. Its real
    // `toggleAccount` is what production runs.
    const page = await mountPluginPage(stack);
    const toggle = find(page.tree(), "Switch")[0];
    assert.ok(toggle, "the plugin page renders the account switch");
    toggle.props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await page.flush();

    page.unmount();

    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "the owner's toggle must reload the shared catalog, so other pages read fresh data",
    );
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].models.length,
      accountModels.length,
      "the catalog reload is the only thing that changed; the fixture still lists both models",
    );

    // Reveal the settings page: it must render from the refreshed snapshot.
    h.reveal();
    await h.flush();
    h.node("button", (node) => node.props.children === "编辑").props.onClick();
    h.render();
    const values = plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value));
    assert.deepEqual(values, ["hash-usable", "hash-anthropic"],
      "the hidden page's stale plugin candidates are gone after reveal");
    assert.equal(
      h.node("Button", (node) => node.props.variant === "primary").props.disabled,
      true,
      "the stored unavailable id still cannot be saved",
    );
  } finally {
    h.unmount();
    stack.close();
  }
});

test("the account toggle issues one catalog reload and never loops", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setAccountAvailable(false);
    const page = await mountPluginPage(stack);
    const before = stack.refreshCalls();
    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 250));
    await page.flush();

    assert.equal(stack.refreshCalls() - before, 1,
      "one toggle reloads the catalog exactly once");
    const catalogGets = stack.calls.filter((call) => call.method === "GET"
      && call.url.endsWith("/plugins")).length;
    assert.ok(catalogGets <= 3,
      `a single toggle must not keep fetching /plugins, saw ${catalogGets}`);
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a failed catalog reload keeps the last good snapshot and reports no success", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setAccountAvailable(false);
    const page = await mountPluginPage(stack);
    stack.failNextPluginReload();
    const errors: string[] = [];
    stack.store.appStore.subscribe(() => {
      const error = stack.store.appStore.getSnapshot().error;
      if (error) errors.push(error);
    });

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await page.flush();

    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      true,
      "a failed reload must keep the previous snapshot instead of claiming the account change landed",
    );
    assert.deepEqual(errors, ["plugin catalog unavailable"],
      "the failure surfaces through the store's error channel");
    h.reveal();
    await h.flush();
    h.node("button", (node) => node.props.children === "编辑").props.onClick();
    h.render();
    const values = plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value));
    assert.ok(values.includes("qoder/model-live"),
      "with the stale-but-good snapshot the model stays listed; the server still rejects it");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("an account toggle while the settings page is visible keeps the draft", async () => {
  const { stack, h } = await mountRealPages();
  try {
    h.node("button", (node) => node.props.children === "编辑").props.onClick();
    h.render();
    find(h.tree(), "ModelSelect")[0].props.onChange("hash-anthropic");
    h.render();

    stack.setAccountAvailable(false);
    const page = await mountPluginPage(stack);
    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await h.flush();

    const select = find(h.tree(), "ModelSelect")[0];
    assert.equal(select.props.value, "hash-anthropic", "the unsaved draft is not reset");
    assert.equal(
      h.node("Button", (node) => node.props.variant === "primary").props.disabled,
      false,
      "a still-available draft remains savable",
    );
    const commitPuts = stack.calls.filter((call) => call.method === "PUT"
      && call.url.includes("/settings/commit")).length;
    assert.equal(commitPuts, 0, "the catalog reload must not persist the draft");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("the catalog reload stops after both pages unmount", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setAccountAvailable(false);
    const page = await mountPluginPage(stack);
    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await page.flush();

    page.unmount();
    h.unmount();
    assert.equal(stack.listenerCount("cursor_plugin_accounts_changed"), 0,
      "unmounting both pages removes every account listener");
    assert.equal(stack.listenerCount("cursor_plugin_models_changed"), 0,
      "unmounting both pages removes every model listener");
    const settled = stack.refreshCalls();
    const catalogSettled = stack.catalogGets();

    stack.window.dispatchEvent(new Event("cursor_plugin_accounts_changed"));
    stack.window.dispatchEvent(new Event("cursor_plugin_models_changed"));
    await h.flush();

    assert.equal(stack.refreshCalls(), settled, "no reload may start after unmount");
    assert.equal(stack.catalogGets(), catalogSettled, "no catalog fetch may start after unmount");
  } finally {
    h.unmount();
    stack.close();
  }
});

// The write owns the ordering: `configured` derives from the persisted list, so
// a catalog read before the PUT commits returns a stale candidate.

test("an account disable commits before the catalog is read", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginPage(stack);
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    const release = stack.holdNextAccountWrite();

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));
    await page.flush();

    assert.equal(stack.catalogGets(), beforeCatalog,
      "the catalog must not be read while the account PUT is still uncommitted");
    assert.equal(stack.refreshCalls(), beforeRefresh,
      "no catalog reload may start before the PUT settles");

    release();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));
    await page.flush();

    assert.equal(stack.refreshCalls() - beforeRefresh, 1,
      "one toggle reloads the catalog exactly once");
    assert.equal(stack.catalogGets() - beforeCatalog, 1,
      "exactly one catalog read follows the committed write");
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "the first read after the toggle sees the applied write",
    );
    assert.ok(stack.api.getDisabledPluginAccountIds().has("account-1"),
      "the refreshed cache matches the server's persisted disabled list");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("an account enable commits before the catalog is read", async () => {
  // Symmetric path: start from a persisted disabled account and re-enable it.
  const { stack, h } = await mountRealPages({ disabledAccounts: ["account-1"] });
  try {
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "fixture starts with the only account disabled",
    );
    const page = await mountPluginPage(stack);
    assert.equal(find(page.tree(), "Switch")[0].props.checked, false,
      "the switch reflects the persisted disabled account");
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    const release = stack.holdNextAccountWrite();

    find(page.tree(), "Switch")[0].props.onChange(true);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));
    await page.flush();

    assert.equal(stack.catalogGets(), beforeCatalog,
      "the catalog must not be read while the enable PUT is still uncommitted");
    assert.equal(stack.refreshCalls(), beforeRefresh,
      "no catalog reload may start before the PUT settles");

    release();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));
    await page.flush();

    assert.equal(stack.refreshCalls() - beforeRefresh, 1,
      "one toggle reloads the catalog exactly once");
    assert.equal(stack.catalogGets() - beforeCatalog, 1,
      "exactly one catalog read follows the committed write");
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      true,
      "the first read after the toggle sees the applied enable",
    );
    assert.ok(!stack.api.getDisabledPluginAccountIds().has("account-1"),
      "the refreshed cache matches the server's persisted disabled list");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a failed account write is reported and the optimistic state reverts", async () => {
  const { stack, h } = await mountRealPages();
  const unhandled: unknown[] = [];
  const onUnhandled = (cause: unknown) => unhandled.push(cause);
  process.on("unhandledRejection", onUnhandled);
  try {
    const page = await mountPluginPage(stack);
    const beforeRefresh = stack.refreshCalls();
    stack.failNextAccountWrite();

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await page.flush();

    const alerts = find(page.tree(), "span", (node) => node.props.role === "alert");
    assert.equal(alerts.length, 1, "the failed PUT is visible in the resource row");
    assert.equal(alerts[0].props.children, "account write rejected");
    assert.equal(stack.refreshCalls() - beforeRefresh, 1,
      "the owner still reloads once after the failed write settles");
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      true,
      "the server never applied the write, so the reloaded catalog is unchanged",
    );
    assert.ok(!stack.api.getDisabledPluginAccountIds().has("account-1"),
      "the optimistic disabled entry is replaced by the server state, not kept as fake success");
    assert.deepEqual(unhandled, [], "the returned write rejection stays handled");
    page.unmount();
  } finally {
    process.off("unhandledRejection", onUnhandled);
    h.unmount();
    stack.close();
  }
});

// `<Activity mode="hidden">` destroys effects, so a model toggle on the
// plugin page dispatches an event no mounted listener can see. Revealing the
// settings page must re-read the shared cache before subscribing again.

test("a model disabled while the settings page is hidden disappears on reveal", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    h.hide();
    stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);
    h.reveal();
    await h.flush();

    h.node("button", (node) => node.props.children === "编辑").props.onClick();
    h.render();
    const values = plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value));
    assert.ok(!values.includes("qoder/model-live"),
      "the candidate enabled before hiding is removed after reveal");
    assert.ok(values.includes("qoder/model-second"),
      "the untouched sibling model stays available");
    assert.equal(stack.refreshCalls(), beforeRefresh,
      "re-reading the cache must not trigger a plugin reload");
    assert.equal(stack.catalogGets(), beforeCatalog,
      "re-reading the cache must not fetch the catalog");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a model re-enabled while the settings page is hidden returns on reveal", async () => {
  const { stack, h } = await mountRealPages();
  try {
    h.hide();
    stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);
    h.reveal();
    await h.flush();
    h.node("button", (node) => node.props.children === "编辑").props.onClick();
    h.render();
    assert.ok(!plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value)).includes("qoder/model-live"));

    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    h.hide();
    stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], true);
    h.reveal();
    await h.flush();

    const values = plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value));
    assert.ok(values.includes("qoder/model-live"),
      "the candidate disabled before hiding returns after reveal");
    assert.equal(stack.refreshCalls(), beforeRefresh,
      "re-reading the cache must not trigger a plugin reload");
    assert.equal(stack.catalogGets(), beforeCatalog,
      "re-reading the cache must not fetch the catalog");
  } finally {
    h.unmount();
    stack.close();
  }
});

// Every account write carries the full list, so rapid toggles must arrive in
// click order; an earlier disable settling last would erase the later enable,
// and a lazy read issued before a write must not resurrect its older snapshot.

test("rapid account toggles reach the server in click order and the last intent wins", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginPage(stack);
    const beforeRefresh = stack.refreshCalls();
    const releaseDisable = stack.holdNextAccountWrite();

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    find(page.tree(), "Switch")[0].props.onChange(true);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await page.flush();

    assert.deepEqual(stack.accountPuts().map((put) => put.body), [["account-1"]],
      "the enable must not race the uncommitted disable");
    assert.deepEqual(stack.serverDisabledAccounts(), [],
      "nothing is applied while the first write is still uncommitted");

    releaseDisable();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await page.flush();

    assert.deepEqual(stack.accountPuts().map((put) => put.body), [["account-1"], []],
      "the writes reach the server in the order the user toggled");
    assert.deepEqual(stack.serverDisabledAccounts(), [],
      "the server's final list is the user's last intent");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], [],
      "the cache holds the last intent, not the earlier disable");
    assert.equal(find(page.tree(), "Switch")[0].props.checked, true,
      "the switch ends on the user's last choice");
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, true,
      "the reloaded catalog reflects the committed enable");
    assert.equal(stack.refreshCalls() - beforeRefresh, 2,
      "each owner still reloads once after its own write settles");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a reload between two account writes keeps the pending intent", async () => {
  const { stack, h } = await mountRealPages({ accounts: ["account-1", "account-2"] });
  try {
    const page = await mountPluginPage(stack);
    const switches = () => find(page.tree(), "Switch");
    assert.equal(switches().length, 2, "the fixture serves two accounts");
    const releaseFirst = stack.holdNextAccountWrite();
    const releaseSecond = stack.holdNextAccountWrite();

    switches()[0].props.onChange(false);
    await page.flush();
    switches()[1].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await page.flush();

    assert.deepEqual(stack.accountPuts().map((put) => put.body), [["account-1"]],
      "only the first full-list write may be in flight");

    releaseFirst();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await page.flush();

    assert.deepEqual(stack.serverDisabledAccounts(), ["account-1"],
      "the first write commits before the second is sent");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()].sort(),
      ["account-1", "account-2"],
      "the middle reload must not drop the pending second intent");
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, true,
      "the middle catalog still has an enabled account");

    releaseSecond();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 60));
    await page.flush();

    assert.deepEqual(stack.accountPuts().map((put) => put.body),
      [["account-1"], ["account-1", "account-2"]],
      "the second write carries both intents");
    assert.deepEqual(stack.serverDisabledAccounts().sort(), ["account-1", "account-2"],
      "the server ends with every account's last intent");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()].sort(),
      ["account-1", "account-2"]);
    assert.deepEqual(switches().map((node) => node.props.checked), [false, false],
      "both switches render the committed disabled state");
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, false,
      "the final catalog sees no enabled account");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a rejected account write does not block the next one", async () => {
  const { stack, h } = await mountRealPages();
  const unhandled: unknown[] = [];
  const onUnhandled = (cause: unknown) => unhandled.push(cause);
  process.on("unhandledRejection", onUnhandled);
  try {
    const page = await mountPluginPage(stack);
    const beforeRefresh = stack.refreshCalls();
    const release = stack.holdNextAccountWrite();
    stack.failNextAccountWrite();

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    find(page.tree(), "Switch")[0].props.onChange(true);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await page.flush();

    assert.equal(stack.accountPuts().length, 1,
      "the enable waits for the rejected disable to settle");

    release();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 60));
    await page.flush();

    assert.deepEqual(stack.accountPuts(),
      [{ body: ["account-1"], status: "rejected" }, { body: [], status: "applied" }],
      "the failed write is followed by the enable instead of blocking the queue");
    assert.deepEqual(stack.serverDisabledAccounts(), [],
      "the later intent still reaches the server");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], []);
    const alerts = find(page.tree(), "span", (node) => node.props.role === "alert");
    assert.equal(alerts.length, 1, "the rejected write stays visible in the resource row");
    assert.equal(alerts[0].props.children, "account write rejected");
    assert.equal(find(page.tree(), "Switch")[0].props.checked, true,
      "the switch reflects the committed enable");
    assert.equal(stack.refreshCalls() - beforeRefresh, 2,
      "both settled writes still reload");
    assert.deepEqual(unhandled, [], "the queue keeps every write handled");
    page.unmount();
  } finally {
    process.off("unhandledRejection", onUnhandled);
    h.unmount();
    stack.close();
  }
});

test("a late lazy account read cannot overwrite the committed state", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const releaseRead = stack.holdNextAccountRead();
    const page = await mountPluginPage(stack);
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await page.flush();

    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], ["account-1"],
      "the committed write and its reload own the cache");
    assert.equal(find(page.tree(), "Switch")[0].props.checked, false);

    // The read was issued before the toggle, so its body predates the write.
    releaseRead();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await page.flush();

    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], ["account-1"],
      "the stale lazy read must not undo the committed write");
    assert.equal(find(page.tree(), "Switch")[0].props.checked, false,
      "the switch keeps the server's persisted state");
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, false,
      "the catalog still reflects the disabled account");
    assert.equal(stack.refreshCalls() - beforeRefresh, 1, "the late read triggers no reload");
    assert.equal(stack.catalogGets() - beforeCatalog, 1, "the late read triggers no catalog fetch");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a late lazy model read cannot undo a toggle before reveal", async () => {
  let releaseRead: () => void = () => {};
  const { stack, h } = await mountRealPages({
    prepare: (loaded) => {
      releaseRead = loaded.holdNextModelRead();
      loaded.api.getDisabledPluginModelIds();
    },
  });
  try {
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);

    // The read was issued before the toggle, so it still carries the old list.
    releaseRead();
    await h.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await h.flush();

    h.hide();
    h.reveal();
    await h.flush();
    h.node("button", (node) => node.props.children === "编辑").props.onClick();
    h.render();
    const values = plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value));
    assert.ok(!values.includes("qoder/model-live"),
      "the stale read must not restore a model the user disabled");
    assert.ok(values.includes("qoder/model-second"), "the untouched sibling stays");
    assert.equal(stack.refreshCalls(), beforeRefresh,
      "reveal stays network-free");
    assert.equal(stack.catalogGets(), beforeCatalog,
      "reveal stays network-free");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a late lazy model read cannot restore a candidate after reveal", async () => {
  let releaseRead: () => void = () => {};
  const { stack, h } = await mountRealPages({
    prepare: (loaded) => {
      releaseRead = loaded.holdNextModelRead();
      loaded.api.getDisabledPluginModelIds();
    },
  });
  try {
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);
    h.hide();
    h.reveal();
    await h.flush();
    h.node("button", (node) => node.props.children === "编辑").props.onClick();
    h.render();
    assert.ok(!plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value)).includes("qoder/model-live"),
      "reveal reads the live disabled cache");

    releaseRead();
    await h.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await h.flush();

    const values = plain(find(h.tree(), "ModelSelect")[0].props.options
      .map((option: any) => option.value));
    assert.ok(!values.includes("qoder/model-live"),
      "the stale read must not put the disabled candidate back");
    assert.ok(values.includes("qoder/model-second"), "the untouched sibling stays");
    assert.equal(stack.refreshCalls(), beforeRefresh,
      "the late read triggers no reload");
    assert.equal(stack.catalogGets(), beforeCatalog,
      "the late read triggers no catalog fetch");
  } finally {
    h.unmount();
    stack.close();
  }
});

// refreshPlugins() and refresh() both write the catalog and disabled caches.
// An older reload must not apply after a newer one, and a reload that started
// before a write must drop its snapshot.

test("an older plugin reload cannot roll back a newer snapshot", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const older = stack.holdNextCatalogRead();
    const newer = stack.holdNextCatalogRead();
    const olderRead = stack.store.appStore.refreshPlugins();
    await Promise.resolve();
    stack.setAccountAvailable(false);
    stack.setServerDisabledAccounts(["account-1"]);
    const newerRead = stack.store.appStore.refreshPlugins();
    await Promise.resolve();

    newer.release();
    await newerRead;
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "the newer reload applies its snapshot",
    );
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], ["account-1"]);

    older.release();
    await olderRead;
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "the late older catalog must not restore the provider",
    );
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], ["account-1"],
      "the late older account list must not undo the newer snapshot");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a late failed reload cannot overwrite a newer success", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const older = stack.holdNextCatalogRead();
    const newer = stack.holdNextCatalogRead();
    const olderRead = stack.store.appStore.refreshPlugins();
    await Promise.resolve();
    stack.setAccountAvailable(false);
    const newerRead = stack.store.appStore.refreshPlugins();
    await Promise.resolve();

    newer.release();
    await newerRead;
    assert.equal(stack.store.appStore.getSnapshot().error, null);
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
    );

    older.fail();
    await olderRead;
    assert.equal(stack.store.appStore.getSnapshot().error, null,
      "a superseded failure must not surface over the newer success");
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "the newer snapshot stays",
    );
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a full refresh shares the directory generation without losing other fields", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setServerModels([usable]);
    const full = stack.holdNextCatalogRead();
    const plugin = stack.holdNextCatalogRead();
    const fullRead = stack.store.appStore.refresh();
    await Promise.resolve();
    stack.setAccountAvailable(false);
    const pluginRead = stack.store.appStore.refreshPlugins();
    await Promise.resolve();

    plugin.release();
    await pluginRead;
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
    );

    full.release();
    await fullRead;
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "the older full refresh must not roll the catalog back",
    );
    assert.deepEqual(
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash),
      ["hash-usable"],
      "the full refresh still applies its own fields",
    );
    assert.equal(stack.store.appStore.getSnapshot().busy, false);
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a reload that started before an account write drops its snapshot", async () => {
  const { stack, h } = await mountRealPages({ disabledAccounts: ["account-1"] });
  try {
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "fixture starts with the only account disabled",
    );
    const held = stack.holdNextCatalogRead();
    const read = stack.store.appStore.refreshPlugins();
    await Promise.resolve();

    // Real api write without an owning reload: the reload below stays the
    // newest one, so only the write epoch can reject its older snapshot.
    await stack.api.setPluginAccountEnabled("account-1", true);
    held.release();
    await read;

    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], [],
      "the older account list must not restore the disabled entry");
    assert.equal(
      stack.store.appStore.getSnapshot().plugins[0].providers[0].configured,
      false,
      "the discard leaves the previous catalog snapshot untouched",
    );
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a reload that started before a model write drops its snapshot", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const held = stack.holdNextCatalogRead();
    const read = stack.store.appStore.refreshPlugins();
    await Promise.resolve();

    await stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);
    held.release();
    await read;

    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], ["qoder/model-live"],
      "the older model list must not re-enable the model the user disabled");
  } finally {
    h.unmount();
    stack.close();
  }
});

/** Opens the real `ProviderModelsView` inside the real plugin settings panel. */
async function mountPluginModels(stack: RealStack) {
  const page = await mountPluginPage(stack);
  const open = find(page.tree(), "Button", (node: Node) => node.props.children === "查看模型")[0];
  assert.ok(open, "the provider row offers the model list");
  open.props.onClick();
  await page.flush();
  return page;
}

function modelCheckboxes(page: any): Node[] {
  return find(page.tree(), "input", (node: Node) => node.props.type === "checkbox");
}

function modelCount(page: any): string {
  const chip = find(page.tree(), "span", (node: Node) => node.props.className === "headerCountChip")[0];
  assert.ok(chip, "the models view renders its count");
  return elementText(chip);
}

test("rapid same-model toggles reach the server in click order and the last intent wins", async () => {
  const { stack, h } = await mountRealPages();
  const unhandled: unknown[] = [];
  const onUnhandled = (cause: unknown) => unhandled.push(cause);
  process.on("unhandledRejection", onUnhandled);
  try {
    const page = await mountPluginModels(stack);
    const beforeRefresh = stack.refreshCalls();
    const releaseDisable = stack.holdNextModelWrite();

    modelCheckboxes(page)[0].props.onChange();
    await page.flush();
    modelCheckboxes(page)[0].props.onChange();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));
    await page.flush();

    assert.deepEqual(stack.modelPuts().map((put) => put.body), [["qoder/model-live"]],
      "the enable must not race the uncommitted disable");
    assert.deepEqual(stack.serverDisabledModels(), [],
      "nothing is applied while the first write is still uncommitted");
    assert.equal(modelCheckboxes(page)[0].props.checked, true,
      "the checkbox shows the latest intent");
    assert.equal(stack.refreshCalls(), beforeRefresh,
      "no reload may start while the PUT is still uncommitted");

    releaseDisable();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await page.flush();

    assert.deepEqual(stack.modelPuts().map((put) => put.body),
      [["qoder/model-live"], []],
      "the writes reach the server in the order the user toggled");
    assert.deepEqual(stack.serverDisabledModels(), [],
      "the server ends on the user's last intent");
    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], []);
    assert.equal(modelCheckboxes(page)[0].props.checked, true);
    assert.equal(modelCount(page), "2/2");
    assert.equal(stack.refreshCalls() - beforeRefresh, 2,
      "each settled write reloads exactly once");
    assert.deepEqual(
      find(page.tree(), "span", (node: Node) => node.props.role === "alert"),
      [],
      "a successful write shows no error",
    );
    assert.deepEqual(unhandled, [], "every queued write stays handled");
    page.unmount();
  } finally {
    process.off("unhandledRejection", onUnhandled);
    h.unmount();
    stack.close();
  }
});

test("an empty model filter disables batch actions and never writes the full provider list", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginModels(stack);
    const beforePuts = stack.modelPuts().length;
    const beforeRefresh = stack.refreshCalls();
    const search = find(page.tree(), "input", (node: Node) => node.props.placeholder === "搜索模型…")[0];
    assert.ok(search, "the model list has a search field");

    search.props.onChange({ target: { value: "no-such-model" } });
    await page.flush();
    const batchButtons = ["全选", "全不选"].map((label) => {
      const button = find(page.tree(), "button", (node: Node) => node.props.children === label)[0];
      assert.ok(button, `missing ${label}`);
      assert.equal(button.props.disabled, true);
      return button;
    });
    // Invoke the real handlers too: a disabled DOM control is not a substitute
    // for the no-op guard against already-rendered or programmatic clicks.
    batchButtons.forEach((button) => button.props.onClick());
    await page.flush();

    assert.equal(stack.modelPuts().length, beforePuts, "no disabled-model PUT is issued");
    assert.equal(stack.refreshCalls(), beforeRefresh, "a no-op does not refresh the catalog");
    assert.deepEqual(stack.serverDisabledModels(), [], "the provider's models stay untouched");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("model batch actions target only the non-empty filtered set", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginModels(stack);
    const search = find(page.tree(), "input", (node: Node) => node.props.placeholder === "搜索模型…")[0];
    search.props.onChange({ target: { value: "Second" } });
    await page.flush();

    assert.deepEqual(modelCheckboxes(page).map((node) => node.props["aria-label"]), ["Qoder Second"]);
    const disable = find(page.tree(), "button", (node: Node) => node.props.children === "全不选")[0];
    assert.equal(disable.props.disabled, false);
    disable.props.onClick();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await page.flush();

    assert.deepEqual(stack.modelPuts().map((put) => put.body), [["qoder/model-second"]],
      "the sibling outside the filter is not persisted");
    assert.deepEqual(stack.serverDisabledModels(), ["qoder/model-second"]);
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("toggle-all queues one complete list and the middle reload keeps the latest intent", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginModels(stack);
    const beforeRefresh = stack.refreshCalls();
    const releaseFirst = stack.holdNextModelWrite();
    const releaseSecond = stack.holdNextModelWrite();
    const both = ["qoder/model-live", "qoder/model-second"];

    find(page.tree(), "button", (node: Node) => node.props.children === "全不选")[0].props.onClick();
    await page.flush();
    find(page.tree(), "button", (node: Node) => node.props.children === "全选")[0].props.onClick();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));
    await page.flush();

    assert.deepEqual(stack.modelPuts().map((put) => put.body), [both],
      "only the first complete list may be in flight");
    assert.equal(modelCount(page), "2/2", "the latest intent is shown optimistically");

    releaseFirst();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 40));
    await page.flush();

    assert.deepEqual(stack.serverDisabledModels().sort(), [...both].sort(),
      "the first write commits both ids");
    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], [],
      "the middle reload must not restore the pending enable-all intent as disabled");
    assert.equal(modelCount(page), "2/2",
      "the count keeps the pending intent during the middle reload");

    releaseSecond();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await page.flush();

    assert.deepEqual(stack.modelPuts().map((put) => put.body), [both, []],
      "the second write carries the final complete list");
    assert.deepEqual(stack.serverDisabledModels(), []);
    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], []);
    assert.deepEqual(modelCheckboxes(page).map((node) => node.props.checked), [true, true]);
    assert.equal(modelCount(page), "2/2");
    assert.equal(stack.refreshCalls() - beforeRefresh, 2);
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a failed model write is visible and reverts to the server state", async () => {
  const { stack, h } = await mountRealPages();
  const unhandled: unknown[] = [];
  const onUnhandled = (cause: unknown) => unhandled.push(cause);
  process.on("unhandledRejection", onUnhandled);
  try {
    const page = await mountPluginModels(stack);
    const beforeRefresh = stack.refreshCalls();
    stack.failNextModelWrite();

    modelCheckboxes(page)[0].props.onChange();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 40));
    await page.flush();

    const alerts = find(page.tree(), "span", (node: Node) => node.props.role === "alert");
    assert.equal(alerts.length, 1, "the rejected PUT is visible inside the model list");
    assert.equal(alerts[0].props.children, "model write rejected");
    assert.equal(stack.refreshCalls() - beforeRefresh, 1,
      "the owner still reloads once after the failed write settles");
    assert.deepEqual(stack.serverDisabledModels(), [],
      "the server never applied the write");
    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], [],
      "the optimistic disabled entry is replaced by the server state");
    assert.equal(modelCheckboxes(page)[0].props.checked, true,
      "the checkbox reverts to the server's enabled state");
    assert.equal(modelCount(page), "2/2");
    assert.deepEqual(unhandled, [], "the returned write rejection stays handled");
    page.unmount();
  } finally {
    process.off("unhandledRejection", onUnhandled);
    h.unmount();
    stack.close();
  }
});

test("a rejected model write does not block the next intent", async () => {
  const { stack, h } = await mountRealPages();
  const unhandled: unknown[] = [];
  const onUnhandled = (cause: unknown) => unhandled.push(cause);
  process.on("unhandledRejection", onUnhandled);
  try {
    const page = await mountPluginModels(stack);
    const beforeRefresh = stack.refreshCalls();
    const release = stack.holdNextModelWrite();
    stack.failNextModelWrite();

    modelCheckboxes(page)[0].props.onChange();
    await page.flush();
    modelCheckboxes(page)[0].props.onChange();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));
    await page.flush();

    assert.equal(stack.modelPuts().length, 1,
      "the enable waits for the rejected disable to settle");

    release();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 60));
    await page.flush();

    assert.deepEqual(stack.modelPuts(),
      [{ body: ["qoder/model-live"], status: "rejected" }, { body: [], status: "applied" }],
      "the failed write is followed by the enable instead of blocking the queue");
    assert.deepEqual(stack.serverDisabledModels(), [],
      "the later intent still reaches the server");
    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], []);
    assert.equal(modelCheckboxes(page)[0].props.checked, true);
    assert.equal(modelCount(page), "2/2");
    const alerts = find(page.tree(), "span", (node: Node) => node.props.role === "alert");
    assert.equal(alerts.length, 1, "the failed write stays visible next to the correct state");
    assert.equal(alerts[0].props.children, "model write rejected");
    assert.equal(stack.refreshCalls() - beforeRefresh, 2);
    assert.deepEqual(unhandled, []);
    page.unmount();
  } finally {
    process.off("unhandledRejection", onUnhandled);
    h.unmount();
    stack.close();
  }
});

// React `Activity` destroys effects but keeps state. Every
// consumer must re-read the shared cache before it subscribes again, or the
// control keeps the value it had when the page was hidden.

test("a hidden account write is visible on reveal without a reload", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginPage(stack);
    page.hide();
    await stack.api.setPluginAccountEnabled("account-1", false);

    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    page.reveal();
    await page.flush();

    assert.equal(find(page.tree(), "Switch")[0].props.checked, false,
      "the revealed switch reads the cache instead of its stale state");
    assert.equal(stack.refreshCalls(), beforeRefresh, "reveal stays network-free");
    assert.equal(stack.catalogGets(), beforeCatalog, "reveal fetches no catalog");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a failed hidden account write reveals the reverted switch and the error", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginPage(stack);
    const release = stack.holdNextAccountWrite();
    stack.failNextAccountWrite();

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    page.hide();
    release();
    await new Promise((resolve) => setTimeout(resolve, 60));

    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    page.reveal();
    await page.flush();

    assert.equal(find(page.tree(), "Switch")[0].props.checked, true,
      "the switch shows the server truth after the failed hidden write");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], []);
    const alerts = find(page.tree(), "span", (node: Node) => node.props.role === "alert");
    assert.equal(alerts.length, 1, "the historical failure stays visible");
    assert.equal(alerts[0].props.children, "account write rejected");
    assert.equal(stack.refreshCalls(), beforeRefresh, "reveal stays network-free");
    assert.equal(stack.catalogGets(), beforeCatalog, "reveal fetches no catalog");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a model change while hidden reaches the provider row and the model list on reveal", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginPage(stack);
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();
    page.hide();
    await stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);
    page.reveal();
    await page.flush();

    const row = find(page.tree(), "Card", (node: Node) => node.props.className === "providerCard")[0];
    assert.ok(row, "the provider row renders");
    assert.ok(elementText(row).includes("1/2"),
      `the provider row re-reads the enabled count, saw ${elementText(row)}`);

    find(page.tree(), "Button", (node: Node) => node.props.children === "查看模型")[0].props.onClick();
    await page.flush();

    assert.deepEqual(modelCheckboxes(page).map((node) => node.props.checked), [false, true],
      "the model list re-reads the cache on mount");
    assert.equal(modelCount(page), "1/2");
    assert.equal(stack.refreshCalls(), beforeRefresh, "reveal stays network-free");
    assert.equal(stack.catalogGets(), beforeCatalog, "reveal fetches no catalog");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("the plugin card model count re-reads the cache on reveal", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountManagementPage(stack);
    assert.ok(treeText(page.tree()).includes("1 个账号 · 2 个模型"),
      `the card starts with both models enabled, saw ${treeText(page.tree()).slice(0, 200)}`);
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();

    page.hide();
    await stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);
    page.reveal();
    await page.flush();

    assert.ok(treeText(page.tree()).includes("1 个账号 · 1 个模型"),
      "the revealed card re-reads the enabled model count");
    assert.equal(stack.refreshCalls(), beforeRefresh, "reveal stays network-free");
    assert.equal(stack.catalogGets(), beforeCatalog, "reveal fetches no catalog");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

// All refresh callers now publish the complete plugin directory.

test("a full refresh cannot discard the failed write's pending rollback", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginPage(stack);
    const releaseRollback = stack.holdNextAccountRead();
    stack.failNextAccountWrite();

    find(page.tree(), "Switch")[0].props.onChange(false);
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 20));

    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], ["account-1"],
      "the failed write is still optimistic while its owner reload is uncommitted");
    assert.equal(find(page.tree(), "Switch")[0].props.checked, false);

    await stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().error, null,
      "the full directory refresh succeeds");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], [],
      "the newer complete refresh already rolls back the failed write");

    releaseRollback();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 60));
    await page.flush();

    assert.deepEqual(stack.serverDisabledAccounts(), []);
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], [],
      "the failed write's rollback still lands after the catalog-only refresh");
    assert.equal(find(page.tree(), "Switch")[0].props.checked, true,
      "the switch shows the server truth once the owner reload settles");
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, true,
      "the catalog and the disabled cache agree after the rollback");
    assert.equal(stack.store.appStore.getSnapshot().error, null);
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a newer full refresh publishes both directory views together", async () => {
  const { stack, h } = await mountRealPages({ disabledAccounts: ["account-1"] });
  try {
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, false);
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], ["account-1"]);

    stack.setAccountAvailable(true);
    stack.setServerDisabledAccounts([]);
    const older = stack.holdNextCatalogRead();
    const olderRead = stack.store.appStore.refreshPlugins();
    await Promise.resolve();
    stack.setAccountAvailable(false);
    const newer = stack.holdNextCatalogRead();
    const newerRead = stack.store.appStore.refresh();
    await Promise.resolve();

    newer.release();
    await newerRead;
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, false,
      "the newer catalog read is current");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], [],
      "the newer full refresh also publishes the disabled list");

    older.release();
    await olderRead;
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, false,
      "the older complete read must not restore the catalog it read before the newer one");
    assert.deepEqual([...stack.api.getDisabledPluginAccountIds()], [],
      "the older read cannot replace either view");
    assert.equal(stack.store.appStore.getSnapshot().busy, false);
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a late runtime catalog read cannot undo a newer catalog", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setPluginRuntimeState("initializing");
    const initializing = await stack.store.appStore.refreshPluginRuntime();
    assert.equal(initializing.state, "initializing");

    stack.setPluginRuntimeState("ready");
    const runtimeCatalog = stack.holdNextCatalogRead();
    const before = stack.catalogGets();
    const transition = stack.store.appStore.refreshPluginRuntime();
    for (let i = 0; i < 50 && stack.catalogGets() === before; i++) {
      await new Promise((resolve) => setTimeout(resolve, 1));
    }
    assert.equal(stack.catalogGets(), before + 1, "the runtime transition reads the catalog");

    stack.setAccountAvailable(false);
    await stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, false,
      "the newer catalog read is current");

    runtimeCatalog.release();
    const status = await transition;
    assert.equal(status.state, "ready", "the runtime transition keeps its own result");
    assert.equal(stack.store.appStore.getSnapshot().pluginRuntime.state, "ready");
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, false,
      "the late older runtime catalog must not restore the provider");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("the runtime transition keeps its result when the catalog read fails", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setPluginRuntimeState("initializing");
    await stack.store.appStore.refreshPluginRuntime();
    stack.setPluginRuntimeState("ready");
    stack.failNextPluginReload();

    const status = await stack.store.appStore.refreshPluginRuntime();
    assert.equal(status.state, "ready",
      "a failed catalog read does not discard the runtime status");
    assert.equal(stack.store.appStore.getSnapshot().pluginRuntime.state, "ready");
    assert.equal(stack.store.appStore.getSnapshot().error, "plugin catalog unavailable");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a later successful refresh clears the refresh's own failure", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.failNextModelsRefresh();
    await stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().error, "models unavailable");
    assert.equal(stack.store.appStore.getSnapshot().busy, false);

    await stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().error, null,
      "the next successful refresh clears its own old failure");

    stack.failNextModelsRefresh();
    await stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().error, "models unavailable",
      "the same failure surfaces again after the success");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a stale refresh failure cannot overwrite the newer result", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const modelsCalls = () => stack.calls.filter((call) => call.url.endsWith("/models")).length;
    const before = modelsCalls();
    stack.setServerModels([usable]);
    const releaseModels = stack.holdNextModelsRead();
    // The older `/models` read fails late, proving a stale failure cannot discard the
    // newer success; field ordering between two successful reads is a separate case.
    stack.failNextModelsRefresh();
    const older = stack.store.appStore.refresh();
    for (let i = 0; i < 50 && modelsCalls() === before; i++) {
      await new Promise((resolve) => setTimeout(resolve, 1));
    }
    assert.equal(modelsCalls(), before + 1, "the older refresh is waiting on its models read");

    stack.setServerModels([anthropic, usable]);
    await stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().error, null,
      "the newer refresh succeeds");

    releaseModels();
    await older;
    assert.equal(stack.store.appStore.getSnapshot().error, null,
      "the older failure must not surface over the newer success");
    // The newer success is replayed here. This list cannot prove that a stale
    // successful snapshot would have been rejected: the older request returned
    // no list at all.
    assert.deepEqual(
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash),
      ["hash-anthropic", "hash-usable"],
      "the newer success survives the stale failure, which returned no list",
    );
  } finally {
    h.unmount();
    stack.close();
  }
});

test("an already open model list re-reads the cache when revealed after a hidden write", async () => {
  const { stack, h } = await mountRealPages();
  try {
    const page = await mountPluginModels(stack);
    assert.deepEqual(modelCheckboxes(page).map((node) => node.props.checked), [true, true]);
    const beforeRefresh = stack.refreshCalls();
    const beforeCatalog = stack.catalogGets();

    page.hide();
    await stack.api.setMultiplePluginModelsEnabled(["qoder/model-live"], false);
    page.reveal();
    await page.flush();

    assert.deepEqual(modelCheckboxes(page).map((node) => node.props.checked), [false, true],
      "the model list was mounted before hiding, so its effect must re-read the cache");
    assert.equal(modelCount(page), "1/2");
    assert.equal(stack.refreshCalls(), beforeRefresh, "reveal stays network-free");
    assert.equal(stack.catalogGets(), beforeCatalog, "reveal fetches no catalog");
    page.unmount();
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a failing plugin catalog keeps the other refresh fields and resets busy", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setServerModels([usable]);
    stack.failNextPluginReload();
    await stack.store.appStore.refresh();

    const current = stack.store.appStore.getSnapshot();
    assert.deepEqual(current.models.map((entry: Model) => entry.model_hash), ["hash-usable"],
      "the other fields still apply");
    assert.equal(current.error, "plugin catalog unavailable");
    assert.equal(current.busy, false);
    assert.equal(current.plugins[0].providers[0].configured, true,
      "the failed catalog read keeps the last good snapshot");
  } finally {
    h.unmount();
    stack.close();
  }
});

test("a rejected model write plus a failed owner reload stays visible until a later reload", async () => {
  const { stack, h } = await mountRealPages();
  const unhandled: unknown[] = [];
  const onUnhandled = (cause: unknown) => unhandled.push(cause);
  process.on("unhandledRejection", onUnhandled);
  try {
    const page = await mountPluginModels(stack);
    stack.failNextModelWrite();
    stack.failNextPluginReload();

    modelCheckboxes(page)[0].props.onChange();
    await page.flush();
    await new Promise((resolve) => setTimeout(resolve, 60));
    await page.flush();

    const alerts = find(page.tree(), "span", (node: Node) => node.props.role === "alert");
    assert.equal(alerts.length, 1);
    assert.equal(alerts[0].props.children, "model write rejected");
    assert.equal(stack.store.appStore.getSnapshot().error, "plugin catalog unavailable",
      "the failed rollback is visible globally");
    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], ["qoder/model-live"],
      "the optimistic value stays because the reload could not correct it");
    assert.deepEqual(stack.serverDisabledModels(), []);

    await stack.store.appStore.refreshPlugins();
    assert.deepEqual([...stack.api.getDisabledPluginModelIds()], [],
      "the next complete reload applies the server truth");
    await page.flush();
    assert.equal(modelCheckboxes(page)[0].props.checked, true);
    assert.equal(stack.store.appStore.getSnapshot().plugins[0].providers[0].configured, true,
      "the catalog and the model cache agree again");
    assert.equal(stack.store.appStore.getSnapshot().error, null,
      "the successful complete reload clears its own failure");
    assert.deepEqual(unhandled, [], "the rejected write stays handled");
    page.unmount();
  } finally {
    process.off("unhandledRejection", onUnhandled);
    h.unmount();
    stack.close();
  }
});

// Overlapping refresh() calls: only the newest may publish non-directory fields
// or clear `busy`, so a late older success cannot restore its snapshot. The first
// case covers field ordering, the second a stale failure.

test("a late older refresh cannot restore its model or runtime snapshot", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setServerModels([usable]);
    stack.setPluginRuntimeState("ready");
    const releaseOlder = stack.holdNextModelsRead();
    const older = stack.store.appStore.refresh();

    stack.setServerModels([anthropic, usable]);
    stack.setPluginRuntimeState("initializing");
    const releaseNewer = stack.holdNextModelsRead();
    const newer = stack.store.appStore.refresh();

    releaseNewer();
    await newer;
    assert.deepEqual(
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash),
      ["hash-anthropic", "hash-usable"],
      "the newest refresh publishes its own model list",
    );
    assert.equal(stack.store.appStore.getSnapshot().pluginRuntime.state, "initializing");
    assert.equal(stack.store.appStore.getSnapshot().busy, false);

    releaseOlder();
    await older;
    assert.deepEqual(
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash),
      ["hash-anthropic", "hash-usable"],
      "the late older snapshot must not restore the model list it read first",
    );
    assert.equal(stack.store.appStore.getSnapshot().pluginRuntime.state, "initializing",
      "nor the runtime state it read first");
    assert.equal(stack.store.appStore.getSnapshot().busy, false);
    assert.equal(stack.store.appStore.getSnapshot().error, null);
  } finally {
    h.unmount();
    stack.close();
  }
});

test("an older refresh settling first cannot clear the newest request's busy", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setServerModels([usable]);
    const releaseOlder = stack.holdNextModelsRead();
    const older = stack.store.appStore.refresh();

    stack.setServerModels([anthropic, usable]);
    const releaseNewer = stack.holdNextModelsRead();
    const newer = stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().busy, true);

    releaseOlder();
    await older;
    assert.equal(stack.store.appStore.getSnapshot().busy, true,
      "the newest refresh is still waiting on its own reads");
    assert.deepEqual(
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash),
      builtins.map((entry) => entry.model_hash),
      "the stale older success publishes no fields",
    );

    releaseNewer();
    await newer;
    assert.equal(stack.store.appStore.getSnapshot().busy, false,
      "the newest refresh clears busy once it settles");
    assert.deepEqual(
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash),
      ["hash-anthropic", "hash-usable"],
    );
  } finally {
    h.unmount();
    stack.close();
  }
});

test("busy follows the newest refresh until its catalog read settles", async () => {
  const { stack, h } = await mountRealPages();
  try {
    stack.setServerModels([usable]);
    stack.setPluginRuntimeState("ready");
    const releaseOlder = stack.holdNextModelsRead();
    const older = stack.store.appStore.refresh();

    stack.setServerModels([anthropic, usable]);
    stack.setPluginRuntimeState("initializing");
    const catalogs = stack.catalogGets();
    const heldCatalog = stack.holdNextCatalogRead();
    const newer = stack.store.appStore.refresh();
    assert.equal(stack.catalogGets(), catalogs + 1, "the newest refresh reads the catalog");

    const modelHashes = () =>
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash);
    for (let i = 0; i < 50 && modelHashes().length !== 2; i++) {
      await new Promise((resolve) => setTimeout(resolve, 1));
    }
    assert.deepEqual(modelHashes(), ["hash-anthropic", "hash-usable"],
      "the newest fields land while its catalog read is still pending");
    assert.equal(stack.store.appStore.getSnapshot().busy, true,
      "busy stays set until the newest catalog read settles");

    releaseOlder();
    await older;
    assert.equal(stack.store.appStore.getSnapshot().busy, true,
      "the older settle must not hide the newest pending catalog read");
    assert.deepEqual(modelHashes(), ["hash-anthropic", "hash-usable"],
      "the older snapshot must not replace the newest fields");
    assert.equal(stack.store.appStore.getSnapshot().pluginRuntime.state, "initializing");

    heldCatalog.release();
    await newer;
    assert.equal(stack.store.appStore.getSnapshot().busy, false);
    assert.deepEqual(modelHashes(), ["hash-anthropic", "hash-usable"]);
  } finally {
    h.unmount();
    stack.close();
  }
});

// `snapshot.error` follows the same generation ownership: an older success must
// not clear a newer failure or publish its older fields.
test("a late older refresh success cannot clear the newer failure", async () => {
  const { stack, h } = await mountRealPages();
  try {
    // Publish the newest values the older request must not restore over.
    stack.setServerModels([anthropic, usable]);
    stack.setPluginRuntimeState("initializing");
    await stack.store.appStore.refresh();
    const modelHashes = () =>
      stack.store.appStore.getSnapshot().models.map((entry: Model) => entry.model_hash);
    assert.deepEqual(modelHashes(), ["hash-anthropic", "hash-usable"],
      "the baseline refresh publishes the newer values");

    // The older refresh reads the older fixtures. Its models and catalog reads
    // are held so the test decides when its fields land and when it settles;
    // its own catalog read is released last.
    stack.setServerModels([usable]);
    stack.setPluginRuntimeState("ready");
    const heldCatalog = stack.holdNextCatalogRead();
    const releaseModels = stack.holdNextModelsRead();
    const modelsCalls = () => stack.calls.filter((call) => call.url.endsWith("/models")).length;
    const before = modelsCalls();
    const older = stack.store.appStore.refresh();
    for (let i = 0; i < 50 && modelsCalls() === before; i++) {
      await new Promise((resolve) => setTimeout(resolve, 1));
    }
    assert.equal(modelsCalls(), before + 1, "the older refresh is waiting on its models read");

    // A newer refresh fails while the older one is still held.
    stack.failNextModelsRefresh();
    await stack.store.appStore.refresh();
    assert.equal(stack.store.appStore.getSnapshot().error, "models unavailable",
      "the newer failure owns the error slot");
    assert.equal(stack.store.appStore.getSnapshot().busy, false,
      "the newest refresh has settled even though an older one is pending");

    // The held older success lands while its own catalog read keeps the refresh
    // from settling.
    releaseModels();
    await new Promise((resolve) => setTimeout(resolve, 1));
    assert.equal(stack.store.appStore.getSnapshot().error, "models unavailable",
      "the late older success must not clear the newer failure");
    assert.deepEqual(modelHashes(), ["hash-anthropic", "hash-usable"],
      "nor publish the older model snapshot it read first");
    assert.equal(stack.store.appStore.getSnapshot().pluginRuntime.state, "initializing",
      "nor the older runtime state");
    assert.equal(stack.store.appStore.getSnapshot().busy, false,
      "the pending older refresh does not own the busy flag");

    heldCatalog.release();
    await older;
    assert.equal(stack.store.appStore.getSnapshot().error, "models unavailable",
      "the fully settled older success still cannot clear the newer failure");
    assert.deepEqual(modelHashes(), ["hash-anthropic", "hash-usable"]);
    assert.equal(stack.store.appStore.getSnapshot().pluginRuntime.state, "initializing");
    assert.equal(stack.store.appStore.getSnapshot().busy, false);
  } finally {
    h.unmount();
    stack.close();
  }
});

test("the money detector is precise, not a broad numeric or currency regex", () => {
  // Strings the card legitimately renders must not be flagged.
  for (const innocent of [
    "请求转发到 Cursor 上游，不经过 TAB 或第三方服务。",
    "Requests are forwarded to the Cursor upstream, not to TAB or third-party services.",
    "Commit 提交代码模型设置",
    "Commit message model settings",
    "hash-usable",
    "Usable（usable-1）",
    "Qoder 账号",
    "调用方式 / 直连 / 自定义",
    "生成模型 / 提示词设置 / 保存 / 取消 / 编辑",
    "12345",
    "1m / max / fast",
    // ASCII money words need word boundaries, so unrelated words stay clean.
    "costume",
    "priceless keepsake",
    "custom",
    "Direct",
  ]) {
    assert.deepEqual(moneyMarkersIn(innocent), [], `must not flag: ${innocent}`);
  }
  // Money-shaped text must be flagged.
  for (const money of ["$0.02", "¥1", "￥2", "€3", "£4", "5 USD", "12 CNY", "0.5 RMB"]) {
    assert.notDeepEqual(moneyMarkersIn(money), [], `must flag currency amount: ${money}`);
  }
  for (const money of ["金额", "货币", "单价", "价格", "费用", "成本", "价值估算", "美元", "人民币"]) {
    assert.notDeepEqual(moneyMarkersIn(money), [], `must flag money word: ${money}`);
  }
  for (const money of ["price", "unit price", "Cost:", "currency", "estimated cost"]) {
    assert.notDeepEqual(moneyMarkersIn(money), [], `must flag money word: ${money}`);
  }
});

test("Commit card read and edit states show no money in either locale", async () => {
  const cases = [
    {
      name: "direct read",
      editing: false,
      view: baseView,
      modeDraft: "direct" as const,
      modelDraft: "",
    },
    {
      name: "direct edit",
      editing: true,
      view: baseView,
      modeDraft: "direct" as const,
      modelDraft: "",
    },
    {
      name: "custom read",
      editing: false,
      view: { ...baseView, mode: "custom" as const, model_id: "qoder/model-live" },
      modeDraft: "custom" as const,
      modelDraft: "",
    },
    {
      name: "custom edit",
      editing: true,
      view: { ...baseView, mode: "custom" as const, model_id: "qoder/model-live" },
      modeDraft: "custom" as const,
      modelDraft: "qoder/model-live",
    },
    {
      name: "stale custom read",
      editing: false,
      view: { ...baseView, mode: "custom" as const, model_id: "removed-model" },
      modeDraft: "custom" as const,
      modelDraft: "",
    },
    {
      name: "stale custom edit",
      editing: true,
      view: { ...baseView, mode: "custom" as const, model_id: "removed-model" },
      modeDraft: "custom" as const,
      modelDraft: "removed-model",
    },
  ];

  for (const locale of ["zh-CN", "en-US"] as const) {
    for (const scenario of cases) {
      const mounted = await mount({
        view: scenario.view,
        editing: scenario.editing,
        modeDraft: scenario.modeDraft,
        modelDraft: scenario.modelDraft,
        locale,
      });
      const text = displayedText(mounted.tree());
      assert.deepEqual(
        moneyMarkersIn(text),
        [],
        `${locale} / ${scenario.name} must display no money, currency, unit price or value estimate`,
      );
      assert.ok(text.length > 0, `${locale} / ${scenario.name} must render text`);
    }
  }
});
