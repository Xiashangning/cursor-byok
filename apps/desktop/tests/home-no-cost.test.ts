import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { build } from "vite";

// The home dashboard reports calls and tokens only. Cost estimation was
// anchored to a fixed Claude Opus price while this product serves arbitrary
// providers, so the card must not render a monetary estimate.

type Node = { type: any; props: Record<string, any> };
const compiled = new Map<string, Promise<string>>();

async function compile(relative: string): Promise<string> {
  const entry = fileURLToPath(new URL(`../src/${relative}`, import.meta.url));
  if (!compiled.has(entry)) {
    compiled.set(entry, (async () => {
      const result = await build({
        configFile: false,
        logLevel: "silent",
        build: {
          write: false,
          minify: false,
          lib: { entry, formats: ["cjs"], fileName: "home-metrics" },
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

function find(value: any, type: string): Node[] {
  const found: Node[] = [];
  const visit = (node: any) => {
    if (!node || typeof node !== "object") return;
    if (node.type === type && node.props) found.push(node);
    for (const child of Object.values(node)) visit(child);
  };
  visit(value);
  return found;
}

async function renderMetrics() {
  const code = await compile("features/home/metrics/HomeMetrics.tsx");
  const module = { exports: {} as any };
  runInNewContext(code, {
    module,
    exports: module.exports,
    t: (source: string) => source,
    console,
    Error,
    Object,
    Array,
    JSON,
    Math,
    Number,
    String,
    Boolean,
    require: (request: string) => {
      if (request === "react/jsx-runtime") {
        return {
          jsx: (type: any, props: Record<string, any>) => ({ type, props }),
          jsxs: (type: any, props: Record<string, any>) => ({ type, props }),
          Fragment: "Fragment",
        };
      }
      if (request === "../../../shared/utils/numberFormat") {
        return {
          formatInteger: (value: number) => String(Math.round(value)),
          formatCompactInteger: (value: number) => String(Math.round(value)),
        };
      }
      if (request === "../../../shared/ui/Tooltip") {
        return { useTooltip: () => ({ show: () => {}, hide: () => {} }) };
      }
      if (request === "../../../shared/ui/Icon") return { Icon: "Icon" };
      if (request === "../../../shared/ui/icons") return { informationOutlineIcon: "info" };
      if (request === "./CacheHitRateChart") return { CacheHitRateChart: "CacheHitRateChart" };
      if (request.endsWith(".scss")) return new Proxy({}, { get: (_t, key) => String(key) });
      throw new Error(`unmocked module import in test harness: ${request}`);
    },
  });
  return module.exports.HomeMetrics({
    data: {
      llmCalls: 10,
      successfulCalls: 9,
      failedCalls: 1,
      tokenUsage: 2_000_000,
      promptTokens: 1_500_000,
      cacheReadTokens: 500_000,
      cacheWriteTokens: 100_000,
    },
  });
}

test("home metrics contain no monetary estimate", async () => {
  const tree = await renderMetrics();
  const text = JSON.stringify(tree);
  assert.equal(find(tree, "article").length, 3, "cache, calls, and tokens only");
  assert.ok(!text.includes("价值估算"), "value estimate card is removed");
  assert.ok(!text.includes("$"), "no currency amount is rendered");
  assert.ok(!text.includes("价格估算"));
});