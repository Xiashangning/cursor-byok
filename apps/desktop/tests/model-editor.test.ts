import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Execute the real CursorModelEditor through the shared Vite/JSX harness. The
// editor's blank-default and numeric-limit contracts must match the
// save/validate path, not just the rendered label text.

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

async function fixture(initialDraft?: any) {
  const modelDefaults = await import("../src/shared/utils/modelDefaults.ts");
  const modelAxes = await import("../src/features/models/modelAxes.ts");
  const modelTooltip = await import("../src/features/models/modelTooltip.ts");
  const h = editorHarness();
  // The detail fields are a shared child component; execute the real one so
  // tests read the props the editor actually passes to each field.
  const modelDetails = await load("features/models/ModelDetailsFields.tsx", {
    "../../shared/utils/modelDefaults": modelDefaults,
    "./modelAxes": modelAxes,
  }, h.hooks);
  const mocks = {
    "../../shared/utils/modelDefaults": modelDefaults,
    "./modelAxes": modelAxes,
    "./modelTooltip": modelTooltip,
    "./ModelDetailsFields": modelDetails,
  };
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
  return { h, module, current: () => latest };
}

function anthropicDraft(baseDraft: any, patch: Record<string, any> = {}) {
  return {
    ...baseDraft,
    providerId: "builtin/anthropic",
    model: {
      ...baseDraft.model,
      type: "anthropic",
      base_url: "https://api.anthropic.com",
      model_id: "claude-sonnet",
      display_name: "Claude Sonnet",
      tooltip_data: "Note",
      api_key: "sk-test",
      openai_endpoint: "",
      ...patch,
    },
  };
}

test("display name is explicitly required", async () => {
  const f = await fixture();
  const field = f.h.node("FormField", (node) => node.props.label === "显示名称");
  const input = onlyChild(field);
  assert.equal(input.props.required, true);
});

test("note preview shows the display name prefix the client receives", async () => {
  const base = await fixture();
  const f = await fixture(anthropicDraft(base.module.emptyCursorModelDraft()));
  const note = f.h.node("MarkdownInput", (node) => node.props.label === "备注");
  assert.equal(note.props.previewValue, "**Claude Sonnet**<br>Note");
});

test("Anthropic output limit is required instead of promising a blank default", async () => {
  const base = await fixture();
  const f = await fixture(anthropicDraft(base.module.emptyCursorModelDraft()));
  const field = f.h.node("FormField", (node) => node.props.label === "最大输出 Token");
  assert.equal(field.props.hint, undefined, "a required field must not promise a server default");
  const input = onlyChild(field);
  assert.equal(input.props.required, true);
  assert.equal(input.props.min, 1);
});

test("thinking budget uses the 1024 minimum with or without an effort axis", async () => {
  const base = await fixture();

  const noAxis = await fixture(anthropicDraft(base.module.emptyCursorModelDraft(), { effort_options: [] }));
  const noAxisField = noAxis.h.node("FormField", (node) => node.props.label === "思考预算 Token");
  assert.equal(onlyChild(noAxisField).props.min, 1024);

  const withAxis = await fixture(anthropicDraft(base.module.emptyCursorModelDraft(), { effort_options: ["low", "high"] }));
  const withAxisField = withAxis.h.node("FormField", (node) => node.props.label === "思考预算 Token");
  assert.equal(onlyChild(withAxisField).props.min, 1024);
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
  const base = await fixture();
  const draft = base.module.emptyCursorModelDraft();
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
