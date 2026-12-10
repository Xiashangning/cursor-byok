import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

const compiled = new Map();
const cssModule = new Proxy({}, { get: (_target, key) => String(key) });
const jsxRuntime = {
  jsx: (type, props) => ({ type, props }),
  jsxs: (type, props) => ({ type, props }),
  Fragment: "Fragment",
};

async function load(relative, mocks, globals = {}) {
  const entry = fileURLToPath(new URL(relative, import.meta.url));
  if (!compiled.has(entry)) {
    compiled.set(entry, (async () => {
      const result = await build({
        configFile: false,
        logLevel: "silent",
        build: {
          write: false,
          minify: false,
          lib: { entry, formats: ["cjs"], fileName: "settings-ui" },
          rollupOptions: { external: (id) => id !== entry },
        },
      });
      const output = (Array.isArray(result) ? result[0] : result);
      const code = output.output.find((item) => item.type === "chunk")?.code;
      assert.ok(code);
      return code;
    })());
  }
  const module = { exports: {} };
  runInNewContext(await compiled.get(entry), {
    module,
    exports: module.exports,
    t: (source, params) => params
      ? source.replace(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g, (_match, name) => String(params[name]))
      : source,
    console,
    Error,
    ...globals,
    require: (id) => {
      if (id in mocks) return mocks[id];
      if (id === "react/jsx-runtime") return jsxRuntime;
      if (id.endsWith(".scss")) return cssModule;
      throw new Error(`unmocked module import in settings UI test: ${id}`);
    },
  });
  return module.exports;
}

function findAll(value, predicate, found = []) {
  if (!value || typeof value !== "object") return found;
  if (value.type && value.props && predicate(value)) found.push(value);
  for (const child of Object.values(value)) findAll(child, predicate, found);
  return found;
}

function find(value, predicate) {
  return findAll(value, predicate)[0];
}

const hooks = {
  useState: (initial) => [initial, () => {}],
  useEffect: () => {},
};

test("proxy edit fields are locked during save", async () => {
  const { ProxySettingsCard } = await load("../src/features/settings/ProxySettingsCard.tsx", {
    react: hooks,
    "../../shared/ui/Button": { Button: "Button" },
    "../../shared/ui/Checkbox": { Checkbox: "Checkbox" },
    "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
    "../../shared/ui/FormControls": { TextInput: "TextInput" },
    "../../shared/ui/Select": { Select: "Select" },
    "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
  });
  const tree = ProxySettingsCard({
    settings: null,
    draft: { mode: "custom", address: "http://127.0.0.1:7890", auth_enabled: true, username: "user", password: "secret" },
    editing: true,
    saving: true,
    onDraftChange: () => {},
    onEdit: () => {},
    onCancel: () => {},
    onSave: () => {},
    onReset: () => {},
  });
  const inputs = findAll(tree, (node) => node.type === "TextInput");
  assert.ok(inputs.every((node) => node.props.disabled));
  assert.equal(find(tree, (node) => node.type === "Select").props.disabled, true);
  assert.equal(find(tree, (node) => node.type === "Checkbox").props.disabled, true);
});

async function imageGenerationFixture({ readFailure = null } = {}) {
  const redacted = "••••••••";
  let settings = { base_url: "https://images.example", model: "image-1", api_key: redacted };
  let saveFailure = null;
  let saveGate;
  let releaseSave;
  let reads = 0;
  const writes = [];
  const messages = [];
  const inflight = new Set();
  const track = (call) => {
    inflight.add(call);
    void call.then(() => inflight.delete(call), () => inflight.delete(call));
    return call;
  };
  const api = {
    imageGenerationSettings: () => track((async () => {
      reads += 1;
      if (readFailure) throw new Error(readFailure);
      return { ...settings };
    })()),
    setImageGenerationSettings: (input) => track((async () => {
      const payload = { base_url: input.base_url, model: input.model, api_key: input.api_key };
      writes.push(payload);
      if (saveGate) await saveGate;
      if (saveFailure) throw new Error(saveFailure);
      settings = { ...payload, api_key: payload.api_key ? redacted : "" };
      return { ...settings };
    })()),
  };

  const slots = [];
  const effects = [];
  let cursor = 0;
  let tree;
  const hooks = {
    useState(initial) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = initial;
      return [slots[index], (value) => { slots[index] = typeof value === "function" ? value(slots[index]) : value; }];
    },
    useRef(initial) {
      return slots[cursor++] ??= { current: initial };
    },
    useEffect(setup, deps) {
      const index = cursor++;
      if (index in slots && deps.every((value, i) => Object.is(value, slots[index][i]))) return;
      slots[index] = deps;
      effects.push(setup);
    },
  };
  const { ImageGenerationSettingsCard } = await load("../src/features/settings/ImageGenerationSettingsCard.tsx", {
    react: hooks,
    "../../shared/api": { api },
    "../../shared/ui/Button": { Button: "Button" },
    "../../shared/ui/FormControls": { FormField: "FormField", TextInput: "TextInput", SecretTextInput: "SecretTextInput" },
    "../../shared/ui/Modal": { Modal: "Modal" },
    "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
    "../../shared/ui/message": { useMessage: () => (text) => messages.push(text) },
  });

  function render() {
    cursor = 0;
    tree = ImageGenerationSettingsCard();
    effects.splice(0).forEach((setup) => setup());
  }
  function configure() {
    const result = find(tree, (node) => node.props.children === "编辑");
    assert.ok(result, "missing edit action");
    return result;
  }
  function modal() {
    const result = find(tree, (node) => node.type === "Modal");
    assert.ok(result, "missing image generation modal");
    return result;
  }
  function input(label) {
    const result = find(modal(), (node) => node.props["aria-label"] === label);
    assert.ok(result, `missing image generation input: ${label}`);
    return result;
  }
  function clearButton() {
    const result = find(modal(), (node) => node.type === "Button" && node.props.children === "清除配置");
    assert.ok(result, "missing clear action");
    return result;
  }
  const drain = () => new Promise((resolve) => setImmediate(resolve));
  async function flush() {
    for (let round = 0; round < 20; round++) {
      if (inflight.size) await Promise.allSettled([...inflight]);
      await drain();
      render();
      if (!inflight.size) return;
    }
    throw new Error("image generation requests did not settle");
  }

  render();
  await flush();
  return {
    writes, messages, modal, input, clearButton, flush,
    reads: () => reads,
    text: () => JSON.stringify(tree),
    alerts: () => findAll(tree, (node) => node.props.role === "alert").map((node) => node.props.children),
    open() { configure().props.onClick(); render(); },
    change(label, value) { input(label).props.onChange({ target: { value } }); render(); },
    cancel() { modal().props.onClose(); render(); },
    save() { modal().props.onSubmit(); render(); },
    clear() { clearButton().props.onClick(); render(); },
    failSave(value) { saveFailure = value; },
    pauseSave() { saveGate = new Promise((resolve) => { releaseSave = resolve; }); },
    resumeSave() { releaseSave?.(); saveGate = undefined; },
  };
}

