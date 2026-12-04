import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// Compile the production api module and verify that console actions pick the
// browser or the packaged desktop entry, and that plugin export uses the
// same-origin management API instead of a fixed loopback URL.
const entry = fileURLToPath(new URL("../src/shared/api.ts", import.meta.url));
const NodeURL = globalThis.URL;
let compiled: Promise<string> | undefined;

async function code(): Promise<string> {
  compiled ??= (async () => {
    const result = await build({
      configFile: false,
      logLevel: "silent",
      build: {
        write: false,
        minify: false,
        lib: { entry, formats: ["cjs"], fileName: "console-entry" },
        rollupOptions: { external: (id) => id !== entry },
      },
    });
    const output = (Array.isArray(result) ? result[0] : result) as { output: { type: string; code?: string }[] };
    const chunk = output.output.find((item) => item.type === "chunk")?.code;
    assert.ok(chunk);
    return chunk;
  })();
  return compiled;
}

interface Download {
  href: string;
  download: string;
  clicked: boolean;
}

async function load(desktop: boolean) {
  const nativeCalls: { url: string; desktop: boolean }[] = [];
  const requests: { url: string; method: string; body: string | undefined }[] = [];
  const downloads: Download[] = [];
  let exported = "";
  const externalUrl = {
    openExternalUrl: async (url: string, isDesktop: boolean, nativeOpen: (target: string) => Promise<void>) => {
      nativeCalls.push({ url, desktop: isDesktop });
      if (isDesktop) await nativeOpen(url);
    },
    reserveExternalUrl: (isDesktop: boolean, nativeOpen: (target: string) => Promise<void>) => ({
      async navigate(url: string) {
        nativeCalls.push({ url, desktop: isDesktop });
        if (isDesktop) await nativeOpen(url);
      },
      close() {},
    }),
  };
  const globals = {
    fetch: async (url: string, init: RequestInit = {}) => {
      requests.push({ url, method: init.method ?? "GET", body: init.body as string | undefined });
      return {
        ok: true,
        status: 200,
        text: async () => "",
        json: async () => ({ models: [] }),
      };
    },
    window: desktop
      ? { __TAURI_INTERNALS__: {}, location: { origin: "http://127.0.0.1:4100" } }
      : {
          location: { protocol: "http:", hostname: "127.0.0.1", href: "http://127.0.0.1:4100/__byok-api__/#/" },
          open: () => null,
          setTimeout: (callback: () => void) => { callback(); return 0; },
        },
    document: {
      body: { append() {} },
      createElement: () => {
        const anchor: Download & { click(): void; remove(): void } = {
          href: "",
          download: "",
          clicked: false,
          click() { anchor.clicked = true; },
          remove() {},
        };
        downloads.push(anchor);
        return anchor;
      },
    },
    URL: class extends NodeURL {
      static createObjectURL() {
        return "blob:plugin-export";
      }
      static revokeObjectURL() {}
    },
    Blob: class {
      constructor(parts: unknown[]) {
        exported = String(parts[0]);
      }
    },
    setTimeout: (callback: () => void) => {
      callback();
      return 0;
    },
  };
  const module = { exports: {} as { api: any } };
  runInNewContext(await code(), {
    module,
    exports: module.exports,
    t: (text: string) => text,
    console,
    Error,
    JSON,
    ...globals,
    require: (id: string) => {
      if (id === "./native/externalUrl") return externalUrl;
      if (id === "./store/appStore") return { appStore: { setAccessTokenRequired() {} } };
      if (id === "@tauri-apps/api/core") return { invoke: async () => null };
      throw new Error(`unmocked module import in test harness: ${id}`);
    },
  });
  return { api: module.exports.api, nativeCalls, requests, downloads, exported: () => exported };
}

test("web opens links in the browser and never calls the desktop route", async () => {
  const { api, nativeCalls, requests } = await load(false);
  await api.openExternalUrl("https://example.com/oauth");
  assert.deepEqual(nativeCalls, [{ url: "https://example.com/oauth", desktop: false }]);
  assert.deepEqual(requests, []);
});

test("packaged desktop forwards links to the native route", async () => {
  const { api, nativeCalls, requests } = await load(true);
  await api.openExternalUrl("https://example.com/oauth");
  assert.deepEqual(nativeCalls, [{ url: "https://example.com/oauth", desktop: true }]);
  assert.deepEqual(requests.map((request) => request.url), ["/__byok-api__/api/desktop/open-external-url"]);
  assert.deepEqual(JSON.parse(requests[0].body!), { url: "https://example.com/oauth" });
});

test("call details open the current origin without a desktop route", async () => {
  const { api, nativeCalls, requests } = await load(false);
  await api.openCallDetails("call-1");
  assert.deepEqual(nativeCalls, [
    { url: "http://127.0.0.1:4100/__byok-api__/#/calls/call-1", desktop: false },
  ]);
  assert.deepEqual(requests, []);
});

test("plugin export reads the same-origin API and downloads the JSON", async () => {
  const { api, requests, downloads, exported } = await load(false);
  await api.exportPluginResources("cursor", "accounts");
  assert.deepEqual(requests.map((request) => request.url), [
    "/__byok-api__/api/plugins/cursor/resources/accounts/export",
  ]);
  assert.equal(downloads.length, 1);
  assert.deepEqual(
    { href: downloads[0].href, download: downloads[0].download, clicked: downloads[0].clicked },
    { href: "blob:plugin-export", download: "cursor-accounts.json", clicked: true },
  );
  assert.deepEqual(JSON.parse(exported()), { models: [] });
});

test("packaged desktop export opens the same-origin attachment natively", async () => {
  const { api, nativeCalls, requests, downloads } = await load(true);
  await api.exportPluginResources("cursor", "accounts");
  assert.deepEqual(nativeCalls, [
    {
      url: "http://127.0.0.1:4100/__byok-api__/api/plugins/cursor/resources/accounts/export",
      desktop: true,
    },
  ]);
  assert.deepEqual(requests.map((request) => request.url), ["/__byok-api__/api/desktop/open-external-url"]);
  assert.equal(downloads.length, 0);
});
