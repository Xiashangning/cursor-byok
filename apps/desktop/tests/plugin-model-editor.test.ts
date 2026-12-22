import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import type { PluginModelDescriptor } from "../src/shared/api.ts";

// Execute the real PluginModelEditor. Option fields must keep the user's raw
// text while typing and normalize it only on blur, matching the built-in
// model editor contract.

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
          lib: { entry, formats: ["cjs"], fileName: "plugin-model-editor" },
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

function editorHarness() {
  const slots: any[] = [];
  const saved: any[] = [];
  const ref: any = { current: null };
  let cursor = 0;
  let dirty = true;
  let component!: (props: any, ref: any) => Node;
  let props: any;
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
    forwardRef(render: any) { return render; },
    useImperativeHandle(target: any, create: () => any) {
      cursor++;
      target.current = create();
    },
  };
  // Presentation children are rendered for real when they are function
  // components, so tests read the fields the editors actually compose.
  const visit = (value: any, predicate: (node: Node) => boolean): Node | undefined => {
    if (!value || typeof value !== "object") return;
    if (typeof value.type === "function") {
      const found = visit(value.type(value.props), predicate);
      if (found) return found;
    }
    if (value.type && value.props && predicate(value)) return value;
    for (const child of Object.values(value)) {
      const found = visit(child, predicate);
      if (found) return found;
    }
  };
  const render = () => {
    for (let pass = 0; pass < 100; pass++) {
      dirty = false;
      cursor = 0;
      tree = component(props, ref);
      if (!dirty) return tree;
    }
    throw new Error("PluginModelEditor did not settle after 100 render passes");
  };
  return {
    hooks,
    saved,
    render,
    mount(editor: (props: any, ref: any) => Node, model: PluginModelDescriptor) {
      component = editor;
      props = { model, busy: false, onSave: (input: any) => saved.push(input) };
      return render();
    },
    save() { ref.current.save(); return saved.at(-1); },
    node(type: string, predicate: (node: Node) => boolean = () => true): Node {
      const found = visit(tree, (node) => node.type === type && predicate(node));
      assert.ok(found, `missing component ${type}`);
      return found;
    },
  };
}

const model: PluginModelDescriptor = {
  id: "plugin:qoder:main:model",
  pluginId: "qoder",
  pluginName: "Qoder",
  providerId: "main",
  modelId: "deepseek-chat",
  displayName: "DeepSeek Chat",
  description: null,
  quotaSummary: null,
  modelNote: null,
  icon: "",
  providerType: "openai",
  maxOutputTokens: null,
  defaultEffort: null,
  defaultContext: null,
  effortOptions: ["low", "high"],
  contextOptions: ["200k"],
  images: false,
  enabled: true,
  fastModelId: null,
  customHeadersEnabled: false,
  customHeaders: {},
  defaultHeaders: {
    "User-Agent": "codex_cli_rs/0.172.0 (external, cli)",
    originator: "codex_cli_rs",
  },
  extraParamsEnabled: false,
  extraParams: {},
};

async function fixture() {
  const modelDefaults = await import("../src/shared/utils/modelDefaults.ts");
  (globalThis as any).t = (text: string, values: Record<string, string> = {}) => text.replace(/\{(\w+)\}/g, (match, key) => values[key] ?? match);
  const modelDraft = await import("../src/features/models/modelDraft.ts");
  const modelTooltip = await import("../src/features/models/modelTooltip.ts");
  const h = editorHarness();
  const leaves: Record<string, Record<string, string>> = {
    "../../shared/ui/Checkbox": { Checkbox: "Checkbox" },
    "../../shared/ui/FormControls": { FormField: "FormField", TextInput: "TextInput" },
    "../../shared/ui/MarkdownInput": { MarkdownInput: "MarkdownInput" },
    "../../shared/ui/Select": { Select: "Select" },
    "./ToggleJsonField": { ToggleJsonField: "ToggleJsonField" },
  };
  const jsx = {
    jsx: (type: string, props: Record<string, any>) => ({ type, props }),
    jsxs: (type: string, props: Record<string, any>) => ({ type, props }),
    Fragment: "Fragment",
  };
  const load = async (path: string, mocks: Record<string, any>) => {
    const loaded = { exports: {} as any };
    runInNewContext(await compile(path), {
      module: loaded,
      exports: loaded.exports,
      t: (text: string) => text,
      console,
      Error,
      require: (id: string) => {
        if (id in mocks) return mocks[id];
        if (id === "react/jsx-runtime") return jsx;
        if (id in leaves) return leaves[id];
        if (id.endsWith(".scss")) return {};
        throw new Error(`unmocked module import in test harness: ${id}`);
      },
    });
    return loaded.exports;
  };
  const modelDetails = await load("features/models/ModelDetailsFields.tsx", {
    "../../shared/utils/modelDefaults": modelDefaults,
  });
  const module = await load("features/models/PluginModelEditor.tsx", {
    "../../shared/utils/modelDefaults": modelDefaults,
    "./ModelDetailsFields": modelDetails,
    "./modelDraft": modelDraft,
    "./modelTooltip": modelTooltip,
    react: h.hooks,
  });
  return { module, h };
}