test("image generation reads settings and model-only saves preserve the redacted key", async () => {
  const f = await imageGenerationFixture();
  assert.equal(f.reads(), 1);

  f.open();
  assert.equal(f.modal().props.open, true);
  assert.equal(f.input("服务器地址").props.value, "https://images.example");
  assert.equal(f.input("模型名称").props.value, "image-1");
  assert.equal(f.input("API Key").props.value, "••••••••");
  f.change("模型名称", "  image-2  ");
  f.save();
  await f.flush();

  assert.deepEqual(f.writes, [{
    base_url: "https://images.example",
    model: "image-2",
    api_key: "••••••••",
  }]);
  assert.equal(f.modal().props.open, false);
  assert.ok(f.text().includes("image-2"));
  assert.equal(f.messages.length, 1);
});

test("image generation cancel discards every unsaved field", async () => {
  const f = await imageGenerationFixture();
  f.open();
  f.change("服务器地址", "https://draft.example");
  f.change("模型名称", "draft-model");
  f.change("API Key", "draft-secret");
  f.cancel();
  assert.equal(f.modal().props.open, false);

  f.open();
  assert.equal(f.input("服务器地址").props.value, "https://images.example");
  assert.equal(f.input("模型名称").props.value, "image-1");
  assert.equal(f.input("API Key").props.value, "••••••••");
  assert.deepEqual(f.writes, []);
});

test("image generation clear sends three empty fields", async () => {
  const f = await imageGenerationFixture();
  f.open();
  f.clear();
  assert.equal(f.input("服务器地址").props.value, "");
  assert.equal(f.input("模型名称").props.value, "");
  assert.equal(f.input("API Key").props.value, "");
  f.save();
  await f.flush();

  assert.deepEqual(f.writes, [{ base_url: "", model: "", api_key: "" }]);
  assert.equal(f.modal().props.open, false);
});

test("image generation busy state locks fields, clear, close, and repeat saves", async () => {
  const f = await imageGenerationFixture();
  f.open();
  f.change("模型名称", "image-busy");
  f.pauseSave();
  f.save();
  assert.equal(f.modal().props.busy, true);
  for (const label of ["服务器地址", "模型名称", "API Key"]) {
    assert.equal(f.input(label).props.disabled, true);
  }
  assert.equal(f.clearButton().props.disabled, true);

  f.save();
  f.cancel();
  assert.equal(f.modal().props.open, true);
  assert.equal(f.writes.length, 1);

  f.resumeSave();
  await f.flush();
  assert.equal(f.modal().props.open, false);
  assert.equal(f.writes.length, 1);
});

test("image generation save failure retains the draft and allows retry", async () => {
  const f = await imageGenerationFixture();
  f.open();
  f.change("模型名称", "image-retry");
  f.failSave("save failed");
  f.save();
  await f.flush();

  assert.equal(f.modal().props.open, true);
  assert.equal(f.modal().props.busy, false);
  assert.equal(f.input("模型名称").props.value, "image-retry");
  assert.ok(f.alerts().includes("save failed"));
  assert.deepEqual(f.messages, []);

  f.failSave(null);
  f.save();
  await f.flush();
  assert.equal(f.modal().props.open, false);
  assert.equal(f.writes.length, 2);
  assert.equal(f.messages.length, 1);
});

test("image generation edit and save handlers cannot replace settings after a failed initial read", async () => {
  const f = await imageGenerationFixture({ readFailure: "read failed" });
  f.open();
  assert.equal(f.modal().props.open, false);
  f.save();
  await f.flush();
  assert.deepEqual(f.writes, []);
  assert.ok(f.alerts().includes("read failed"));
});