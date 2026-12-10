import assert from "node:assert/strict";
import test from "node:test";
import { openExternalUrl, reserveExternalUrl } from "../src/shared/native/externalUrl.ts";

test("web external links use the browser, desktop links use the native HTTP route", async () => {
  const browser = [], native = [];
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const originalT = Object.getOwnPropertyDescriptor(globalThis, "t");
  Object.defineProperty(globalThis, "t", { configurable: true, value: (text) => text });
  Object.defineProperty(globalThis, "window", { configurable: true, value: { open: (...args) => browser.push(args) } });
  try {
    const openNative = async (url) => { native.push(url); };
    await openExternalUrl("https://example.com/oauth", false, openNative);
    assert.deepEqual(browser, [["https://example.com/oauth", "_blank", "noopener,noreferrer"]]);
    assert.deepEqual(native, []);
    await openExternalUrl("https://example.com/details", true, openNative);
    assert.deepEqual(native, ["https://example.com/details"]);
    await assert.rejects(openExternalUrl("javascript:alert(1)", false, openNative), { message: "外部链接仅支持 HTTP 或 HTTPS" });
    assert.equal(browser.length, 1);
    assert.deepEqual(native, ["https://example.com/details"],
      "a rejected link must not fall through to the native route");
  } finally {
    if (originalT) Object.defineProperty(globalThis, "t", originalT); else Reflect.deleteProperty(globalThis, "t");
    if (original) Object.defineProperty(globalThis, "window", original); else Reflect.deleteProperty(globalThis, "window");
  }
});

test("OAuth reserves synchronously and navigates the same window after I/O", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const popup = { opener: {}, closed: false, location: { href: "about:blank" }, close() { this.closed = true; } };
  const calls = [];
  Object.defineProperty(globalThis, "window", { configurable: true, value: { open: (...args) => { calls.push(args); return popup; } } });
  try {
    const pending = reserveExternalUrl(false, async () => { throw new Error("must not call native"); });
    assert.deepEqual(calls, [["about:blank", "_blank"]]);
    assert.equal(popup.opener, null);
    await Promise.resolve();
    await pending.navigate("https://example.com/oauth?code=1");
    assert.equal(popup.location.href, "https://example.com/oauth?code=1");
    assert.equal(calls.length, 1);
    pending.close();
    assert.equal(popup.closed, true);
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original); else Reflect.deleteProperty(globalThis, "window");
  }
});
