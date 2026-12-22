import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Execute the real compiled CursorModelEditor, not source-text matches. Only
// React hooks, the JSX runtime and presentation children are mocked, following
// the existing component-harness pattern (no new framework).
type Node = { type: string; props: Record<string, any> };
const compiled = new Map<string, Promise<string>>();
async function compile(path: string): Promise<string> {
  const entry = fileURLToPath(new URL(`../src/${path}`, import.meta.url));
  if (!compiled.has(entry)) {
    compiled.set(entry, (async () => {
      const result = await build({
        configFile: false,
        logLevel: "silent",
        build: {
          write: false,
          minify: false,
          lib: { entry, formats: ["cjs"], fileName: "model-editor-defaults" },
          rollupOptions: { external: (id) => id !== entry },
        },
      });
      const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
      const code = output.output.find((item) => item.type === "chunk")?.code;
      assert.ok(code);
      return code;
    })());
  }
  return compiled.get(entry)!;
}

async function load(path: string, mocks: Record<string, any>, hooks: Record<string, any>) {
  const module = { exports: {} as any };
  runInNewContext(await compile(path), {
    module, exports: module.exports,
    t: (text: string) => text,
    console, Error,
    require: (id: string) => {
      if (id in mocks) return mocks[id];
      if (id === "react") return hooks;
      if (id === "react/jsx-runtime") return {
        jsx: (type: string, props: Record<string, any>) => ({ type, props }),
        jsxs: (type: string, props: Record<string, any>) => ({ type, props }),
        Fragment: "Fragment",
      };
      // Presentation children stay as named nodes so tests can read the actual
      // props the editor passes and invoke their real callbacks. Every other
      // module id must be declared by the test: an unknown import fails loudly.
      const leaves: Record<string, Record<string, string>> = {
        "../../shared/ui/Button": { Button: "Button" },
        "../../shared/ui/Checkbox": { Checkbox: "Checkbox" },
        "../../shared/ui/FormControls": { FormField: "FormField", SecretTextInput: "SecretTextInput", TextInput: "TextInput" },
        "../../shared/ui/JsonEditor": { JsonEditor: "JsonEditor" },
        "../../shared/ui/MarkdownInput": { MarkdownInput: "MarkdownInput" },
        "../../shared/ui/Select": { Combobox: "Combobox", Select: "Select" },
        "../../shared/ui/Switch": { Switch: "Switch" },
        "../../shared/ui/icons": { openAiIcon: "openAiIcon" },
        "./ToggleJsonField": { ToggleJsonField: "ToggleJsonField" },
      };
      if (id in leaves) return leaves[id];
      if (id.endsWith(".scss")) return {};
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

function editorHarness() {
  const slots: any[] = [];
  let cursor = 0;
  let dirty = true;
  let component: () => Node;
  let tree: Node;
  const hooks = {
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
  };
  const render = () => {
    for (let pass = 0; pass < 100; pass++) {
      dirty = false;
      cursor = 0;
      tree = component();
      if (!dirty) return tree;
    }
    throw new Error("CursorModelEditor did not settle after 100 render passes");
  };
  return {
    hooks,
    jsx: (type: string, props: Record<string, any>) => ({ type, props }),
    mount(fn: () => Node) { component = fn; return render(); },
    render,
    node(type: string, predicate: (node: Node) => boolean = () => true): Node {
      const visit = (value: any): Node | undefined => {
        if (!value || typeof value !== "object") return;
        // Detail fields live in a child component; render it for the search so
        // tests inspect the fields the editor actually composes.
        if (typeof value.type === "function") {
          const found = visit(value.type(value.props));
          if (found) return found;
        }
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
  };
}

const serverDefaults = (overrides: Record<string, any> = {}) => ({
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
  ...overrides,
});

const savedModel = (overrides: Record<string, any> = {}) => ({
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

async function fixture(initialDraft?: any, editingExisting = false) {
  const modelDefaults = await import("../src/shared/utils/modelDefaults.ts");
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const modelTooltip = await import("../src/features/models/modelTooltip.ts");
  const h = editorHarness();
  // The detail fields are a shared child component; execute the real one so
  // tests read the props the editor actually passes to each field.
  const modelDetails = await load("features/models/ModelDetailsFields.tsx", {
    "../../shared/utils/modelDefaults": modelDefaults,
  }, h.hooks);
  const mocks = {
    "../../shared/utils/modelDefaults": modelDefaults,
    "./modelDraft": modelDraft,
    "./modelTooltip": modelTooltip,
    "./ModelDetailsFields": modelDetails,
  };
  const module = await load("features/models/CursorModelEditor.tsx", mocks, h.hooks);
  let latest = initialDraft ?? modelDraft.draftFromDefaults(serverDefaults());
  let replaceState: ((next: any) => void) | undefined;
  h.mount(() => {
    const [draft, setDraft] = h.hooks.useState(latest);
    latest = draft;
    replaceState = (next: any) => { latest = next; setDraft(next); };
    return module.CursorModelEditor({
      draft, modelOptions: [], discovering: false, editingExisting,
      onChange: (next: any) => { latest = next; setDraft(next); },
      onDiscover: async () => false,
    });
  });
  return {
    h, module, modelDraft, current: () => latest,
    replaceDraft(next: any) { replaceState?.(next); h.render(); },
  };
}

test("flat server defaults are displayed verbatim", async () => {
  const defaults = serverDefaults({
    default_effort: "medium",
    default_context: "356k",
    openai_endpoint: "/v1/chat/completions",
    openai_extra_params_enabled: true,
    openai_extra_params: { temperature: 0.2 },
    custom_headers_enabled: true,
  });
  const draft = (await import("../src/features/models/modelDraft.ts")).draftFromDefaults(defaults);
  const f = await fixture(draft);
  assert.equal(f.h.node("Select", (node) => node.props.ariaLabel === "请求协议").props.value, "/v1/chat/completions");
  assert.equal(f.h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项").props.value, "low, medium, high, xhigh, max");
  assert.equal(f.h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项").props.value, "200k, 356k, 800k, 1m");
  assert.equal(f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort").props.value, "medium");
  assert.equal(f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context").props.value, "356k");
  const headers = f.h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers");
  assert.equal(headers.props.enabled, true);
  assert.deepEqual(JSON.parse(headers.props.text), defaults.custom_headers);
  const extra = f.h.node("ToggleJsonField", (node) => node.props.label === "OpenAI 额外参数");
  assert.equal(extra.props.enabled, true);
  assert.deepEqual(JSON.parse(extra.props.text), { temperature: 0.2 });
  assert.equal(f.current().apiKey.op, "replace");
  assert.equal(f.current().apiKey.value, "");
});

test("an off-axis window-derived default is displayed truthfully and disabled", async () => {
  const draft = (await import("../src/features/models/modelDraft.ts")).draftFromModel(savedModel({
    default_context: "128000",
    context_window_tokens: 128_000,
    effort_options: ["low", "high"],
    default_effort: "none",
  }));
  const f = await fixture(draft, true);
  const select = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(select.props.value, "128000", "the real stored default is shown, not the first axis option");
  assert.equal(select.props.disabled, true);
  const effort = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort");
  assert.equal(effort.props.value, "none");
  assert.equal(effort.props.disabled, false);
});

test("empty axes render disabled empty default selects", async () => {
  const draft = (await import("../src/features/models/modelDraft.ts")).draftFromModel(savedModel({
    effort_options: [],
    context_options: [],
    default_effort: null,
    default_context: null,
  }));
  const f = await fixture(draft, true);
  assert.equal(f.h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项").props.value, "");
  assert.equal(f.h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项").props.value, "");
  const effort = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort");
  const context = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(effort.props.value, "");
  assert.equal(effort.props.disabled, true);
  assert.equal(context.props.value, "");
  assert.equal(context.props.disabled, true);
});

test("editing a non-empty axis displays the runtime fallback without rewriting the stored default", async () => {
  const draft = (await import("../src/features/models/modelDraft.ts")).draftFromModel(savedModel({
    effort_options: ["low", "high"],
    default_effort: "high",
    context_options: ["200k", "1m"],
    default_context: "1m",
  }));
  const f = await fixture(draft, true);
  f.h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项")
    .props.onChange({ target: { value: "low, medium" } });
  f.h.render();
  f.h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项")
    .props.onChange({ target: { value: "200k, 500k" } });
  f.h.render();
  assert.deepEqual([...f.current().model.effort_options], ["low", "medium"]);
  assert.deepEqual([...f.current().model.context_options], ["200k", "500k"]);
  assert.equal(f.current().model.default_effort, "high", "submitted value stays unchanged until server normalization");
  assert.equal(f.current().model.default_context, "1m", "submitted value stays unchanged until server normalization");
  const effort = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort");
  const select = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(effort.props.value, "low");
  assert.equal(effort.props.disabled, false);
  assert.equal(select.props.value, "200k");
  assert.equal(select.props.disabled, false);
  select.props.onChange("500k");
  f.h.render();
  assert.equal(f.current().model.default_context, "500k");
});

test("empty axes display no default without rewriting stale submitted values", async () => {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const draft = modelDraft.draftFromModel(savedModel({
    effort_options: ["low", "high"],
    default_effort: "high",
    context_options: ["200k", "1m"],
    default_context: "1m",
  }));
  const f = await fixture(draft, true);
  f.h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项")
    .props.onChange({ target: { value: "" } });
  f.h.render();
  f.h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项")
    .props.onChange({ target: { value: "  " } });
  f.h.render();
  const effort = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort");
  const context = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(effort.props.value, "");
  assert.equal(effort.props.disabled, true);
  assert.equal(context.props.value, "");
  assert.equal(context.props.disabled, true);
  assert.equal(f.current().model.default_effort, "high");
  assert.equal(f.current().model.default_context, "1m");
  withT(() => {
    const target = modelDraft.draftInput(f.current(), false);
    assert.equal(target.default_effort, "high");
    assert.equal(target.default_context, "1m");
  });
});

test("a returned canonical model replaces draft values and raw axis text verbatim", async () => {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const initial = modelDraft.draftFromModel(savedModel({
    model_hash: "old-hash",
    display_name: "Old",
    base_url: "https://old.example/v1",
    model_id: "old-model",
    default_effort: "medium",
    effort_options: ["low", "medium"],
    default_context: "1m",
    context_options: ["200k", "1m"],
  }));
  const f = await fixture(initial, true);
  const effortInput = () => f.h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项");
  effortInput().props.onChange({ target: { value: " low , medium " } });
  f.h.render();
  assert.equal(effortInput().props.value, " low , medium ", "typing keeps raw text");

  const canonical = savedModel({
    model_hash: "new-hash",
    display_name: "Canonical",
    base_url: "https://canonical.example/v1",
    model_id: "canonical-model",
    default_effort: "low",
    effort_options: ["low", "high"],
    default_context: "200k",
    context_options: ["200k", "1m"],
    custom_headers: { "X-Tenant": "tenant-a" },
  });
  f.replaceDraft(modelDraft.draftFromModel(canonical));
  assert.equal(f.current().model.display_name, "Canonical");
  assert.equal(f.current().model.base_url, "https://canonical.example/v1");
  assert.equal(effortInput().props.value, "low, high", "canonical adoption clears raw axis text");
  assert.equal(f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort").props.value, "low");
  assert.equal(f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context").props.value, "200k");
  assert.equal(
    f.h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers").props.text,
    JSON.stringify({ "X-Tenant": "tenant-a" }, null, 2),
  );
});

function withT(run: () => void) {
  const original = Object.getOwnPropertyDescriptor(globalThis, "t");
  Object.defineProperty(globalThis, "t", {
    configurable: true,
    value: (text: string, values: Record<string, string> = {}) => text.replace(/\{(\w+)\}/g, (match, key) => values[key] ?? match),
  });
  try { run(); } finally {
    if (original) Object.defineProperty(globalThis, "t", original);
    else Reflect.deleteProperty(globalThis, "t");
  }
}

test("null defaults display the effective first option while saving null", async () => {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const draft = modelDraft.draftFromModel(savedModel({
    default_effort: null,
    default_context: null,
    effort_options: ["low", "high"],
    context_options: ["200k", "1m"],
  }));
  const f = await fixture(draft, true);
  assert.equal(f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort").props.value, "low");
  assert.equal(f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context").props.value, "200k");
  withT(() => {
    const target = modelDraft.draftInput(f.current(), false);
    assert.equal(target.default_effort, null);
    assert.equal(target.default_context, null);
  });
});

test("a null window-derived context default displays the window token while saving null", async () => {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const draft = modelDraft.draftFromModel(savedModel({
    default_context: null,
    context_window_tokens: 128_000,
    context_options: ["200k", "1m"],
  }));
  const f = await fixture(draft, true);
  const select = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(select.props.value, "128000");
  assert.equal(select.props.disabled, true);
  withT(() => {
    const target = modelDraft.draftInput(f.current(), false);
    assert.equal(target.default_context, null);
  });
});
