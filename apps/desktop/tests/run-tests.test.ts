import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";

const runnerSource = readFileSync(new URL("./run-tests.ts", import.meta.url), "utf8");
const passing = (name: string) =>
  `import test from "node:test"; test(${JSON.stringify(name)}, () => {});`;
const failing = 'import test from "node:test"; test("nested fails", () => { throw Error("expected failure"); });';

function execute(files: Record<string, string>, overrides: Record<string, string> = {}) {
  const root = mkdtempSync(join(tmpdir(), "desktop-runner-test-"));
  try {
    for (const [path, content] of Object.entries({ "tests/run-tests.ts": runnerSource, ...files })) {
      const target = join(root, path);
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, content);
    }
    const env = { ...process.env, ...overrides };
    // Nested node:test runners must start outside the outer test context.
    delete env.NODE_TEST_CONTEXT;
    return spawnSync(process.execPath, ["--experimental-strip-types", join(root, "tests/run-tests.ts")], {
      cwd: root, encoding: "utf8", env, timeout: 15_000,
    });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

test("zero discovered files fails", () => {
  const result = execute({});
  assert.equal(result.status, 1);
  assert.match(result.stderr, /No desktop test files found/);
});

test("nested failures propagate across nested directories and supported extensions", () => {
  const result = execute({
    "tests/pass.test.mjs": passing("mjs passes"),
    "tests/nested/failure.test.ts": failing,
    "tests/feature/pass.test.ts": passing("ts passes"),
    "tests/feature/deep/failure.test.mjs": failing,
    "tests/node_modules/ignored.test.ts": failing.replaceAll("nested fails", "ignored dependency"),
    "tests/build/ignored.test.mjs": failing.replaceAll("nested fails", "ignored build"),
  });
  assert.equal(result.status, 1);
  assert.match(result.stdout, /✔ mjs passes/);
  assert.match(result.stdout, /✔ ts passes/);
  assert.equal(result.stderr.match(/✘ nested fails/g)?.length, 2);
  assert.doesNotMatch(result.stderr, /ignored dependency|ignored build/);
});

test("empty and skip-only files fail even alongside a passing test", () => {
  const result = execute({
    "tests/pass.test.ts": passing("real test"),
    "tests/empty.test.ts": "",
    "tests/empty.test.mjs": "",
    "tests/skipped.test.ts": 'import test from "node:test"; test.skip("skipped", () => {});',
    "tests/todo.test.mjs": 'import test from "node:test"; test.todo("todo");',
  });
  assert.equal(result.status, 1);
  assert.match(result.stdout, /✔ real test/);
  assert.match(result.stderr, /Desktop test files ran no tests:/);
  for (const file of ["tests/empty.test.ts", "tests/empty.test.mjs", "tests/skipped.test.ts", "tests/todo.test.mjs"]) {
    assert.ok(result.stderr.includes(file), file);
  }
});

test("a hung test fails at the configured timeout instead of hanging the run", () => {
  const hanging = `import test from "node:test";
test("hangs forever", () => new Promise(() => { setInterval(() => {}, 1_000); }));`;
  const started = Date.now();
  const result = execute({ "tests/hang.test.ts": hanging }, { DESKTOP_TEST_TIMEOUT_MS: "200" });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /test timed out after 200ms/);
  assert.ok(Date.now() - started < 10_000, "runner must be killed by its own timeout");
});

test("an invalid timeout override fails instead of disabling the timeout", () => {
  const result = execute({ "tests/pass.test.ts": passing("real test") }, { DESKTOP_TEST_TIMEOUT_MS: "0" });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /DESKTOP_TEST_TIMEOUT_MS must be a positive integer/);
});
