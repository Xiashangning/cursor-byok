import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Locale preference is a desktop setting persisted in SQLite. The page
// bootstrap injects it into a meta tag so React starts in the right language;
// localStorage is never used.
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
          lib: { entry, formats: ["cjs"], fileName: "locale" },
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
  injectedLocale?: string;
  settings: Settings;
  failWrite?: boolean;
}) {
  const writes: Settings[] = [];
  let settings = { ...options.settings };
  const applied: string[] = [];
  let captured: { preference: string; locale: string } | undefined;
  const api = {
    desktopSettings: async () => ({ ...settings }),
    setDesktopSettings: async (next: Settings) => {
      writes.push(next);
      if (options.failWrite) throw new Error("locale write failed");
      settings = next;
      return next;
    },
  };
  const desktopSettings = await load("shared/settings/desktopSettings.ts", {
    "../api": { api },
  });
  const meta = {
    getAttribute: (name: string) =>
      name === "content" ? options.injectedLocale ?? null : null,
  };
  const document = {
    querySelector: (selector: string) =>
      selector === 'meta[name="byok-locale"]' ? meta : null,
    documentElement: { lang: "" },
  };
  const i18n = await load("i18n/store.ts", {
    "../shared/settings/desktopSettings": desktopSettings,
    "./runtime": { setRuntimeLocale: (locale: string) => applied.push(locale) },
    react: {
      useSyncExternalStore: (_subscribe: any, snapshot: () => any) => {
        captured = snapshot();
        return captured;
      },
    },
  }, {
    document,
    navigator: { languages: ["en-US"], language: "en-US" },
    window: { addEventListener: () => {} },
  });
  return {
    ...i18n,
    document,
    applied,
    writes,
    settings: () => settings,
    snapshot: () => {
      i18n.useI18n();
      return captured!;
    },
  };
}

function assertSnapshot(
  i18n: { snapshot: () => { preference: string; locale: string } },
  preference: string,
  locale: string,
) {
  const value = i18n.snapshot();
  assert.equal(value.preference, preference);
  assert.equal(value.locale, locale);
}

test("initializeI18n uses the server-injected preference", async () => {
  const i18n = await fixture({
    injectedLocale: "zh-CN",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "zh-CN" },
  });

  i18n.initializeI18n();

  assertSnapshot(i18n, "zh-CN", "zh-CN");
  assert.equal(i18n.document.documentElement.lang, "zh-CN");
  assert.equal(i18n.applied.at(-1), "zh-CN");
});

test("loadLocalePreference applies the persisted locale", async () => {
  const i18n = await fixture({
    injectedLocale: "system",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "zh-CN" },
  });
  i18n.initializeI18n();
  assertSnapshot(i18n, "system", "en-US");

  await i18n.loadLocalePreference();

  assertSnapshot(i18n, "zh-CN", "zh-CN");
  assert.equal(i18n.document.documentElement.lang, "zh-CN");
});

test("setLocalePreference persists the whole settings row", async () => {
  const i18n = await fixture({
    injectedLocale: "system",
    settings: { silent_start: true, show_dock_icon: false, theme: "default-light", locale: "system" },
  });
  i18n.initializeI18n();

  await i18n.setLocalePreference("zh-CN");

  assert.equal(i18n.writes.length, 1);
  assert.equal(i18n.writes[0].silent_start, true);
  assert.equal(i18n.writes[0].show_dock_icon, false);
  assert.equal(i18n.writes[0].theme, "default-light");
  assert.equal(i18n.writes[0].locale, "zh-CN");
  assertSnapshot(i18n, "zh-CN", "zh-CN");
});

test("a startup read cannot overwrite a selection made while it is in flight", async () => {
  const i18n = await fixture({
    injectedLocale: "system",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "en-US" },
  });
  i18n.initializeI18n();

  const load = i18n.loadLocalePreference();
  const selection = i18n.setLocalePreference("zh-CN");
  await Promise.all([load, selection]);

  assertSnapshot(i18n, "zh-CN", "zh-CN");
});

test("a failed write keeps the selected locale and rejects", async () => {
  const i18n = await fixture({
    injectedLocale: "system",
    settings: { silent_start: false, show_dock_icon: true, theme: "default-dark", locale: "system" },
    failWrite: true,
  });
  i18n.initializeI18n();

  await assert.rejects(i18n.setLocalePreference("zh-CN"), /locale write failed/);

  assertSnapshot(i18n, "zh-CN", "zh-CN");
});
