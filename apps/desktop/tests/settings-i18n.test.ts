import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { fileURLToPath } from "node:url";

// Scanned catalogs are the source of truth for every t() literal. Both locale
// files must match that key set exactly and carry every placeholder.

interface Entry {
  source: string;
  placeholders: string[];
}
interface Catalog {
  entries: Record<string, Entry>;
}

const root = fileURLToPath(new URL("../src/i18n/", import.meta.url));
const catalog = JSON.parse(readFileSync(`${root}generated/catalog.json`, "utf8")) as Catalog;
const en = JSON.parse(readFileSync(`${root}locales/en-US.json`, "utf8")) as Record<string, string>;
const zh = JSON.parse(readFileSync(`${root}locales/zh-CN.json`, "utf8")) as Record<string, string>;

function placeholders(text: string): string[] {
  return [...text.matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)].map((match) => match[1]).sort();
}

test("both locales cover exactly the scanned catalog", () => {
  const keys = Object.keys(catalog.entries).sort();
  assert.deepEqual(Object.keys(en).sort(), keys);
  assert.deepEqual(Object.keys(zh).sort(), keys);
  assert.ok(keys.length > 0);
});

test("every en-US entry is translated and preserves placeholders", () => {
  const missing = Object.values(en).filter((value) => !value.trim());
  assert.deepEqual(missing, []);
  for (const [id, entry] of Object.entries(catalog.entries)) {
    assert.deepEqual(
      placeholders(en[id]),
      entry.placeholders.slice().sort(),
      `en-US placeholders for ${entry.source}`,
    );
    assert.deepEqual(
      placeholders(zh[id]),
      entry.placeholders.slice().sort(),
      `zh-CN placeholders for ${entry.source}`,
    );
  }
});