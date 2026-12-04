// Pure build-plan and argument checks for the desktop packaging entry point.
import assert from "node:assert/strict";
import { test } from "node:test";

import {
  assetCommands,
  packageDesktop,
  parseArguments,
  planBuild,
  resolveTarget,
  tauriArgs,
} from "./package-desktop.mjs";

test("macOS builds only unsigned .app.zip bundles for both Apple targets", () => {
  for (const triple of ["aarch64-apple-darwin", "x86_64-apple-darwin"]) {
    const plan = planBuild(triple, "darwin");
    assert.equal(plan.bundles, "app");
    assert.equal(plan.extension, ".app");
    assert.equal(plan.archive, "zip");
    assert.ok(plan.artifactName.endsWith(".app.zip"));
    assert.deepEqual(plan.configs, [
      "src-tauri/tauri.bundle.conf.json",
      "src-tauri/tauri.macos.conf.json",
    ]);
  }
});

test("Linux builds only deb bundles for both supported targets", () => {
  for (const triple of ["aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"]) {
    const plan = planBuild(triple, "linux");
    assert.equal(plan.bundles, "deb");
    assert.equal(plan.extension, ".deb");
    assert.equal(plan.archive, "none");
    assert.ok(plan.artifactName.endsWith(".deb"));
    assert.deepEqual(plan.configs, [
      "src-tauri/tauri.bundle.conf.json",
      "src-tauri/tauri.linux.conf.json",
    ]);
  }
});

test("rejects cross-platform targets and unsupported hosts", () => {
  assert.throws(
    () => planBuild("x86_64-apple-darwin", "linux"),
    /Linux cannot build x86_64-apple-darwin/,
  );
  assert.throws(
    () => planBuild("x86_64-unknown-linux-gnu", "darwin"),
    /macOS cannot build x86_64-unknown-linux-gnu/,
  );
  assert.throws(
    () => planBuild("aarch64-pc-windows-msvc", "darwin"),
    /unsupported desktop target/,
  );
  assert.throws(() => planBuild("aarch64-apple-darwin", "win32"), /only supported on macOS and Linux/);
});

test("keeps one artifact name per target", () => {
  assert.equal(
    planBuild("aarch64-apple-darwin", "darwin").artifactName,
    "cursor-byok-darwin-arm64.app.zip",
  );
  assert.equal(
    planBuild("x86_64-apple-darwin", "darwin").artifactName,
    "cursor-byok-darwin-x64.app.zip",
  );
});

test("passes the bundle and both platform configs to Tauri without a duplicate target tree", () => {
  const args = tauriArgs(planBuild("aarch64-apple-darwin", "darwin"));
  assert.deepEqual(args.slice(0, 3), ["build", "--bundles", "app"]);
  assert.equal(args.includes("--target"), false);
  assert.deepEqual(args.slice(3), [
    "--config",
    "src-tauri/tauri.bundle.conf.json",
    "--config",
    "src-tauri/tauri.macos.conf.json",
  ]);
});

test("package-desktop accepts an optional Cursor app and rejects --target", () => {
  assert.deepEqual(parseArguments([]), { app: null });
  assert.deepEqual(parseArguments(["--app", "/opt/Cursor"]), { app: "/opt/Cursor" });
  assert.deepEqual(parseArguments(["--app=/opt/Cursor"]), { app: "/opt/Cursor" });
  assert.throws(
    () => parseArguments(["--target", "x86_64-apple-darwin"]),
    /always targets the host architecture/,
  );
  assert.throws(
    () => parseArguments(["--target=x86_64-apple-darwin"]),
    /always targets the host architecture/,
  );
  assert.throws(() => parseArguments(["--app"]), /--app requires a value/);
  assert.throws(() => parseArguments(["--debug"]), /use npm run tauri:build/);
  assert.throws(() => parseArguments(["--no-bundle"]), /use npm run tauri:build/);
  assert.throws(() => parseArguments(["--unknown"]), /unsupported package-desktop argument/);
});

test("the packaging entry always uses the host triple", () => {
  const host = "aarch64-apple-darwin";
  assert.equal(resolveTarget({ platform: "darwin", hostTriple: host }).triple, host);
  assert.throws(
    () => resolveTarget({ platform: "darwin", hostTriple: "aarch64-pc-windows-msvc" }),
    /unsupported desktop target/,
  );
  assert.throws(
    () => resolveTarget({ platform: "win32", hostTriple: host }),
    /only supported on macOS and Linux/,
  );
  assert.throws(
    () => packageDesktop({ platform: "darwin", hostTriple: "aarch64-pc-windows-msvc" }),
    /unsupported desktop target/,
  );
});

test("every asset command carries the host triple and Tauri uses it too", () => {
  for (const [platform, triple] of [
    ["darwin", "aarch64-apple-darwin"],
    ["linux", "x86_64-unknown-linux-gnu"],
  ]) {
    const plan = resolveTarget({ platform, hostTriple: triple });
    const commands = assetCommands(plan);
    assert.deepEqual(
      commands.map((command) => command.script),
      [
        "fetch-deno.mjs",
        "fetch-node.mjs",
        "fetch-local-loop-assets.mjs",
        "fetch-local-loop-assets.mjs",
      ],
    );
    for (const command of commands) {
      const index = command.args.indexOf("--target");
      assert.ok(index >= 0, `${command.script} has no --target`);
      assert.equal(command.args[index + 1], triple);
    }
    assert.equal(commands[3].args.at(-1), "--verify");
    assert.equal(tauriArgs(plan).includes("--target"), false);
  }
});