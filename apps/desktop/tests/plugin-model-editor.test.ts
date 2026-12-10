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
  const modelAxes = await import("../src/features/models/modelAxes.ts");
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
    "./modelAxes": modelAxes,
  });
  const module = await load("features/models/PluginModelEditor.tsx", {
    "../../shared/utils/modelDefaults": modelDefaults,
    "./modelAxes": modelAxes,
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

test("headers default to the current plugin CLI identity when no override is enabled", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, model);
  const headers = h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers");
  assert.equal(headers.props.enabled, false);
  assert.deepEqual(JSON.parse(headers.props.text), model.defaultHeaders);
});

test("request headers and extra params use the built-in JSON validation and save parsed values", async () => {
  const { module, h } = await fixture();
  h.mount(module.PluginModelEditor, {
    ...model,
    customHeadersEnabled: true,
    customHeaders: { "X-Client": "cursor-byok" },
    extraParamsEnabled: true,
    extraParams: { temperature: 0.2 },
  });

  const headers = () => h.node("ToggleJsonField", (node) => node.props.label === "自定义 Headers");
  const extra = () => h.node("ToggleJsonField", (node) => node.props.label === "额外参数");
  assert.deepEqual(JSON.parse(headers().props.text), {
    ...model.defaultHeaders,
    "X-Client": "cursor-byok",
  });
  assert.deepEqual(JSON.parse(extra().props.text), { temperature: 0.2 });

  headers().props.onTextChange('{"X-Tenant":"tenant-a"}');
  extra().props.onTextChange('{"service_tier":"priority"}');
  h.render();
  const input = h.save();
  assert.equal(input.customHeadersEnabled, true);
  assert.deepEqual(input.customHeaders, { "X-Tenant": "tenant-a" });
  assert.equal(input.extraParamsEnabled, true);
  assert.deepEqual(input.extraParams, { service_tier: "priority" });

  headers().props.onTextChange('{"X-Tenant":1}');
  h.render();
  assert.throws(() => h.save(), /自定义 Headers 的值必须都是字符串/);
  headers().props.onTextChange("{}");
  extra().props.onTextChange("[]");
  h.render();
  assert.throws(() => h.save(), /额外参数 必须是 JSON 对象/);
});
