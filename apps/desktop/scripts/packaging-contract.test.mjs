// Structural contract for the final release surface: supported targets,
// bundle shapes, staged product Node, and atomic release publication.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "../../..");
const read = (path) => readFileSync(join(ROOT, path), "utf8");
const readJson = (path) => JSON.parse(read(path));

const TARGETS = [
  ["darwin-arm64", "aarch64-apple-darwin"],
  ["darwin-x64", "x86_64-apple-darwin"],
  ["linux-x64", "x86_64-unknown-linux-gnu"],
  ["linux-arm64", "aarch64-unknown-linux-gnu"],
];

test("CI and release cover exactly the four supported targets", () => {
  const ci = read(".github/workflows/ci.yml");
  const release = read(".github/workflows/release.yml");
  for (const [asset, triple] of TARGETS) {
    assert.match(ci, new RegExp(asset), `ci.yml is missing ${asset}`);
    assert.match(release, new RegExp(asset), `release.yml is missing ${asset}`);
    assert.match(release, new RegExp(triple), `release.yml is missing ${triple}`);
  }
});

test("packaging is host-only and extracts from the installed Cursor by default", () => {
  const makefile = read("Makefile");
  assert.match(makefile, /^CURSOR_APP \?= .*Darwin.*\/Applications\/Cursor\.app.*\/usr\/share\/cursor\)$/m);
  assert.match(makefile, /^export CURSOR_APP$/m);
  for (const workflow of [".github/workflows/ci.yml", ".github/workflows/release.yml"]) {
    assert.doesNotMatch(read(workflow), /package-desktop\.mjs[^\n]*--target/);
    assert.doesNotMatch(read(workflow), /extract\.mjs[^\n]*--target/);
  }
});

test("Tauri builds only the supported bundle shapes", () => {
  const base = readJson("apps/desktop/src-tauri/tauri.conf.json");
  assert.equal(base.bundle.targets, undefined);
  assert.ok(base.bundle.icon.every((icon) => !icon.endsWith(".ico")));
  assert.deepEqual(base.app.windows, []);

  assert.deepEqual(readJson("apps/desktop/src-tauri/tauri.macos.conf.json").bundle.targets, ["app"]);
  assert.deepEqual(readJson("apps/desktop/src-tauri/tauri.linux.conf.json").bundle.targets, ["deb"]);

  const resources = readJson("apps/desktop/src-tauri/tauri.bundle.conf.json").bundle.resources;
  assert.equal(resources["resources/deno"], "deno");
  assert.equal(resources["resources/node"], "node");
  assert.equal(resources["resources/local-loop"], "local-loop");
  assert.equal(resources["resources/deno-LICENSE"], "licenses/deno-LICENSE");
  assert.equal(resources["resources/node/LICENSE"], "licenses/node-LICENSE");
  assert.equal(
    resources["resources/local-loop/generated/THIRD_PARTY_NOTICES.txt"],
    "licenses/local-loop-THIRD_PARTY_NOTICES.txt",
  );

  const pkg = readJson("apps/desktop/package.json");
  assert.equal(pkg.scripts["tauri:build"], "tauri build");
  assert.equal(pkg.scripts["tauri:build:package"], "node scripts/package-desktop.mjs");
});

test("make check accepts a staged or system Node 26.x without downloading", () => {
  const makefile = read("Makefile");
  assert.match(makefile, /^PRODUCT_NODE := \$\(CURDIR\)\/apps\/desktop\/src-tauri\/resources\/node\/cursor-byok-node$/m);
  assert.match(makefile, /^NODE_MAJOR := 26$/m);
  assert.match(makefile, /^export BYOK_NODE := \$\(NODE_BIN\)$/m);
  assert.match(makefile, /^check-rust: check-node-runtime$/m);
  for (const target of ["check-local-loop", "check-local-loop-rust", "check-assets", "check-desktop"]) {
    assert.match(makefile, new RegExp(`^${target}: check-node-runtime$`, "m"));
  }
  assert.match(makefile, /\$\(NODE_BIN\) --test \$\(PACKAGING_TESTS\)/);
});

test("release publishes only after all four targets verify", () => {
  const release = read(".github/workflows/release.yml");
  assert.match(release, /^  verify:\n    name: Verify/m);
  assert.match(release, /^  publish:\n    name: Publish release/m);
  assert.match(release, /needs: verify/);
  assert.match(release, /permissions:\n      contents: write/);
  assert.match(release, /gh release create/);
  assert.match(release, /--verify-tag/);
  for (const [asset] of TARGETS) {
    assert.match(release, new RegExp(`cursor-byok-${asset}`));
  }
  assert.doesNotMatch(release, /continue-on-error|fail-fast: false/);
});