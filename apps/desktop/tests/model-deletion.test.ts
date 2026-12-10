import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import type { CommitSettingsView, Model } from "../src/shared/api.ts";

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
  const translate = (source: string) => {
    const locale = mocks.locale ?? "zh-CN";
    const id = createHash("sha256").update(source).digest("hex").slice(0, 16);
    const value = locales[locale][id];
    assert.ok(value, `missing ${locale} translation: ${source}`);
    return value;
  };
  runInNewContext(await compiled.get(entry)!, {
    module, exports: module.exports, t: translate,
    window: new EventTarget(), console, Error,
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
        "./CursorModelEditor": { CursorModelEditor: "CursorModelEditor", emptyCursorModelDraft: () => ({}) },
        "./PluginModelEditor": { PluginModelEditor: "PluginModelEditor" },
        "./CursorModelTestResult": { CursorModelTestResult: "CursorModelTestResult" },
        "./modelDraft": { draftFromModel: () => ({}), draftInput: () => ({}), parseHeaders: () => ({}) },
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
          addIcon: "addIcon", claudeIcon: "claude", flatColorOrganizationIcon: "org", openAiIcon: "openai", gearIcon: "gearIcon",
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

async function fixture(locale: "zh-CN" | "en-US" = "zh-CN") {
  let currentLocale = locale;
  const first = model({
    model_hash: "selected-hash",
    model_id: "upstream-a",
    display_name: "Selected",
    type: "openai",
    base_url: "https://a.example",
    api_key: "sk-a",
  });
  const second = model({
    ...first,
    model_hash: "other-hash",
    model_id: "upstream-b",
    display_name: "Other",
    api_key: "sk-b",
  });
  let models = [first, second];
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
  let deleting: Promise<void> | undefined;
  const messages: string[] = [];
  const payloads: any[] = [];
  const message = (text: string) => { messages.push(text); };
  const api: any = {
    models: async () => [...models],
    calls: async () => { if (refreshFails) throw new Error("refresh failed"); return []; },
    overview: async () => ({}), observability: async () => ({ detailed: false }), ports: async () => ({}),
    cursorHarness: async () => ({ ca: "ready" }), pluginRuntime: async () => null, plugins: async () => [],
    async deleteModel(hash: string) {
      deletes++;
      if (deleteFailure) throw new Error("delete failed");
      if (deleting) await deleting;
      models = models.filter((model) => model.model_hash !== hash);
      if (settings.model_id === hash) {
        // The server resets a deleted custom selection to direct and clears
        // the model fields in the same deletion transaction.
        settings = { ...settings, mode: "direct", model_id: "", parameters: {} };
      }
    },
    commitSettings: async () => ({ ...settings }),
    setCommitSettings: async (input: any) => {
      saves++;
      payloads.push(plain(input));
      settings = { ...settings, ...input };
      return { ...settings };
    },
  };
  const { appStore } = await load("shared/store/appStore.ts", {
    "../api": { api, disabledStateEpochs: () => ({ models: 0, accounts: 0 }) },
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
    "../../shared/api": { api, configuredPluginModels: () => [], getDisabledPluginModelIds: () => new Set(), pluginText: (value: string) => value },
    "../../shared/store/appStore": { appStore, useAppStore: () => appStore.getSnapshot() },
    "../../shared/ui/message": { useMessage: () => message },
    "../../shared/utils/modelProvider": { modelProviderName: () => "Provider" },
    "../../i18n/store": { useI18n: () => ({ locale: currentLocale }) },
    "./CursorModelCards": { CursorModelCards: "CursorModelCards", cursorModelGroups: () => [] },
    "./CursorSettingsPanel": { CursorSettingsPanel: "CursorSettingsPanel" },
  };
  return {
    first, second, api, appStore, messages, payloads, mocks,
    set locale(value: "zh-CN" | "en-US") { currentLocale = value; mocks.locale = value; },
    get deletes() { return deletes; }, get saves() { return saves; }, get settings() { return settings; },
    set refreshFails(value: boolean) { refreshFails = value; },
    set deleteFailure(value: boolean) { deleteFailure = value; },
    set deleting(value: Promise<void>) { deleting = value; },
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
  assert.equal(await f.appStore.deleteModel(f.first.model_hash), true);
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
