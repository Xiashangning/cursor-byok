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
          lib: { entry, formats: ["cjs"], fileName: "floating-accessibility" },
          rollupOptions: { external: (id) => id !== entry },
        },
      });
      const output = Array.isArray(result) ? result[0] : result;
      const code = output.output.find((item) => item.type === "chunk")?.code;
      assert.ok(code);
      return code;
    })());
  }
  const module = { exports: {} };
  runInNewContext(await compiled.get(entry), {
    module,
    exports: module.exports,
    console,
    Error,
    ...globals,
    require: (id) => {
      if (id in mocks) return mocks[id];
      if (id === "react/jsx-runtime") return jsxRuntime;
      if (id.endsWith(".scss")) return cssModule;
      throw new Error(`unmocked module import in floating accessibility test: ${id}`);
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

function hookRuntime() {
  const slots = [];
  let index = 0;
  let pending = [];
  let cleanups = [];
  const next = (initial) => {
    const current = index++;
    if (!(current in slots)) slots[current] = initial;
    return current;
  };
  return {
    hooks: {
      useRef(initial) {
        return slots[next({ current: initial })];
      },
      useId() {
        return slots[next(`id-${index}`)];
      },
      useState(initial) {
        const slot = next(typeof initial === "function" ? initial() : initial);
        return [slots[slot], (value) => {
          slots[slot] = typeof value === "function" ? value(slots[slot]) : value;
        }];
      },
      useEffect(setup) { pending.push(setup); },
      useLayoutEffect(setup) { pending.push(setup); },
    },
    begin() { index = 0; },
    flush() {
      for (const cleanup of cleanups) cleanup();
      cleanups = [];
      const effects = pending;
      pending = [];
      for (const setup of effects) {
        const cleanup = setup();
        if (typeof cleanup === "function") cleanups.push(cleanup);
      }
    },
  };
}

function actionMenuRuntime() {
  const runtime = hookRuntime();
  const listeners = new Map();
  const document = {
    body: {},
    activeElement: null,
    addEventListener(type, listener) { listeners.set(type, listener); },
    removeEventListener(type, listener) {
      if (listeners.get(type) === listener) listeners.delete(type);
    },
  };
  return { runtime, listeners, document };
}

function fakeElement(document) {
  return {
    items: [],
    focusCount: 0,
    focus() {
      this.focusCount++;
      document.activeElement = this;
    },
    contains(target) { return target === this; },
    querySelectorAll() { return this.items; },
  };
}

const floatingMocks = {
  autoUpdate: () => () => {},
  computePosition: async () => ({ x: 0, y: 0 }),
  flip: () => ({}),
  offset: () => ({}),
  shift: () => ({}),
};

test("ActionMenu focuses enabled actions, navigates by keyboard, and restores trigger focus", async () => {
  const { runtime, listeners, document } = actionMenuRuntime();
  const { ActionMenu } = await load("../src/shared/ui/ActionMenu.tsx", {
    react: runtime.hooks,
    "react-dom": { createPortal: (node) => node },
    "@floating-ui/dom": floatingMocks,
    "./Button": { Button: "Button" },
    "./Icon": { Icon: "Icon" },
    "./icons": { chevronDownIcon: {} },
  }, { document });
  const trigger = fakeElement(document);
  const menu = fakeElement(document);
  const first = fakeElement(document);
  const second = fakeElement(document);
  menu.items = [first, second];
  let selected = 0;
  const items = [
    { id: "disabled", label: "Disabled", disabled: true, onSelect: () => {} },
    { id: "first", label: "First", onSelect: () => { selected++; } },
    { id: "note", label: "Version", type: "text" },
    { id: "second", label: "Second", onSelect: () => {} },
  ];
  const render = () => {
    runtime.begin();
    const tree = ActionMenu({ label: "More", items });
    const triggerNode = find(tree, (node) => node.type === "Button");
    triggerNode.props.ref.current = trigger;
    const menuNode = find(tree, (node) => node.props.role === "menu");
    if (menuNode) menuNode.props.ref.current = menu;
    runtime.flush();
    return { tree, triggerNode, menuNode };
  };

  let current = render();
  current.triggerNode.props.onKeyDown({ key: "ArrowDown", preventDefault() {} });
  current = render();
  assert.equal(document.activeElement, first, "opening skips disabled and text entries");
  assert.ok(findAll(current.menuNode, (node) => node.props.role === "menuitem").every((node) => node.props.tabIndex === -1));

  current.menuNode.props.onKeyDown({ key: "ArrowDown", preventDefault() {} });
  assert.equal(document.activeElement, second);
  current.menuNode.props.onKeyDown({ key: "ArrowDown", preventDefault() {} });
  assert.equal(document.activeElement, first, "navigation wraps");
  current.menuNode.props.onKeyDown({ key: "End", preventDefault() {} });
  assert.equal(document.activeElement, second);
  current.menuNode.props.onKeyDown({ key: "Home", preventDefault() {} });
  assert.equal(document.activeElement, first);

  current.menuNode.props.onKeyDown({ key: "Escape", preventDefault() {} });
  current = render();
  assert.equal(current.menuNode, undefined);
  assert.equal(document.activeElement, trigger, "Escape returns focus to the trigger");
  assert.equal(listeners.has("pointerdown"), false, "outside listener is cleaned up");

  current.triggerNode.props.onClick();
  current = render();
  const outside = fakeElement(document);
  listeners.get("pointerdown")({ target: outside });
  current = render();
  assert.equal(current.menuNode, undefined);
  assert.equal(document.activeElement, trigger, "outside pointer interaction returns focus to the trigger");

  current.triggerNode.props.onClick();
  current = render();
  findAll(current.menuNode, (node) => node.props.role === "menuitem")[0].props.onClick();
  assert.equal(selected, 0, "the disabled action cannot be selected through the enabled-item focus contract");
  findAll(current.menuNode, (node) => node.props.role === "menuitem")[1].props.onClick();
  assert.equal(selected, 1);
  assert.equal(document.activeElement, trigger);
});

test("FormField hint is a named keyboard-focusable button", async () => {
  const { FormField } = await load("../src/shared/ui/FormControls.tsx", {
    react: { useState: (initial) => [initial, () => {}] },
    "./Icon": { Icon: "Icon" },
    "./TooltipTrigger": { TooltipTrigger: "TooltipTrigger" },
    "./icons": { eyeIcon: {}, eyeOffIcon: {}, informationOutlineIcon: {} },
  }, {
    t: (source, params = {}) => source.replace(/\{(\w+)\}/g, (_match, key) => params[key]),
  });
  const tree = FormField({ label: "服务器地址", hint: "帮助", children: null });
  const hint = find(tree, (node) => node.type === "button" && node.props.className === "hint");
  assert.ok(hint);
  assert.equal(hint.props.type, "button");
  assert.equal(hint.props["aria-label"], "查看服务器地址的说明");
  assert.notEqual(hint.props.tabIndex, -1);
});
