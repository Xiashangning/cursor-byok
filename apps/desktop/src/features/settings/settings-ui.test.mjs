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

function renderComponent(element) {
  return typeof element.type === "function" ? element.type(element.props) : element;
}

test("settings is one scroll page with five ordered groups and no in-page navigation", async () => {
  const PageContent = (props) => ({ type: PageContent, props });
  const { SettingsPage } = await load("SettingsPage.tsx", {
    "../../shell/layout/PageContent": { PageContent },
    "../../shared/ui/Checkbox": { Checkbox: "Checkbox" },
    "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
    "./AppLifecycleSettingsCard": { AppLifecycleSettingsCard: "AppLifecycleSettingsCard" },
    "./CommitSettingsCard": { CommitSettingsCard: "CommitSettingsCard" },
    "./GeneralSettings": { GeneralSettings: "GeneralSettings" },
    "./NetworkSettings": { NetworkSettings: "NetworkSettings" },
    "./StorageSettingsCard": { StorageSettingsCard: "StorageSettingsCard" },
    "../../shared/store/appStore": {
      appStore: { updateDetailed: async () => {} },
      useAppStore: () => ({ detailed: false }),
    },
  });
  const tree = SettingsPage();
  const page = find(tree, (node) => node.type === PageContent);
  assert.ok(page, "the page renders through the shared VirtualPage content");
  assert.equal(page.props.title, "设置");
  assert.deepEqual(
    [...page.props.sections.map((section) => section.key)],
    ["general", "network", "models", "calls", "storage"],
    "the five groups keep their product order",
  );

  const groups = page.props.sections.map((section) => renderComponent(section.content));
  assert.deepEqual(
    [...groups.map((group) => group.props["aria-labelledby"])],
    ["settings-general", "settings-network", "settings-models", "settings-calls", "settings-storage"],
  );
  const titles = groups.map((group) => find(group, (node) => node.type === "h2").props.children);
  assert.deepEqual([...titles], ["通用", "网络", "模型功能", "调用记录", "存储管理"]);
  assert.equal(new Set(titles).size, titles.length, "group headings are unique");

  const cards = findAll(page.props.sections, (node) => node.type === "TitledCard");
  for (const card of cards) {
    assert.ok(!titles.includes(card.props.title), `card title repeats its group heading: ${card.props.title}`);
  }
  assert.equal(find(groups[3], (node) => node.type === "TitledCard").props.title, "详细模式");

  const rendered = JSON.stringify(page.props.sections);
  assert.ok(!rendered.includes("tablist"), "there is no tab strip");
  assert.ok(!rendered.includes('"Tabs"'), "there is no tab component");
  assert.ok(!rendered.includes("href"), "there is no in-page link navigation");
  assert.ok(!rendered.includes("section="), "there is no section query parameter");
  assert.ok(!rendered.includes("navigate"), "there is no page navigation control");
});

test("storage group exposes statistics, cache cleanup and the desktop-only full reset", async () => {
  const { StorageSettingsCard } = await load("StorageSettingsCard.tsx", {
    react: hooks,
    "../../shared/api": {
      api: {
        statisticsStorage: async () => ({ bytes: 100, cache_bytes: 200, total_bytes: 300 }),
        cleanStorage: async () => ({ storage: { bytes: 0, cache_bytes: 0, total_bytes: 0 }, freed_bytes: 0 }),
        requestStorageReset: async () => {},
      },
    },
    "../../shared/native/appLifecycle": { hasNativeAppLifecycle: () => false },
    "../../shared/store/appStore": { appStore: { refresh: async () => {} } },
    "../../i18n/store": { useI18n: () => ({ preference: "system", locale: "zh-CN" }) },
    "../../shared/ui/Button": { Button: "Button" },
    "../../shared/ui/ConfirmDialog": { ConfirmDialog: "ConfirmDialog" },
    "../../shared/ui/Modal": { Modal: "Modal" },
    "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
    "../../shared/ui/message": { useMessage: () => () => {} },
    "./formatBytes": { formatBytes: (bytes) => `${bytes} B` },
  });
  const tree = StorageSettingsCard();
  const labels = findAll(tree, (node) => node.type === "dt").map((node) => node.props.children);
  assert.deepEqual(labels, ["应用数据", "数据库", "网页缓存"]);
  assert.ok(find(tree, (node) => node.props.children === "清理缓存"), "cache cleanup is present");
  const reset = find(tree, (node) => node.props.children === "清空并重启");
  assert.ok(reset, "full reset action is present");
  assert.equal(reset.props.disabled, true, "web builds cannot start a full reset");
  assert.ok(
    find(tree, (node) => node.props.children === "完整清空需要在桌面应用中执行。"),
    "the web build explains that a desktop app is required",
  );
});

test("proxy edit fields are named and locked during save", async () => {
  const { ProxySettingsCard } = await load("ProxySettingsCard.tsx", {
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
  assert.deepEqual(inputs.map((node) => node.props["aria-label"]), ["代理地址", "用户名", "密码"]);
  assert.ok(inputs.every((node) => node.props.disabled));
  assert.equal(find(tree, (node) => node.type === "Select").props.disabled, true);
  assert.equal(find(tree, (node) => node.type === "Checkbox").props.disabled, true);
});

test("TAB controls cannot submit again while saving", async () => {
  const { TabSettingsCard } = await load("TabSettingsCard.tsx", {
    "../../shared/assets/icons/cursor.svg": { default: "cursor.svg" },
    "../../shared/ui/Button": { Button: "Button" },
    "../../shared/ui/FormControls": { TextInput: "TextInput" },
    "../../shared/ui/Icon": { Icon: "Icon" },
    "../../shared/ui/Select": { Select: "Select" },
    "../../shared/ui/TitledCard": { TitledCard: "TitledCard" },
  });
  let saves = 0;
  const tree = TabSettingsCard({
    settings: { mode: "custom", address: "https://tab.example" },
    draft: { mode: "custom", address: "https://tab.example" },
    editing: true,
    saving: true,
    onDraftChange: () => {},
    onEdit: () => {},
    onCancel: () => {},
    onSave: () => { saves += 1; },
  });
  const input = find(tree, (node) => node.type === "TextInput");
  assert.equal(input.props.disabled, true);
  input.props.onKeyDown({ key: "Enter" });
  assert.equal(saves, 0);
  assert.equal(find(tree, (node) => node.type === "Select").props.disabled, true);
});