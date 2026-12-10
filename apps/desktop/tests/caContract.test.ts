import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import type { CaState, CursorHarnessStatus } from "../src/shared/api.ts";

// Compile the actual presentation modules. Hook scheduling and child controls
// are mocked; this tests rendered actions/callbacks, not browser layout or DOM.
type Node = { type: string; props: Record<string, any> };
const compiled = new Map<string, Promise<string>>();
async function load(name: string, snapshot: { cursorHarness: CursorHarnessStatus }, hooks: Record<string, any>, api: Record<string, any>, locale: string) {
  const entry = fileURLToPath(new URL(`../src/features/models/${name}.tsx`, import.meta.url));
  if (!compiled.has(entry)) compiled.set(entry, (async () => {
    const result = await build({
      configFile: false, logLevel: "silent",
      build: {
        write: false, minify: false,
        lib: { entry, formats: ["cjs"], fileName: "ca-contract" },
        rollupOptions: { external: (id) => id !== entry },
      },
    });
    const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
    const code = output.output.find((item) => item.type === "chunk")?.code;
    assert.ok(code);
    return code;
  })());
  const translations = JSON.parse(readFileSync(new URL(`../src/i18n/locales/${locale}.json`, import.meta.url), "utf8"));
  const module = { exports: {} as any };
  runInNewContext(await compiled.get(entry)!, {
    module, exports: module.exports, Error,
    t: (source: string) => {
      const id = createHash("sha256").update(source).digest("hex").slice(0, 16);
      assert.ok(translations[id], `missing ${locale} translation: ${source}`);
      return translations[id];
    },
    require: (id: string) => {
      if (id === "react") return hooks;
      if (id === "react/jsx-runtime") return {
        jsx: (type: string, props: Record<string, any>) => ({ type, props }),
        jsxs: (type: string, props: Record<string, any>) => ({ type, props }),
      };
      if (id === "../../shared/store/appStore") return { useAppStore: () => snapshot, appStore: { refresh: async () => {} } };
      if (id === "../../shared/api") return { api };
      // Reviewable leaf stubs: assertions inspect these nodes' props, not their
      // rendered internals.
      if (id === "./CursorRecovery") return { CursorRecovery: "CursorRecovery" };
      if (id === "../../shared/ui/Button") return { Button: "Button" };
      if (id === "../../shared/ui/ConfirmDialog") return { ConfirmDialog: "ConfirmDialog" };
      if (id === "../../shared/ui/EmptyState") return { EmptyState: "EmptyState" };
      if (id.endsWith(".scss")) return new Proxy({}, { get: (_target, key) => String(key) });
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return module.exports;
}

function nodes(tree: any): Node[] {
  if (!tree || typeof tree !== "object") return [];
  return [...(tree.props ? [tree as Node] : []), ...Object.values(tree).flatMap(nodes)];
}
/** Every shape that can act as a clickable control, not just one component. */
function interactive(tree: any): Node[] {
  return nodes(tree).filter((node) =>
    node.type === "Button" || node.type === "button" || node.type === "IconButton"
    || node.props?.role === "button");
}
function state(ca: CaState): CursorHarnessStatus {
  return {
    platform: "test", ca, ca_error: ca === "error" ? "read CA file /fixture/ca.key: permission denied" : null,
    backup_error: null,
    managed_residue: false, settings_error: null, integration: ca === "error" || ca === "invalid" ? "degraded" : "disabled",
    settings_applied: false, proxy_url: null, ca_install_command: null,
  };
}

for (const locale of ["zh-CN", "en-US"]) {
  test(`CA ${locale}: read error preserves manual-repair guidance without reset or rebuild`, async () => {
    const snapshot = { cursorHarness: { ...state("error"), backup_error: "backup is damaged; manual repair required", settings_error: "settings are unreadable", managed_residue: true } };
    const { CursorRecovery } = await load("CursorRecovery", snapshot, { useState: (initial: any) => [initial, () => {}] }, {}, locale);
    const tree = CursorRecovery();
    assert.equal(interactive(tree).length, 0, "manual repair offers no reset or rebuild control");
    const alerts = nodes(tree).filter((node) => node.props.role === "alert").map((node) => node.props.children);
    assert.ok(alerts.includes(snapshot.cursorHarness.ca_error));
    assert.ok(alerts.includes(snapshot.cursorHarness.backup_error));
    assert.ok(alerts.includes(snapshot.cursorHarness.settings_error));
  });

  test(`CA ${locale}: error gate retries observation even while waiting for installation`, async () => {
    const snapshot = { cursorHarness: state("error") };
    const hooks = { createContext: () => ({}), useContext: () => snapshot.cursorHarness.ca === "ready" };
    const { CursorCaGate } = await load("CursorGates", snapshot, hooks, {}, locale);
    let refreshed = 0;
    let initialized = 0;
    const children = { type: "available-content", props: {} };
    const props = { busy: false, waitingForRefresh: true, onInitialize: () => initialized++, onRefresh: () => refreshed++, children };
    const tree = CursorCaGate(props);
    const button = nodes(tree).find((node) => node.type === "button")!;
    button.props.onClick();
    assert.equal(refreshed, 1);
    assert.equal(initialized, 0);
    assert.equal(nodes(CursorCaGate({ ...props, busy: true })).find((node) => node.type === "button")!.props.disabled, true);
    snapshot.cursorHarness = state("invalid");
    assert.equal(CursorCaGate(props), null, "only invalid delegates to confirmed recovery");
    snapshot.cursorHarness = state("missing");
    nodes(CursorCaGate({ ...props, waitingForRefresh: false })).find((node) => node.type === "button")!.props.onClick();
    assert.equal(initialized, 1);
    snapshot.cursorHarness = state("untrusted");
    assert.ok(nodes(CursorCaGate({ ...props, waitingForRefresh: false })).length > 0);
    snapshot.cursorHarness = state("ready");
    assert.equal(CursorCaGate(props), children, "a successful retry restores available content");
  });
}

test("CA: only invalid offers rebuilding, with explicit confirmation and proxy guard", async () => {
  const snapshot = { cursorHarness: state("invalid") };
  let slots: any[] = [];
  let cursor = 0;
  let rebuilds = 0;
  const hooks = { useState(initial: any) {
    const i = cursor++;
    if (!(i in slots)) slots[i] = initial;
    return [slots[i], (value: any) => { slots[i] = value; }];
  } };
  const { CursorRecovery } = await load("CursorRecovery", snapshot, hooks, { rebuildCursorCa: async () => { rebuilds++; } }, "zh-CN");
  const render = () => { cursor = 0; return CursorRecovery(); };
  let tree = render();
  const button = nodes(tree).find((node) => node.type === "Button")!;
  assert.equal(button.props.disabled, false);
  button.props.onClick();
  tree = render();
  const dialog = nodes(tree).find((node) => node.type === "ConfirmDialog")!;
  assert.equal(dialog.props.open, true);
  assert.equal(rebuilds, 0);
  dialog.props.onCancel();
  assert.equal(nodes(render()).find((node) => node.type === "ConfirmDialog")!.props.open, false);
  assert.equal(rebuilds, 0);
  nodes(render()).find((node) => node.type === "Button")!.props.onClick();
  nodes(render()).find((node) => node.type === "ConfirmDialog")!.props.onConfirm();
  // Drain the VM-context async callbacks and the mocked API promise: a
  // macrotask boundary runs after the microtask queue is empty.
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(rebuilds, 1, "only confirming invokes the rebuild API");
  assert.equal(nodes(render()).find((node) => node.type === "ConfirmDialog")!.props.open, false);
  snapshot.cursorHarness.proxy_url = "http://fixture:1";
  assert.equal(nodes(render()).find((node) => node.type === "Button")!.props.disabled, true);
  for (const ca of ["missing", "untrusted", "ready", "error"] as const) {
    slots = [];
    snapshot.cursorHarness = state(ca);
    assert.equal(interactive(render()).length, 0, `${ca} cannot offer rebuilding`);
  }
});
