import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Execute the real compiled CursorModelEditor and modelPresets, not source-text
// matches. Only React hooks, the JSX runtime and presentation children are
// mocked, following the existing component-harness pattern (no new framework).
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
      if (id.startsWith("../assets/")) return id;
      const leaves: Record<string, Record<string, string>> = {
        "../../shared/ui/Button": { Button: "Button" },
        "../../shared/ui/Checkbox": { Checkbox: "Checkbox" },
        "../../shared/ui/FormControls": { FormField: "FormField", SecretTextInput: "SecretTextInput", TextInput: "TextInput" },
        "../../shared/ui/JsonEditor": { JsonEditor: "JsonEditor" },
        "../../shared/ui/MarkdownInput": { MarkdownInput: "MarkdownInput" },
        "../../shared/ui/Select": { Combobox: "Combobox", Select: "Select" },
        "../../shared/ui/Switch": { Switch: "Switch" },
        "../../shared/ui/icons": { claudeIcon: "claudeIcon", openAiIcon: "openAiIcon" },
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

async function fixture(initialDraft?: any) {
  const modelDefaults = await import("../src/shared/utils/modelDefaults.ts");
  const modelAxes = await import("../src/features/models/modelAxes.ts");
  const presets = await load("shared/utils/modelPresets.ts", { "./modelDefaults": modelDefaults }, {});
  const modelTooltip = await import("../src/features/models/modelTooltip.ts");
  const mocks = {
    "../../shared/utils/modelDefaults": modelDefaults,
    "../../shared/utils/modelPresets": presets,
    "./modelAxes": modelAxes,
    "./modelTooltip": modelTooltip,
    "./CursorPresetChips": { CursorPresetChips: "CursorPresetChips" },
  };
  const h = editorHarness();
  const module = await load("features/models/CursorModelEditor.tsx", mocks, h.hooks);
  let latest = initialDraft ?? module.emptyCursorModelDraft();
  h.mount(() => {
    const [draft, setDraft] = h.hooks.useState(latest);
    latest = draft;
    return module.CursorModelEditor({
      draft, modelOptions: [], discovering: false, editingExisting: false,
      onChange: (next: any) => { latest = next; setDraft(next); },
      onDiscover: async () => false,
    });
  });
  return { h, module, presets, current: () => latest };
}

test("Kimi preset uses the current Kimi Code CLI identity headers", async () => {
  const f = await fixture();
  const kimi = f.presets.modelPresets.find((preset: { key: string }) => preset.key === "kimi");
  for (const endpoint of [kimi.endpoints.anthropic, kimi.endpoints.openai]) {
    assert.equal(endpoint.customHeaders["User-Agent"], "kimi-code-cli/2.7.3");
    assert.equal(endpoint.customHeaders["X-Msh-Platform"], "kimi_code_cli");
    assert.equal(endpoint.customHeaders["X-Msh-Version"], "2.7.3");
  }
});

test("preset writes the numeric window without forcing it into the context axis", async () => {
  const f = await fixture();
  const before = f.current().model;
  assert.deepEqual([...before.context_options], ["200k", "356k", "800k", "1m"]);
  assert.equal(before.default_context, null);
  f.h.node("CursorPresetChips").props.onPick(f.presets.modelPresets[0]); // 智谱 GLM, glm-5.3, window 1000000
  f.h.render();
  const after = f.current().model;
  assert.equal(after.context_window_tokens, 1_000_000);
  assert.deepEqual([...after.context_options], [...before.context_options], "axis must not gain a forced window first option");
  assert.equal(after.default_context, null, "preset must not rewrite the explicit default context");
  assert.equal(after.model_id, "glm-5.3");
  assert.equal(after.base_url, "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions", "openai-protocol endpoint of the preset");
  f.h.render();
  const select = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(select.props.value, "1m", "window-derived default matches the token-equal axis option");
  assert.equal(select.props.disabled, true, "window has priority, so the named default is not user-selectable");
});

test("an off-axis window-derived default is displayed truthfully and disabled", async () => {
  const f = await fixture();
  f.h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项")
    .props.onChange({ target: { value: "200k, 1m" } });
  f.h.render();
  const seeded = { ...f.current(), model: { ...f.current().model, default_context: "128000", context_window_tokens: 128_000 } };
  const g = await fixture(seeded);
  const select = g.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(select.props.value, "128000", "the real stored default is shown, not the first axis option");
  assert.equal(select.props.disabled, true);
  const effort = g.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort");
  assert.equal(effort.props.value, "low");
  assert.equal(effort.props.disabled, false);
});

test("empty axes render disabled empty default selects", async () => {
  const empty = await fixture();
  const seeded = {
    ...empty.current(),
    model: {
      ...empty.current().model,
      effort_options: [], context_options: [], default_effort: null, default_context: null,
    },
  };
  const f = await fixture(seeded);
  assert.equal(f.h.node("TextInput", (node) => node.props["aria-label"] === "Effort 选项").props.value, "");
  assert.equal(f.h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项").props.value, "");
  const effort = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Effort");
  const context = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(effort.props.value, "");
  assert.equal(effort.props.disabled, true);
  assert.equal(context.props.value, "");
  assert.equal(context.props.disabled, true);
});

test("editing the axis text keeps an explicit on-axis default, and a named default stays selectable", async () => {
  const empty = await fixture();
  const seeded = {
    ...empty.current(),
    model: {
      ...empty.current().model,
      context_options: ["200k", "1m"], default_context: "1m",
    },
  };
  const f = await fixture(seeded);
  f.h.node("TextInput", (node) => node.props["aria-label"] === "Context 选项")
    .props.onChange({ target: { value: "200k, 1m, 500k" } });
  f.h.render();
  assert.deepEqual([...f.current().model.context_options], ["200k", "1m", "500k"]);
  assert.equal(f.current().model.default_context, "1m", "editing the axis must not snap the explicit default");
  const select = f.h.node("Select", (node) => node.props.ariaLabel === "默认 Context");
  assert.equal(select.props.value, "1m");
  assert.equal(select.props.disabled, false);
  select.props.onChange("500k");
  f.h.render();
  assert.equal(f.current().model.default_context, "500k");
});
