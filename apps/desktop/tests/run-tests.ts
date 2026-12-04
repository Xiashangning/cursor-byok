import { existsSync, readdirSync, realpathSync } from "node:fs";
import { join, resolve } from "node:path";
import { run } from "node:test";
import { fileURLToPath } from "node:url";

const DEFAULT_TIMEOUT_MS = 30_000;

// A hung test must fail the run instead of blocking CI. Node applies this
// per test; a test that blocks the event loop itself cannot be interrupted.
function testTimeoutMs(): number {
  const raw = process.env.DESKTOP_TEST_TIMEOUT_MS;
  if (raw === undefined || raw === "") return DEFAULT_TIMEOUT_MS;
  const value = Number(raw);
  if (!Number.isInteger(value) || value <= 0) {
    console.error(`DESKTOP_TEST_TIMEOUT_MS must be a positive integer, got ${JSON.stringify(raw)}`);
    process.exit(1);
  }
  return value;
}

const testsDirectory = fileURLToPath(new URL(".", import.meta.url));
const roots = [testsDirectory, resolve(testsDirectory, "..", "src")];
function collect(root: string): string[] {
  if (!existsSync(root)) return [];
  return readdirSync(root, { withFileTypes: true }).flatMap((entry) => {
    const path = join(root, entry.name);
    if (entry.isDirectory()) return ["node_modules", "build"].includes(entry.name) ? [] : collect(path);
    return (entry.isFile() || entry.isSymbolicLink()) && /\.test\.(ts|mjs|tsx)$/.test(entry.name) ? [path] : [];
  });
}
const discovered = roots.flatMap(collect);
const unsupported = discovered.filter((path) => path.endsWith(".tsx"));
if (unsupported.length) {
  console.error(`Unsupported desktop test files:\n${unsupported.join("\n")}\n.test.tsx requires a JSX transform`);
  process.exit(1);
}
const files = [...new Set(discovered.map((path) => realpathSync(path)))].sort();
if (!files.length) {
  console.error("No desktop test files found in apps/desktop/tests or apps/desktop/src");
  process.exit(1);
}

const timeoutMs = testTimeoutMs();

// node:test's per-test timeout cannot interrupt a test that never settles its
// promise, so the runner also fails the run when no lifecycle event arrives
// within the same budget. A test that blocks the event loop is still
// uninterruptible.
let watchdog: ReturnType<typeof setTimeout> | undefined;
function arm(name: string) {
  clearTimeout(watchdog);
  watchdog = setTimeout(() => {
    console.error(`✘ ${name}`);
    console.error(`test timed out after ${timeoutMs}ms`);
    process.exit(1);
  }, timeoutMs);
}
function disarm() {
  clearTimeout(watchdog);
  watchdog = undefined;
}

const ran = new Set<string>();
let passed = 0;
let failed = 0;
try {
  for await (const { type, data } of run({ files, timeout: timeoutMs })) {
    // A failed test keeps the watchdog armed: node reports the timeout failure
    // but still waits on the pending promise, so the run never finishes.
    if (type === "test:start") arm(data.name || data.file);
    if (type === "test:pass") disarm();
    if (type === "test:stdout") process.stdout.write(data.message);
    if (type === "test:stderr") process.stderr.write(data.message);
    if (type === "test:pass") {
      // Empty files have a synthetic pass; suites/skip/todo are not executed tests.
      if (data.details.type === "suite" || data.skip !== undefined || data.todo !== undefined || data.name === data.file) continue;
      passed++;
      if (data.file) ran.add(data.file);
      console.log(`✔ ${data.name}`);
    }
    if (type === "test:fail") {
      failed++;
      // Timeouts are reported against the file, but the test did execute.
      if (data.file && (data.name !== data.file || data.details.error?.failureType === "testTimeoutFailure")) {
        ran.add(data.file);
      }
      console.error(`✘ ${data.name}`);
      console.error(data.details.error);
    }
  }
} catch (error) {
  console.error(error);
  failed++;
}
disarm();
const empty = files.filter((file) => !ran.has(file));
if (empty.length) console.error(`Desktop test files ran no tests:\n${empty.join("\n")}`);
if (failed || empty.length) process.exitCode = 1;
else console.log(`${passed} desktop tests passed in ${files.length} files`);
