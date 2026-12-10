import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

const entry = fileURLToPath(new URL("../src/features/plugins/PluginResourcePanels.tsx", import.meta.url));
let compiled: Promise<string> | undefined;
async function code() {
  compiled ??= (async () => {
    const result = await build({ configFile: false, logLevel: "silent", build: {
      write: false, minify: false, lib: { entry, formats: ["cjs"], fileName: "plugin-oauth" },
      rollupOptions: { external: (id) => id !== entry },
    } });
    const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
    const chunk = output.output.find((item) => item.type === "chunk")?.code;
    assert.ok(chunk);
    return chunk;
  })();
  return compiled;
}

type Node = { type: any; props: Record<string, any> };
function find(value: any, predicate: (node: Node) => boolean): Node | undefined {
  if (!value || typeof value !== "object") return;
  if (value.type === "Card") return find(value.props.children, predicate);
  if (value.type && value.props && predicate(value)) return value;
  if (typeof value.type === "function") return find(value.type(value.props), predicate);
  for (const child of Object.values(value)) {
    const found = find(child, predicate);
    if (found) return found;
  }
}

test("browser OAuth without authorizationHosts starts in the external browser", async () => {
  const slots: any[] = [];
  let cursor = 0;
  const opened: string[] = [];
  const begun: any[] = [];
  const external = { async navigate(url: string) { opened.push(url); }, close() {} };
  const messages = JSON.parse(readFileSync(new URL("../src/i18n/locales/zh-CN.json", import.meta.url), "utf8"));
  const api = {
    reserveExternalUrl: () => external,
    reserveOAuthUrl: () => { throw new Error("must not create an embedded OAuth window"); },
    pluginOAuthBegin: async (...args: any[]) => {
      begun.push(args);
      return { sessionId: "session-1", userCode: null, verificationUrl: "https://www.trae.cn/authorization", verificationUrlComplete: null, expiresAtMs: 1, pollIntervalMs: 1000 };
    },
    copyCursorText: async () => {},
  };
  const module = { exports: {} as any };
  runInNewContext(await code(), {
    module,
    exports: module.exports,
    Error,
    console,
    t(source: string, params: Record<string, unknown> = {}) {
      const id = createHash("sha256").update(source).digest("hex").slice(0, 16);
      assert.ok(messages[id], `missing translation: ${source}`);
      return messages[id].replace(/\{(\w+)\}/g, (_: string, key: string) => String(params[key]));
    },
    require(id: string) {
      if (id === "react") return {
        useState(initial: any) {
          const index = cursor++;
          if (!(index in slots)) slots[index] = typeof initial === "function" ? initial() : initial;
          return [slots[index], (value: any) => { slots[index] = typeof value === "function" ? value(slots[index]) : value; }];
        },
        useRef(initial: any) {
          const index = cursor++;
          if (!(index in slots)) slots[index] = { current: initial };
          return slots[index];
        },
        useEffect() { cursor++; },
        useMemo(factory: () => any) { cursor++; return factory(); },
      };
      if (id === "react/jsx-runtime") return {
        jsx: (type: any, props: any) => ({ type, props }),
        jsxs: (type: any, props: any) => ({ type, props }),
        Fragment: "Fragment",
      };
      if (id === "../../shared/api") return { api, pluginText: (value: any) => typeof value === "string" ? value : value["zh-CN"] };
      if (id === "../../i18n/store") return { useI18n: () => ({ locale: "zh-CN" }) };
      if (id === "../../shared/store/appStore") return { appStore: { refreshPlugins: async () => {} } };
      if (id === "../../shared/ui/Button") return { Button: "Button" };
      if (id === "../../shared/ui/Badge") return { Badge: "Badge", StateBadge: "StateBadge" };
      if (id === "../../shared/ui/EmptyState") return { EmptyState: "EmptyState" };
      if (id === "../../shared/ui/Card") return { Card: "Card" };
      if (id === "../../shared/ui/ConfirmDialog") return { ConfirmDialog: "ConfirmDialog" };
      if (id === "../../shared/ui/FormControls") return { FormField: "FormField", TextInput: "TextInput" };
      if (id === "../../shared/ui/Icon") return { Icon: "Icon" };
      if (id === "../../shared/ui/icons") return { refreshIcon: "refresh", trashIcon: "trash" };
      if (id === "../../shared/ui/Modal") return { Modal: "Modal" };
      if (id === "../../shared/ui/Switch") return { Switch: "Switch" };
      if (id === "../../shared/ui/TooltipTrigger") return { TooltipTrigger: "TooltipTrigger" };
      if (id === "../../shared/virtual/ScrollableContent") return { ScrollableContent: "ScrollableContent" };
      if (id === "../../shared/utils/numberFormat") return { formatInteger: String };
      if (id.endsWith(".scss")) return new Proxy({}, { get: (_target, key) => String(key) });
      throw new Error(`unmocked module import: ${id}`);
    },
  });
  const plugin = {
    id: "dev.cursorbyok.examples.trae-auth",
    resources: [{
      type: "trae-account",
      add: [{ type: "oauth2.browser", id: "trae-cn-browser", displayName: "Trae CN", description: null }],
    }],
  };
  const tree = module.exports.PluginAddPanel({ plugin, onConfigured() {} });
  const button = find(tree, (node) => node.type === "Button" && node.props.children === "开始登录");
  assert.ok(button);
  await button.props.onClick();
  // The click handler starts the async flow without returning it; drain the
  // mocked API promise before asserting the navigation.
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.deepEqual(opened, ["https://www.trae.cn/authorization"]);
  assert.deepEqual(begun, [["dev.cursorbyok.examples.trae-auth", "trae-account", "trae-cn-browser"]]);
});
