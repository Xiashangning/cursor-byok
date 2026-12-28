// Real Modal + PluginSettingsPanel browser coverage: model lists that exceed the
// modal's max-height scroll inside ScrollArea, short modals stay compact, and
// fullHeight modals keep their bounded scroll viewport.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { build, transformWithOxc } from "vite";

const modalPath = fileURLToPath(new URL("../src/shared/ui/Modal.tsx", import.meta.url));
const panelsPath = fileURLToPath(new URL("../src/features/plugins/PluginResourcePanels.tsx", import.meta.url));

const apiModule = `
const disabledModels = new Set();
export const getDisabledPluginModelIds = () => new Set(disabledModels);
export const getDisabledPluginAccountIds = () => new Set();
export const setPluginAccountEnabled = async () => {};
export const setMultiplePluginModelsEnabled = async (ids, enabled) => {
  for (const id of ids) {
    if (enabled) disabledModels.delete(id);
    else disabledModels.add(id);
  }
  window.dispatchEvent(new Event("cursor_plugin_models_changed"));
};
export const pluginText = (value, locale) => typeof value === "string" ? value : (value?.[locale] ?? value?.["en-US"] ?? "");
export const api = {
  refreshPluginResource: async () => ({}),
  syncPluginModels: async () => ({}),
  pluginResourceAction: async () => ({ title: "", description: null, cards: [] }),
};
`;

const entry = `
import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Modal } from ${JSON.stringify(modalPath)};
import { PluginSettingsPanel } from ${JSON.stringify(panelsPath)};
import { TooltipProvider } from ${JSON.stringify(fileURLToPath(new URL("../src/shared/ui/Tooltip.tsx", import.meta.url)))};

const models = Array.from({ length: 60 }, (_, index) => ({
  id: 'kimi/model-' + index,
  pluginId: 'test.kimi',
  pluginName: 'Kimi',
  providerId: 'kimi',
  modelId: 'model-' + index,
  displayName: 'Kimi Model ' + index,
  description: null,
  quotaSummary: null,
  modelNote: null,
  icon: '',
  providerType: 'kimi',
  maxOutputTokens: null,
  defaultEffort: null,
  defaultContext: null,
  effortOptions: [],
  contextOptions: [],
  images: false,
  enabled: true,
  fastModelId: null,
  customHeadersEnabled: false,
  customHeaders: {},
  defaultHeaders: {},
  extraParamsEnabled: false,
  extraParams: {},
}));

const plugin = {
  id: 'test.kimi',
  name: 'Kimi',
  version: '0.1.5',
  author: null,
  icon: '',
  providers: [{
    id: 'kimi',
    pluginId: 'test.kimi',
    displayName: 'Kimi',
    description: null,
    providerType: 'kimi',
    resourceType: 'kimi-account',
    hasModels: true,
    configured: true,
    models,
  }],
  resources: [{
    type: 'kimi-account',
    displayName: { 'zh-CN': 'Kimi 账号', 'en-US': 'Kimi accounts' },
    add: [],
    import: null,
    canRefresh: true,
    canRemove: true,
    actions: [],
    resources: [{
      id: 'account-1',
      displayName: 'person@kimi.com',
      tier: 'ALLEGRETTO',
      state: { status: 'ready' },
      metrics: [{
        id: 'monthly',
        label: { 'zh-CN': '月额度', 'en-US': 'Monthly quota' },
        unit: 'percent',
        value: 98,
        resetAtMs: Date.now() + 86400000,
      }],
    }],
  }],
};

function App() {
  const [open, setOpen] = useState(true);
  const [shortOpen, setShortOpen] = useState(false);
  const [fullOpen, setFullOpen] = useState(false);
  return <div>
    <button onClick={() => setOpen(true)}>打开账号管理</button>
    <button onClick={() => setShortOpen(true)}>打开短弹窗</button>
    <button onClick={() => setFullOpen(true)}>打开全高弹窗</button>
    <Modal
      open={open}
      title="Kimi 账号管理"
      onClose={() => setOpen(false)}
      onSubmit={() => setOpen(false)}
      submitLabel="确定"
    >
      <PluginSettingsPanel plugin={plugin} />
    </Modal>
    {shortOpen && <Modal open title="短弹窗" onClose={() => setShortOpen(false)} onSubmit={() => setShortOpen(false)} submitLabel="确定">
      <p>只有一行内容</p>
    </Modal>}
    {fullOpen && <Modal open fullHeight title="全高弹窗" onClose={() => setFullOpen(false)} onSubmit={() => setFullOpen(false)} submitLabel="确定">
      <div>${Array.from({ length: 80 }, (_, i) => `<p>Full row ${i}</p>`).join('')}</div>
    </Modal>}
  </div>;
}
createRoot(document.getElementById('app')).render(<TooltipProvider><App /></TooltipProvider>);
`;

