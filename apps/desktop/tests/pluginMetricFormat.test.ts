import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

import { formatInteger } from "../src/shared/utils/numberFormat.ts";

// A metric badge uses the plugin's localized label: `metric.id` is opaque, so
// "claude"/"gemini" must not pick a label family or color.

type Node = { type: any; props: Record<string, any> };
const accountWrites: Array<[string, boolean]> = [];

const compiled = new Map<string, Promise<string>>();
async function compileEntry(relative: string, fileName: string): Promise<string> {
  const entry = fileURLToPath(new URL(relative, import.meta.url));
  if (!compiled.has(entry)) {
    compiled.set(entry, (async () => {
      const result = await build({
        configFile: false,
        logLevel: "silent",
        build: {
          write: false,
          minify: false,
          lib: { entry, formats: ["cjs"], fileName },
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

async function compilePanels(): Promise<string> {
  return compileEntry("../src/features/plugins/PluginResourcePanels.tsx", "plugin-metrics");
}

/** Compiles the real `pluginText` so this suite is not testing a copy. */
async function realPluginText(): Promise<(value: any, locale: string) => string> {
  const module = { exports: {} as any };
  runInNewContext(await compileEntry("../src/shared/api.ts", "shared-api"), {
    module,
    exports: module.exports,
    Error,
    console,
    window: { location: { protocol: "http:", hostname: "127.0.0.1" } },
    require: (id: string) => {
      if (id === "@tauri-apps/api/core") return { invoke: async () => null };
      if (id === "./native/externalUrl") {
        return { openExternalUrl: async () => {}, reserveExternalUrl: () => ({}) };
      }
      if (id === "./store/appStore") return { appStore: { setAccessTokenRequired() {} } };
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports.pluginText;
}

async function load(locale: "zh-CN" | "en-US", react: Record<string, any>) {
  const messages = JSON.parse(
    readFileSync(new URL(`../src/i18n/locales/${locale}.json`, import.meta.url), "utf8"),
  ) as Record<string, string>;
  const pluginText = await realPluginText();
  const module = { exports: {} as any };
  runInNewContext(await compilePanels(), {
    module,
    exports: module.exports,
    Error,
    console,
    window: new EventTarget(),
    Date,
    t: (source: string, params: Record<string, unknown> = {}) => {
      const id = createHash("sha256").update(source).digest("hex").slice(0, 16);
      assert.ok(messages[id], `missing ${locale} translation: ${source}`);
      return messages[id].replace(/\{(\w+)\}/g, (_match, key: string) => String(params[key]));
    },
    require: (id: string) => {
      if (id === "react") return react;
      if (id === "react/jsx-runtime") {
        return {
          jsx: (type: any, props: Record<string, any>) => ({ type, props }),
          jsxs: (type: any, props: Record<string, any>) => ({ type, props }),
          Fragment: "Fragment",
        };
      }
      if (id === "../../shared/api") {
        return {
          pluginText,
          getDisabledPluginAccountIds: () => new Set<string>(),
          getDisabledPluginModelIds: () => new Set<string>(),
          setPluginAccountEnabled: async (id: string, enabled: boolean) => { accountWrites.push([id, enabled]); },
          api: {},
        };
      }
      if (id === "../../shared/store/appStore") {
        return { appStore: { refreshPlugins: async () => {} } };
      }
      if (id === "../../shared/utils/numberFormat") return { formatInteger };
      if (id === "../../i18n/store") return { useI18n: () => ({ locale }) };
      // Reviewable leaf stubs: assertions read the rendered spans produced by
      // this module, never these children's internals.
      const leaves: Record<string, Record<string, any>> = {
        "../../shared/ui/Badge": { Badge: "Badge", StateBadge: "StateBadge" },
        "../../shared/ui/Button": { Button: "Button" },
        "../../shared/ui/EmptyState": { EmptyState: "EmptyState" },
        "../../shared/ui/Card": { Card: "Card" },
        "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
        "../../shared/ui/FormControls": { FormField: "FormField", TextInput: "TextInput" },
        "../../shared/ui/Icon": { Icon: "Icon" },
        "../../shared/ui/icons": { refreshIcon: "refreshIcon", trashIcon: "trashIcon" },
        "../../shared/ui/Modal": { Modal: "Modal" },
        "../../shared/ui/Switch": { Switch: "Switch" },
        "../../shared/ui/TooltipTrigger": { TooltipTrigger: "TooltipTrigger" },
        "../../shared/virtual/ScrollableContent": { ScrollableContent: "ScrollableContent" },
      };
      if (id in leaves) return leaves[id];
      if (id.endsWith(".scss")) return new Proxy({}, { get: (_target, key) => String(key) });
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

// A minimal renderer: module functions in the tree are invoked with their own
// hook slots keyed by tree position, so the whole account-resource subtree runs.
function renderer() {
  const slotsByInstance = new Map<string, any[]>();
  let instance = "";
  let cursor = 0;
  let dirty = false;
  let pending: (() => void)[] = [];
  const slots = () => {
    let list = slotsByInstance.get(instance);
    if (!list) {
      list = [];
      slotsByInstance.set(instance, list);
    }
    return list;
  };
  const react = {
    useState(initial: any) {
      const list = slots();
      const index = cursor++;
      if (!(index in list)) list[index] = typeof initial === "function" ? initial() : initial;
      return [list[index], (next: any) => {
        list[index] = typeof next === "function" ? next(list[index]) : next;
        dirty = true;
      }];
    },
    useRef(initial: any) {
      const list = slots();
      const index = cursor++;
      if (!(index in list)) list[index] = { current: initial };
      return list[index];
    },
    useMemo(fn: () => any, deps: any[]) {
      const list = slots();
      const index = cursor++;
      const previous = list[index];
      if (previous && deps.every((dep, i) => Object.is(dep, previous.deps[i]))) return previous.value;
      const value = fn();
      list[index] = { deps, value };
      return value;
    },
    useCallback(fn: () => any, deps: any[]) {
      return react.useMemo(() => fn, deps);
    },
    useEffect(fn: () => void | (() => void), deps: any[]) {
      const list = slots();
      const index = cursor++;
      const previous = list[index];
      if (previous?.deps && deps.every((dep, i) => Object.is(dep, previous.deps[i]))) return;
      list[index] = { deps, cleanup: undefined };
      pending.push(() => {
        previous?.cleanup?.();
        list[index].cleanup = fn();
      });
    },
  };
  const expand = (node: any, path: string): any => {
    if (node === null || node === undefined) return node;
    if (Array.isArray(node)) return node.map((child, index) => expand(child, `${path}/${index}`));
    if (typeof node !== "object") return node;
    const props = node.props ?? {};
    const children = expand(props.children, `${path}/children`);
    const element = { type: node.type, props: { ...props, children } };
    if (typeof node.type !== "function") return element;
    const savedInstance = instance;
    const savedCursor = cursor;
    instance = `${path}:${node.type.name || "anonymous"}`;
    cursor = 0;
    const rendered = node.type({ ...props, children });
    instance = savedInstance;
    cursor = savedCursor;
    return expand(rendered, `${path}/rendered`);
  };
  let tree: any;
  let root: { component: (props: any) => any; props: any } | null = null;
  const render = () => {
    for (let pass = 0; pass < 10; pass++) {
      dirty = false;
      cursor = 0;
      pending = [];
      tree = expand({ type: root!.component, props: root!.props }, "root");
      const effects = pending;
      effects.forEach((effect) => effect());
      if (!dirty) return tree;
    }
    throw new Error("PluginSettingsPanel did not settle after 10 render passes");
  };
  return {
    react,
    mount(component: (props: any) => any, props: any) {
      root = { component, props };
      return render();
    },
    render,
    async flush() {
      for (let i = 0; i < 12; i++) {
        await Promise.resolve();
        if (dirty) render();
      }
      return tree;
    },
    text() {
      return JSON.stringify(tree);
    },
  };
}

function nodes(tree: any): Node[] {
  const found: Node[] = [];
  const visit = (value: any) => {
    if (!value || typeof value !== "object") return;
    if (value.type && value.props) found.push(value as Node);
    for (const child of Object.values(value)) visit(child);
  };
  visit(tree);
  return found;
}

const metrics = [
  {
    id: "claude-weekly",
    label: { "zh-CN": "周额度", "en-US": "Weekly quota" },
    unit: "percent",
    value: 42,
    resetAtMs: 1_700_000_000_000,
  },
  {
    id: "gemini-5h",
    label: { "zh-CN": "5 小时窗口", "en-US": "5-hour window" },
    unit: "percent",
    value: 7,
  },
  {
    id: "claude-reset-credits",
    label: { "zh-CN": "重置卡", "en-US": "Reset credits" },
    unit: "count",
    value: 3,
    total: 5,
  },
];

const plugin = {
  id: "dev.example",
  name: "Example",
  version: "1.0.0",
  author: null,
  icon: "",
  providers: [],
  resources: [{
    type: "chatgpt-account",
    displayName: "Account",
    add: [],
    import: null,
    canRefresh: false,
    canRemove: true,
    actions: [],
    resources: [{
      id: "acct-1",
      state: { status: "ready" },
      displayName: "a@b.c",
      tier: "PRO",
      createdAtMs: 0,
      metrics,
    }],
  }],
};

async function renderMetrics(locale: "zh-CN" | "en-US") {
  const render = renderer();
  const module = await load(locale, render.react);
  render.mount(module.PluginSettingsPanel, { plugin });
  await render.flush();
  // Metric badges are the only titled Badge elements inside the ready account row.
  const badges = nodes(render.render()).filter(
    (node) => node.type === "Badge" && node.props.title !== undefined,
  );
  return { render, badges };
}

test("formatInteger renders rounded, grouped, and non-finite badge counts", () => {
  assert.equal(formatInteger(1_234), "1,234");
  assert.equal(formatInteger(1_234.6), "1,235");
  assert.equal(formatInteger(-1_234.4), "-1,234");
  assert.equal(formatInteger(Number.NaN), "0");
  assert.equal(formatInteger(Number.POSITIVE_INFINITY), "0");
  assert.equal(formatInteger(Number.NEGATIVE_INFINITY), "0");
});

test("account cards own clicks while group labels and nested controls do not toggle", async () => {
  accountWrites.length = 0;
  const render = renderer();
  const module = await load("zh-CN", render.react);
  render.mount(module.PluginSettingsPanel, { plugin });
  await render.flush();
  const tree = render.render();

  const card = nodes(tree).find((node) => node.type === "Card" && node.props.className?.includes("resourceRow"));
  assert.ok(card, "missing account card");
  card!.props.onClick({ target: { closest: () => null } });
  await render.flush();
  assert.deepEqual(accountWrites, [["acct-1", false]]);

  card!.props.onClick({ target: { closest: () => ({}) } });
  await render.flush();
  assert.equal(accountWrites.length, 1, "nested buttons and switches do not bubble into a second toggle");
});

for (const locale of ["zh-CN", "en-US"] as const) {
  test(`${locale}: adversarial metric ids keep the localized label and one neutral badge`, async () => {
    const { render, badges } = await renderMetrics(locale);
    const labels = metrics.map((metric) => metric.label[locale]);

    assert.equal(badges.length, metrics.length, "every metric still renders one badge");
    assert.deepEqual(
      badges.map((badge) => badge.props.children[0].props.children),
      labels,
      "prefix text is the plugin's localized label, never a guessed family initial",
    );
    assert.deepEqual(
      badges.map((badge) => badge.props.children[1].props.children),
      ["42%", "7%", "3/5"],
      "percent and count/total layout are unchanged",
    );
    for (const label of labels) {
      assert.ok(render.text().includes(label), `${label} is rendered`);
    }

    const tones = badges.map((badge) => badge.props.tone ?? "neutral");
    assert.equal(new Set(tones).size, 1, "no family tone split");
    assert.equal(tones[0], "neutral");
  });
}