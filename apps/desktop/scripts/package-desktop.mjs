#!/usr/bin/env node
// Builds the host desktop target end to end: extract the installed Cursor
// local loop (optional --app), stage runtimes/assets, Tauri bundle, and the
// release artifact shape (unsigned .app.zip on macOS, .deb on Linux).
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, readdirSync, rmSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { targetLabel } from "./fetch-local-loop-assets.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const DESKTOP = resolve(HERE, "..");
const REPO = resolve(DESKTOP, "../..");

function fail(message) {
  throw new Error(message);
}

function expect(condition, message) {
  if (!condition) fail(message);
}

export function planBuild(triple, platform = process.platform) {
  const label = targetLabel(triple);
  if (platform === "darwin") {
    expect(triple.endsWith("-apple-darwin"), `macOS cannot build ${triple}`);
    return {
      triple,
      label,
      bundles: "app",
      // Packaging always targets the host, so Tauri must share target/release
      // instead of creating a second target/<triple>/release tree.
      bundleDir: join(REPO, "target", "release/bundle/macos"),
      extension: ".app",
      archive: "zip",
      configs: [
        "src-tauri/tauri.bundle.conf.json",
        "src-tauri/tauri.macos.conf.json",
      ],
      artifactName: `cursor-byok-${label}.app.zip`,
    };
  }
  if (platform === "linux") {
    expect(triple.endsWith("-unknown-linux-gnu"), `Linux cannot build ${triple}`);
    return {
      triple,
      label,
      bundles: "deb",
      bundleDir: join(REPO, "target", "release/bundle/deb"),
      extension: ".deb",
      archive: "none",
      configs: [
        "src-tauri/tauri.bundle.conf.json",
        "src-tauri/tauri.linux.conf.json",
      ],
      artifactName: `cursor-byok-${label}.deb`,
    };
  }
  fail(`desktop packaging is only supported on macOS and Linux, not ${platform}`);
}

function run(command, args, options = {}) {
  execFileSync(command, args, { stdio: "inherit", ...options });
}

export function hostTriple() {
  const host = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (.+)$/m)?.[1];
  expect(host, "cannot read the host target triple from rustc -vV");
  return host;
}

// Packaging always builds the host triple; there is no cross-target input.
export function resolveTarget({ platform = process.platform, hostTriple: host = hostTriple() } = {}) {
  return planBuild(host, platform);
}

// Regenerates support/cursor-local-loop/generated from the installed Cursor.
// An explicit app path wins; otherwise extract.mjs picks the OS default.
export function extractLocalLoop(app = null) {
  const args = [join(REPO, "support/cursor-local-loop/extract.mjs")];
  if (app) args.push("--app", resolve(app));
  run(process.execPath, args, { cwd: REPO });
}

// Every asset command receives the resolved host triple so staging and the
// Tauri build always agree.
export function assetCommands(plan) {
  return [
    { script: "fetch-deno.mjs", args: ["--target", plan.triple] },
    { script: "fetch-node.mjs", args: ["--target", plan.triple] },
    { script: "fetch-local-loop-assets.mjs", args: ["--target", plan.triple] },
    { script: "fetch-local-loop-assets.mjs", args: ["--target", plan.triple, "--verify"] },
  ];
}

function nodeScript(name, args) {
  run(process.execPath, [join(HERE, name), ...args]);
}

export function tauriArgs(plan) {
  const args = ["build", "--bundles", plan.bundles];
  for (const config of plan.configs) args.push("--config", config);
  return args;
}

function singleArtifact(directory, extension) {
  expect(existsSync(directory), `bundle directory is missing: ${directory}`);
  const entries = readdirSync(directory).filter((name) => name.endsWith(extension));
  expect(
    entries.length === 1,
    `expected exactly one ${extension} in ${directory}, found ${entries.length}: ${entries.join(", ")}`,
  );
  return join(directory, entries[0]);
}

export function packageDesktop({
  app = null,
  platform = process.platform,
  hostTriple: host = hostTriple(),
} = {}) {
  const plan = resolveTarget({ platform, hostTriple: host });

  extractLocalLoop(app);

  for (const command of assetCommands(plan)) {
    nodeScript(command.script, command.args);
  }

  run(process.execPath, [join(DESKTOP, "node_modules/@tauri-apps/cli/tauri.js"), ...tauriArgs(plan)], {
    cwd: DESKTOP,
  });

  const bundle = singleArtifact(plan.bundleDir, plan.extension);
  let artifact = bundle;
  if (plan.archive === "zip") {
    artifact = join(plan.bundleDir, plan.artifactName);
    rmSync(artifact, { force: true });
    run("zip", ["-qry", artifact, basename(bundle)], { cwd: plan.bundleDir });
  } else {
    artifact = join(REPO, "target", "release", plan.artifactName);
    rmSync(artifact, { force: true });
    copyFileSync(bundle, artifact);
  }
  run(process.execPath, [
    join(HERE, "verify-release-artifacts.mjs"),
    "--target",
    plan.triple,
    "--artifact",
    artifact,
  ]);
  return artifact;
}

export function parseArguments(args) {
  let app = null;
  for (let index = 0; index < args.length; index += 1) {
    const value = args[index];
    if (value === "--help" || value === "-h") continue;
    if (value === "--app") {
      app = args[++index];
      if (!app) fail("--app requires a value");
      continue;
    }
    if (value.startsWith("--app=")) {
      app = value.slice("--app=".length);
      if (!app) fail("--app requires a value");
      continue;
    }
    if (value === "--target" || value.startsWith("--target=")) {
      fail("--target is not supported: packaging always targets the host architecture");
    }
    if (value === "--debug" || value === "--no-bundle") {
      fail("use npm run tauri:build -- --debug --no-bundle for a raw Tauri build");
    }
    fail(`unsupported package-desktop argument: ${value}`);
  }
  return { app };
}

function main() {
  if (process.argv.includes("--help") || process.argv.includes("-h")) {
    console.log("Usage: node package-desktop.mjs [--app <Cursor install>]");
    console.log("The target is the host; --app defaults to the system Cursor install.");
    return;
  }
  const artifact = packageDesktop(parseArguments(process.argv.slice(2)));
  console.log(artifact);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}