const mocks = {
  "../../shared/api": apiModule,
  "../../i18n/store": `export const useI18n = () => ({ locale: "zh-CN" });`,
  "../../shared/store/appStore": `export const appStore = { refreshPlugins: async () => {} };`,
};

async function buildBundle() {
  const entryId = "\0plugin-models-scroll:entry";
  const result = await build({
    configFile: false,
    logLevel: "silent",
    define: { "process.env.NODE_ENV": '"production"' },
    plugins: [{
      name: "plugin-models-scroll",
      enforce: "pre",
      resolveId(source, importer) {
        if (source === entryId || source === "plugin-models-scroll:entry") return entryId;
        if (importer?.includes("PluginResourcePanels.tsx")) {
          for (const [suffix, code] of Object.entries(mocks)) {
            if (source.endsWith(suffix)) return `\0mock:${suffix}`;
          }
        }
        return null;
      },
      load(id) {
        if (id === entryId) return { code: entry, map: null };
        if (id.startsWith("\0mock:")) return mocks[id.slice("\0mock:".length)];
        return null;
      },
      transform(code, id) {
        if (id === entryId) {
          return transformWithOxc(code, "entry.jsx", { lang: "jsx", jsx: { runtime: "automatic" } });
        }
      },
    }],
    build: { write: false, minify: false, rollupOptions: { input: entryId, output: { format: "iife" } } },
  });
  return result.output.find((item) => item.type === "chunk").code;
}

