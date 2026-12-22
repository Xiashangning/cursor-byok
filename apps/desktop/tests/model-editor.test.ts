import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Execute the real CursorModelEditor through the shared Vite/JSX harness. The
// editor's field contracts must match the save path, not just rendered labels.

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
          lib: { entry, formats: ["cjs"], fileName: "model-editor" },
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
      // Reviewable leaf stubs: the assertions read these component names and
      // their props, never their rendered internals.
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

function onlyChild(node: Node): Node {
  const children = Array.isArray(node.props.children) ? node.props.children : [node.props.children];
  const elements = children.filter((child: any) => child && typeof child === "object" && child.type);
  assert.equal(elements.length, 1, `expected one child under ${node.type}`);
  return elements[0];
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

const withT = (run: () => void) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "t");
  Object.defineProperty(globalThis, "t", {
    configurable: true,
    value: (text: string, values: Record<string, string> = {}) => text.replace(/\{(\w+)\}/g, (match, key) => values[key] ?? match),
  });
  try { run(); } finally {
    if (original) Object.defineProperty(globalThis, "t", original);
    else Reflect.deleteProperty(globalThis, "t");
  }
};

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
  h.mount(() => {
    const [draft, setDraft] = h.hooks.useState(latest);
    latest = draft;
    return module.CursorModelEditor({
      draft, modelOptions: [], discovering: false, editingExisting,
      onChange: (next: any) => { latest = next; setDraft(next); },
      onDiscover: async () => false,
    });
  });
  return { h, module, modelDraft, current: () => latest };
}

async function configuredDraft(patch: Record<string, any> = {}) {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const draft = modelDraft.draftFromDefaults(serverDefaults());
  draft.model = {
    ...draft.model,
    base_url: "https://api.example.com/v1",
    model_id: "gpt-test",
    display_name: "Example Model",
    tooltip_data: "Note",
    ...patch,
  };
  draft.apiKey = { op: "replace", value: "sk-test" };
  return draft;
}

test("display name is explicitly required", async () => {
  const f = await fixture();
  const field = f.h.node("FormField", (node) => node.props.label === "显示名称");
  const input = onlyChild(field);
  assert.equal(input.props.required, true);
});

test("output token input keeps its positive minimum control and note preview", async () => {
  const f = await fixture(await configuredDraft({ max_completion_tokens: 128 }));
  const output = f.h.node("TextInput", (node) => node.props.type === "number");
  assert.equal(output.props.min, 1);
  assert.equal(output.props.value, "128");
  assert.equal(output.props.placeholder, "留空使用上游默认值");
});

test("note preview shows the display name prefix the client receives", async () => {
  const f = await fixture(await configuredDraft());
  const note = f.h.node("MarkdownInput", (node) => node.props.label === "备注");
  assert.equal(note.props.previewValue, "**Example Model**<br>Note");
});

test("image capability is explicit and defaults off", async () => {
  const f = await fixture();
  assert.equal(f.current().model.supports_images, false);
  const checkbox = f.h.node("Checkbox", (node) => node.props.label === "支持图片输入");
  assert.equal(checkbox.props.checked, false);
  checkbox.props.onChange(true);
  f.h.render();
  assert.equal(f.current().model.supports_images, true);
  assert.equal(
    f.h.node("Checkbox", (node) => node.props.label === "支持图片输入").props.checked,
    true,
  );
});

test("option fields keep raw text while typing and format on blur", async () => {
  const draft = await configuredDraft();
  draft.model.effort_options = ["low", "high"];
  draft.model.context_options = ["200k"];
  const f = await fixture(draft);
  const field = (label: string) => f.h.node("TextInput", (node) => node.props["aria-label"] === label);

  assert.equal(field("Effort 选项").props.value, "low, high");
  field("Effort 选项").props.onChange({ target: { value: " low ,high ,max " } });
  f.h.render();
  assert.equal(field("Effort 选项").props.value, " low ,high ,max ", "typing must not be rewritten");
  assert.deepEqual(f.current().model.effort_options, ["low", "high", "max"]);
  field("Effort 选项").props.onBlur({ target: { value: " low ,high ,max " } });
  f.h.render();
  assert.equal(field("Effort 选项").props.value, "low, high, max");

  field("Context 选项").props.onChange({ target: { value: "200k,1m,200k" } });
  f.h.render();
  assert.equal(field("Context 选项").props.value, "200k,1m,200k");
  field("Context 选项").props.onBlur({ target: { value: "200k,1m,200k" } });
  f.h.render();
  assert.equal(field("Context 选项").props.value, "200k, 1m");
  assert.deepEqual(f.current().model.context_options, ["200k", "1m"]);
});

test("API key starts in explicit preserve state when editing and switches on input", async () => {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const existing = await fixture(modelDraft.draftFromModel(savedModel()), true);
  const input = () => existing.h.node("SecretTextInput", (node) => Boolean(node.props));
  assert.equal(input().props.value, "");
  assert.equal(input().props.placeholder, "••••••••");
  assert.equal(existing.current().apiKey.op, "preserve");
  input().props.onChange({ target: { value: "sk-new" } });
  existing.h.render();
  assert.deepEqual(existing.current().apiKey, { op: "replace", value: "sk-new" });
  assert.equal(input().props.value, "sk-new");
  input().props.onChange({ target: { value: "••••••••" } });
  existing.h.render();
  assert.deepEqual(existing.current().apiKey, { op: "replace", value: "••••••••" });
  input().props.onChange({ target: { value: "" } });
  existing.h.render();
  assert.equal(existing.current().apiKey.op, "preserve");
  assert.equal(input().props.placeholder, "••••••••");

  const fresh = await fixture();
  const freshInput = fresh.h.node("SecretTextInput", (node) => Boolean(node.props));
  assert.equal(freshInput.props.value, "");
  assert.equal(freshInput.props.placeholder, "sk-xxxxxx");
  assert.deepEqual(fresh.current().apiKey, { op: "replace", value: "" });
});

test("header edits preserve untouched stored entries and replace or remove edited ones", async () => {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const draft = modelDraft.draftFromModel(savedModel({
    custom_headers: { Authorization: "••••••••", "X-Tenant": "tenant-a" },
  }));
  const f = await fixture(draft, true);
  const headers = () => f.h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers");
  assert.equal(headers().props.text, JSON.stringify({ Authorization: "••••••••", "X-Tenant": "tenant-a" }, null, 2));

  headers().props.onTextChange('{"Authorization":"Bearer new","X-Tenant":"tenant-a"}');
  f.h.render();
  withT(() => {
    const target = modelDraft.draftInput(f.current(), false);
    assert.deepEqual(target.api_key, { op: "preserve" });
    assert.deepEqual(target.custom_headers, {
      Authorization: "Bearer new",
      "X-Tenant": { op: "preserve" },
    });
  });

  headers().props.onTextChange('{"Authorization":"Bearer new","X-New":"••••••••"}');
  f.h.render();
  withT(() => {
    const target = modelDraft.draftInput(f.current(), false);
    assert.deepEqual(target.custom_headers, {
      Authorization: "Bearer new",
      "X-New": "••••••••",
    });
  });
});

test("existing stored headers are shown verbatim without default header merging", async () => {
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const draft = modelDraft.draftFromModel(savedModel({ custom_headers: {} }));
  const f = await fixture(draft, true);
  const headers = f.h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers");
  assert.equal(headers.props.text, "{}");
  assert.doesNotMatch(headers.props.text, /User-Agent|originator/);
});
