import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Theme state must come from SQLite only. The page bootstrap applies the
// server-injected theme before React starts; localStorage is never touched.
type Settings = {
  silent_start: boolean;
  show_dock_icon: boolean;
  theme: string;
  locale: string;
};

const compiled = new Map<string, Promise<string>>();

function compile(path: string): Promise<string> {
  let pending = compiled.get(path);
  if (!pending) {
    const entry = fileURLToPath(new URL(`../src/${path}`, import.meta.url));
    pending = (async () => {
      const result = await build({
        configFile: false, logLevel: "silent",
        build: {
          write: false, minify: false,
          lib: { entry, formats: ["cjs"], fileName: "persistence" },
          rollupOptions: { external: (id) => id !== entry },
        },
      });
      const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
      const code = output.output.find((item) => item.type === "chunk")?.code;
      assert.ok(code);
      return code;
    })();
    compiled.set(path, pending);
  }
  return pending;
}

async function load(
  path: string,
  mocks: Record<string, any>,
  globals: Record<string, any> = {},
) {
  const module = { exports: {} as any };
  runInNewContext(await compile(path), {
    module, exports: module.exports, console, Error, Promise,
    require: (id: string) => {
      if (id in mocks) return mocks[id];
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
    ...globals,
  });
  return module.exports;
}

async function fixture(options: {
  appliedTheme?: string;
  settings: Settings;
  failRead?: boolean;
  failWrite?: boolean;
}) {
  const dataset: Record<string, string> = {};
  if (options.appliedTheme) dataset.theme = options.appliedTheme;
  const document = { documentElement: { dataset } };
  const writes: Settings[] = [];
  let settings = { ...options.settings };
  const api = {
    desktopSettings: async () => {
      if (options.failRead) throw new Error("desktop settings unavailable");
      return { ...settings };
    },
    setDesktopSettings: async (next: Settings) => {
      writes.push(next);
      if (options.failWrite) throw new Error("theme write failed");
      settings = next;
      return next;
    },
  };
  const theme = await load("shared/theme/theme.ts", {}, { document });
  const desktopSettings = await load("shared/settings/desktopSettings.ts", {
    "../api": { api },
  });
  const { appStore } = await load("shared/store/appStore.ts", {
    "../api": { api, updateCachedDisabledStates: () => {} },
    "../settings/desktopSettings": desktopSettings,
    "../theme/theme": theme,
    react: { useSyncExternalStore: () => {} },
  }, { document });
  return { appStore, dataset, writes, settings: () => settings };
}

test("the store starts from the theme already applied by the page bootstrap", async () => {
  const { appStore } = await fixture({
    appliedTheme: "default-light",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-light", locale: "system" },
  });

  assert.equal(appStore.getSnapshot().theme, "default-light");
});

test("loadTheme applies the persisted theme", async () => {
  const { appStore, dataset } = await fixture({
    appliedTheme: "default-dark",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-light", locale: "system" },
  });

  await appStore.loadTheme();

  assert.equal(appStore.getSnapshot().theme, "default-light");
  assert.equal(dataset.theme, "default-light");
});

test("loadTheme ignores an unknown persisted theme", async () => {
  const { appStore, dataset } = await fixture({
    appliedTheme: "default-dark",
    settings: { silent_start: false, show_dock_icon: true, theme: "solarized", locale: "system" },
  });

  await appStore.loadTheme();

  assert.equal(appStore.getSnapshot().theme, "default-dark");
  assert.equal(dataset.theme, "default-dark");
});

test("loadTheme keeps the bootstrapped theme when the API is unavailable", async () => {
  const { appStore, dataset } = await fixture({
    appliedTheme: "default-light",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "system" },
    failRead: true,
  });

  await appStore.loadTheme();

  assert.equal(appStore.getSnapshot().theme, "default-light");
  assert.equal(dataset.theme, "default-light");
});

test("a startup read cannot overwrite a selection made while it is in flight", async () => {
  const { appStore } = await fixture({
    appliedTheme: "default-dark",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "system" },
  });

  const load = appStore.loadTheme();
  const selection = appStore.selectTheme("default-light");
  await Promise.all([load, selection]);

  assert.equal(appStore.getSnapshot().theme, "default-light");
});

test("selectTheme persists the whole settings row and keeps unrelated fields", async () => {
  const { appStore, writes, dataset } = await fixture({
    appliedTheme: "default-dark",
    settings: { silent_start: true, show_dock_icon: false, theme: "default-dark", locale: "zh-CN" },
  });

  await appStore.selectTheme("default-light");

  assert.equal(writes.length, 1);
  assert.equal(writes[0].silent_start, true);
  assert.equal(writes[0].show_dock_icon, false);
  assert.equal(writes[0].locale, "zh-CN");
  assert.equal(writes[0].theme, "default-light");
  assert.equal(appStore.getSnapshot().theme, "default-light");
  assert.equal(dataset.theme, "default-light");
});

test("rapid theme selections persist in selection order", async () => {
  const { appStore, writes, settings } = await fixture({
    appliedTheme: "default-dark",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "system" },
  });

  const first = appStore.selectTheme("default-light");
  const second = appStore.selectTheme("default-dark");
  await Promise.all([first, second]);

  assert.deepEqual(writes.map((write) => write.theme), ["default-light", "default-dark"]);
  assert.equal(settings().theme, "default-dark");
});

test("a failed write keeps the selected theme and reports the error", async () => {
  const { appStore, dataset } = await fixture({
    appliedTheme: "default-dark",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "system" },
    failWrite: true,
  });

  await appStore.selectTheme("default-light");

  assert.equal(appStore.getSnapshot().theme, "default-light");
  assert.equal(appStore.getSnapshot().error, "theme write failed");
  assert.equal(dataset.theme, "default-light");
});