async function startHarness(bundle) {
  const server = createServer((request, response) => {
    if (request.url === "/bundle.js") {
      response.setHeader("Content-Type", "text/javascript");
      response.end(bundle);
    } else {
      response.setHeader("Content-Type", "text/html; charset=utf-8");
      response.end(`<!doctype html><style>
        :root { --window-header-height: 40px; }
        html, body { margin: 0; background: #1e1e1e; color: #eee; }
      </style><div id="app"></div><script>
        globalThis.t = (text, vars) => vars ? String(text).replace(/\\{(\\w+)\\}/g, (_, key) => vars[key] ?? "") : String(text);
      </script><script src="/bundle.js"></script>`);
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  return {
    url: `http://127.0.0.1:${server.address().port}/`,
    close: () => new Promise((resolve) => { server.close(resolve); server.closeAllConnections(); }),
  };
}

test("插件查看模型的可用模型列表在弹窗内滚动到底部并可勾选", { timeout: 60_000 }, async (t) => {
  const harness = await startHarness(await buildBundle());
  let browser;
  t.after(async () => {
    try { await browser?.close(); } finally { await harness.close(); }
  });
  browser = await chromium.launch({ channel: "chrome", headless: true });
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(5000);
  page.on("pageerror", (error) => t.diagnostic(String(error.stack ?? error)));
  await page.goto(harness.url);

  const dialog = page.getByRole("dialog", { name: "Kimi 账号管理" });
  await dialog.getByRole("button", { name: "查看模型" }).click();
  const lastModel = dialog.getByRole("checkbox", { name: "Kimi Model 59" });
  assert.equal(await lastModel.count(), 1, "model list renders the last model row");

  const scrollState = () => page.evaluate(() => {
    const dialogEl = document.querySelector('[role="dialog"]');
    const lastInput = [...dialogEl.querySelectorAll('input[type="checkbox"]')].at(-1);
    // Find the innermost scroll container that actually bounds this model list.
    let viewport = lastInput.parentElement;
    while (viewport && viewport !== dialogEl) {
      if (viewport.scrollHeight > viewport.clientHeight + 1 && getComputedStyle(viewport).overflowY !== "visible") break;
      viewport = viewport.parentElement;
    }
    const d = dialogEl.getBoundingClientRect();
    const v = viewport.getBoundingClientRect();
    const l = lastInput.closest("label").getBoundingClientRect();
    return {
      found: Boolean(viewport && viewport !== dialogEl),
      clientHeight: viewport?.clientHeight ?? 0,
      scrollHeight: viewport?.scrollHeight ?? 0,
      scrollTop: viewport?.scrollTop ?? 0,
      lastVisible: l.bottom <= v.bottom + 1 && l.bottom <= d.bottom + 1 && l.top >= v.top - 1,
      dialogHeight: d.height,
      windowHeight: window.innerHeight,
    };
  });

  const initial = await scrollState();
  assert.ok(initial.found, "model list has a dedicated scroll viewport below the dialog");
  assert.ok(initial.clientHeight < initial.scrollHeight, `viewport must be bounded by modal height, saw ${JSON.stringify(initial)}`);
  assert.equal(initial.lastVisible, false, "last model starts below the fold");

  // Wheel over the list moves its bounded scroll viewport.
  const dialogBox = await dialog.boundingBox();
  await page.mouse.move(dialogBox.x + dialogBox.width / 2, dialogBox.y + dialogBox.height * 0.7);
  for (let i = 0; i < 12; i++) {
    await page.mouse.wheel(0, 400);
    await page.waitForTimeout(20);
  }
  const scrolled = await scrollState();
  assert.ok(scrolled.scrollTop > 0, `mouse wheel must scroll the model viewport, saw ${JSON.stringify(scrolled)}`);
  assert.equal(scrolled.lastVisible, true, `last model must be reachable inside the modal, saw ${JSON.stringify(scrolled)}`);

  await lastModel.click();
  assert.equal(await lastModel.isChecked(), false, "scrolled-to last model can be toggled");
  await dialog.locator("span", { hasText: /^59\/60$/ }).waitFor();

  // Filtering also reaches models near the end of the catalog.
  await dialog.getByPlaceholder("搜索模型…").fill("model-55");
  await dialog.getByRole("checkbox", { name: "Kimi Model 55" }).waitFor();
  assert.equal(await dialog.locator('input[type="checkbox"]').count(), 1);

  // Short modals stay compact.
  await page.keyboard.press("Escape");
  await dialog.waitFor({ state: "detached" });
  await page.getByRole("button", { name: "打开短弹窗" }).click();
  const shortDialog = page.getByRole("dialog", { name: "短弹窗" });
  await shortDialog.waitFor();
  const shortBox = await shortDialog.boundingBox();
  assert.ok(shortBox.height < 200, `short modal stays compact, got height ${shortBox.height}`);
  await page.keyboard.press("Escape");
  await shortDialog.waitFor({ state: "detached" });

  // fullHeight modals keep their bounded scrolling viewport too.
  await page.getByRole("button", { name: "打开全高弹窗" }).click();
  const fullDialog = page.getByRole("dialog", { name: "全高弹窗" });
  await fullDialog.waitFor();
  const fullScrollable = await page.evaluate(() => {
    const d = document.querySelector('[role="dialog"]');
    return [...d.querySelectorAll("div")].some((el) => el.scrollHeight > el.clientHeight + 1 && getComputedStyle(el).overflowY === "auto");
  });
  assert.equal(fullScrollable, true, "fullHeight modal body still scrolls");
});