test("a blank display name cannot be saved", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, model);
  const displayName = h.node("TextInput", (node) => node.props.required === true);
  assert.equal(displayName.props.value, "DeepSeek Chat");
  displayName.props.onChange({ target: { value: "   " } });
  h.render();
  assert.throws(() => h.save(), /显示名称不能为空/);
  assert.equal(h.saved.length, 0);
});

test("note preview shows the display name prefix the client receives", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    description: "Plugin note",
    quotaSummary: "额度：\n- 周额度 70%",
    modelNote: "限免 · 1x 额度消耗",
  });
  const note = h.node("MarkdownInput", (node) => node.props.label === "备注");
  assert.equal(
    note.props.previewValue,
    "**DeepSeek Chat**<br>Plugin note<br><br><i>额度：<br>- 周额度 70%</i>\n\n<u>限免 · 1x 额度消耗</u>",
  );
});

test("option fields keep raw text while typing and format on blur", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, model);

  const effort = () => h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项");
  const context = () => h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项");
  assert.equal(effort().props.value, "low, high");
  assert.equal(context().props.value, "200k");

  // Typing is never rewritten; normalization happens at blur.
  effort().props.onChange({ target: { value: " low ,high ,medium " } });
  h.render();
  assert.equal(effort().props.value, " low ,high ,medium ");
  effort().props.onBlur({ target: { value: " low ,high ,medium " } });
  h.render();
  assert.equal(effort().props.value, "low, high, medium");

  context().props.onChange({ target: { value: "200k,1m,200k" } });
  h.render();
  assert.equal(context().props.value, "200k,1m,200k");
  context().props.onBlur({ target: { value: "200k,1m,200k" } });
  h.render();
  assert.equal(context().props.value, "200k, 1m");

  // The payload carries the parsed axis, never the raw text.
  const input = h.save();
  assert.deepEqual(input.effortOptions, ["low", "high", "medium"]);
  assert.deepEqual(input.contextOptions, ["200k", "1m"]);
});

test("custom headers show the stored override verbatim and default headers are read-only descriptor data", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, model);
  const headers = h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers");
  assert.equal(headers.props.enabled, false);
  assert.equal(headers.props.text, JSON.stringify(model.customHeaders, null, 2));
  const defaults = h.node("FormField", (node) => node.props.label === "默认 Headers");
  assert.equal(defaults.props.children.props.children, JSON.stringify(model.defaultHeaders, null, 2));
  assert.deepEqual(JSON.parse(defaults.props.children.props.children), model.defaultHeaders);
});

test("stored headers stay preserve until edited while typed headers replace literally", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    customHeadersEnabled: true,
    customHeaders: { Authorization: "••••••••", "X-Client": "cursor-byok" },
    extraParamsEnabled: true,
    extraParams: { temperature: 0.2 },
  });

  const headers = () => h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers");
  const extra = () => h.node("ToggleJsonField", (node) => node.props.label === "额外参数");
  assert.equal(
    headers().props.text,
    JSON.stringify({ Authorization: "••••••••", "X-Client": "cursor-byok" }, null, 2),
  );
  assert.deepEqual(JSON.parse(extra().props.text), { temperature: 0.2 });
  let input = h.save();
  assert.equal(input.customHeadersEnabled, true);
  assert.deepEqual(input.customHeaders, {
    Authorization: { op: "preserve" },
    "X-Client": { op: "preserve" },
  });
  assert.equal(input.extraParamsEnabled, true);
  assert.deepEqual(input.extraParams, { temperature: 0.2 });

  // Retyping a literal marker over a replaced value is ordinary literal input.
  headers().props.onTextChange('{"Authorization":"typed","X-Client":"cursor-byok"}');
  h.render();
  headers().props.onTextChange('{"Authorization":"••••••••","X-Client":"cursor-byok"}');
  h.render();
  assert.deepEqual(h.save().customHeaders, {
    Authorization: "••••••••",
    "X-Client": { op: "preserve" },
  });

  // Editing stored values replaces them while untouched stored headers preserve.
  headers().props.onTextChange('{"Authorization":"••••••••","X-Client":"edited"}');
  h.render();
  input = h.save();
  assert.deepEqual(input.customHeaders, {
    Authorization: "••••••••",
    "X-Client": "edited",
  });

  // A new sensitive-looking header typed with the marker is a literal replacement.
  headers().props.onTextChange('{"X-Tenant":"tenant-a","X-Api-Key":"••••••••"}');
  h.render();
  assert.deepEqual(h.save().customHeaders, {
    "X-Tenant": "tenant-a",
    "X-Api-Key": "••••••••",
  });

  // Omission clears headers.
  headers().props.onTextChange("{}");
  h.render();
  assert.deepEqual(h.save().customHeaders, {});

  headers().props.onTextChange('{"X-Tenant":1}');
  h.render();
  assert.throws(() => h.save(), /自定义 Headers 的值必须都是字符串/);
  headers().props.onTextChange("{}");
  extra().props.onTextChange("[]");
  h.render();
  assert.throws(() => h.save(), /额外参数 必须是 JSON 对象/);
});

