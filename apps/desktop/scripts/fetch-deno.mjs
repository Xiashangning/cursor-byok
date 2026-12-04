#!/usr/bin/env node
// Downloads and verifies the pinned Deno 2.9.8 release into
// `src-tauri/resources/deno/deno`. `--print-name` prints the staged name
// without touching disk for the Rust test that checks the name rule.
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { hostTarget } from "./fetch-node.mjs";

const desktopRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const manifest = JSON.parse(
  readFileSync(resolve(desktopRoot, "../../server/deno-runtime.json"), "utf8"),
);

function argument(name, fallback) {
  const index = process.argv.indexOf(name);
  return index >= 0 ? process.argv[index + 1] : fallback;
}

const target = argument("--target") || hostTarget();
const expected = manifest.targets[target];
if (!expected) {
  throw new Error(`unsupported Deno target: ${target}`);
}

// Tauri bundles this directory as the `deno` resource. The install path is
// `usr/lib/<product>/deno/deno`, so the archive member name is kept.
const name = "deno";

// No `process.exit()`: a test captures stdout through a pipe, and exiting before
// the write drains would truncate the name.
if (process.argv.includes("--print-name")) {
  console.log(name);
} else {
  await stage();
}

async function stage() {
  const outputDirectory = resolve(
    argument("--output-dir", join(desktopRoot, "src-tauri/resources/deno")),
  );
  const cacheDirectory = resolve(
    argument("--cache-dir", join(desktopRoot, "../../target/deno-cache")),
  );
  const destination = join(outputDirectory, name);

  mkdirSync(outputDirectory, { recursive: true });
  mkdirSync(cacheDirectory, { recursive: true });
  const archive = join(cacheDirectory, `deno-${manifest.version}-${target}.zip`);
  const baseUrl = argument(
    "--base-url",
    "https://github.com/denoland/deno/releases/download",
  ).replace(/\/+$/, "");
  const url = `${baseUrl}/v${manifest.version}/deno-${target}.zip`;

  function sha256(path) {
    return createHash("sha256").update(readFileSync(path)).digest("hex");
  }

  function archiveIsValid() {
    return existsSync(archive) && sha256(archive) === expected;
  }

  if (!archiveIsValid()) {
    console.log(`downloading ${url}`);
    const response = await fetch(url);
    if (!response.ok) {
      throw new Error(`Deno download failed: ${response.status} ${response.statusText}`);
    }
    writeFileSync(archive, Buffer.from(await response.arrayBuffer()));
  }

  const actual = sha256(archive);
  if (actual !== expected) {
    rmSync(archive, { force: true });
    throw new Error(`Deno archive sha256 mismatch: expected ${expected}, got ${actual}`);
  }

  const staging = mkdtempSync(join(tmpdir(), "cursor-byok-deno-"));
  try {
    execFileSync("unzip", ["-q", "-o", archive, "-d", staging], { stdio: "inherit" });
    const extracted = join(staging, "deno");
    if (!existsSync(extracted)) {
      throw new Error("Deno archive did not contain deno");
    }
    copyFileSync(extracted, destination);
    chmodSync(destination, 0o755);
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }

  const versionLine = execFileSync(destination, ["--version"], { encoding: "utf8" })
    .split("\n")[0]
    .trim();
  const release = /^deno (\d+)\.\d+\.\d+ /.exec(`${versionLine} `)?.[1];
  if (release !== manifest.version.split(".")[0]) {
    throw new Error(
      `unexpected Deno version: ${versionLine} (expected deno ${manifest.version.split(".")[0]}.x)`,
    );
  }

  // Keep only the current version for this target; old archives otherwise
  // accumulate in target/deno-cache across upgrades.
  for (const name of readdirSync(cacheDirectory)) {
    if (
      name !== `deno-${manifest.version}-${target}.zip` &&
      name.startsWith("deno-") &&
      name.endsWith(`-${target}.zip`)
    ) {
      rmSync(join(cacheDirectory, name), { recursive: true, force: true });
    }
  }

  console.log(`Deno ${manifest.version} (${target}) -> ${destination}`);
}