test("editing extra params text parses and saves the edited object", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    extraParamsEnabled: true,
    extraParams: { temperature: 0.2 },
  });
  const extra = () => h.node("ToggleJsonField", (node) => node.props.label === "额外参数");
  extra().props.onTextChange('{"top_p":0.9,"max_tokens":1024}');
  h.render();
  assert.equal(extra().props.text, '{"top_p":0.9,"max_tokens":1024}');
  const input = h.save();
  assert.equal(input.extraParamsEnabled, true);
  assert.deepEqual(input.extraParams, { top_p: 0.9, max_tokens: 1024 });
});

test("null defaults display the effective axis defaults while saving null", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    defaultEffort: null,
    defaultContext: null,
    effortOptions: ["low", "high"],
    contextOptions: ["200k", "1m"],
  });
  const effort = h.node("Select", (node) => node.props.ariaLabel === "默认 Effort");
  const context = h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(effort.props.value, "low");
  assert.equal(context.props.value, "200k");
  const input = h.save();
  assert.equal(input.defaultEffort, null);
  assert.equal(input.defaultContext, null);
});

test("retyping a plugin axis preserves a still-valid explicit default", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    effortOptions: ["low", "high"],
    contextOptions: ["200k", "1m"],
    defaultEffort: "high",
    defaultContext: "1m",
  });
  const effort = () => h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项");
  const context = () => h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项");
  effort().props.onChange({ target: { value: "lo" } });
  context().props.onChange({ target: { value: "1" } });
  h.render();
  effort().props.onChange({ target: { value: "low, high" } });
  context().props.onChange({ target: { value: "200k, 1m" } });
  h.render();
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Effort").props.value, "high");
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Context").props.value, "1m");
  const input = h.save();
  assert.deepEqual(input.effortOptions, ["low", "high"]);
  assert.deepEqual(input.contextOptions, ["200k", "1m"]);
  assert.equal(input.defaultEffort, "high");
  assert.equal(input.defaultContext, "1m");
});

test("changing a non-empty plugin axis displays runtime fallback and sends raw defaults", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    effortOptions: ["low", "high"],
    contextOptions: ["200k", "1m"],
    defaultEffort: "high",
    defaultContext: "1m",
  });
  const effort = () => h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项");
  const context = () => h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项");
  effort().props.onChange({ target: { value: "low, medium" } });
  context().props.onChange({ target: { value: "200k, 500k" } });
  h.render();
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Effort").props.value, "low");
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Context").props.value, "200k");
  const input = h.save();
  assert.deepEqual(input.effortOptions, ["low", "medium"]);
  assert.deepEqual(input.contextOptions, ["200k", "500k"]);
  assert.equal(input.defaultEffort, "high");
  assert.equal(input.defaultContext, "1m");
});

test("clearing plugin options hides defaults and leaves reset to server policy", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    effortOptions: ["low", "high"],
    contextOptions: ["200k", "1m"],
    defaultEffort: "high",
    defaultContext: "1m",
  });
  const effort = () => h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项");
  const context = () => h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项");

  context().props.onChange({ target: { value: "" } });
  effort().props.onChange({ target: { value: "  " } });
  h.render();
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Effort").props.value, "");
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Effort").props.disabled, true);
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Context").props.value, "");
  assert.equal(h.node("Select", (node) => node.props.ariaLabel === "默认 Context").props.disabled, true);
  const input = h.save();
  assert.deepEqual(input.effortOptions, []);
  assert.deepEqual(input.contextOptions, []);
  assert.equal(input.defaultEffort, "high");
  assert.equal(input.defaultContext, "1m");
});
