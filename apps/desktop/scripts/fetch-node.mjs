#!/usr/bin/env node
// Downloads and verifies the pinned Node 26.14.0 release for one target.
// The staged runtime is `cursor-byok-node` plus the Node LICENSE; the archive
// is cached outside Tauri resources. A hash or version mismatch never leaves a
// bad archive behind.
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  chmodSync,
  renameSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const EXECUTABLE_NAME = "cursor-byok-node";
export const LICENSE_NAME = "LICENSE";
export const DEFAULT_BASE_URL = "https://nodejs.org/dist";

const desktopRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_MANIFEST_PATH = resolve(desktopRoot, "../../server/node-runtime.json");

export function sha256Hex(contents) {
  return createHash("sha256").update(contents).digest("hex");
}

export function loadManifest(path = DEFAULT_MANIFEST_PATH) {
  const manifest = JSON.parse(readFileSync(path, "utf8"));
  if (typeof manifest.version !== "string" || !/^\d+\.\d+\.\d+$/.test(manifest.version)) {
    throw new Error(`invalid Node runtime version: ${manifest.version}`);
  }
  if (!manifest.targets || typeof manifest.targets !== "object") {
    throw new Error("Node runtime manifest has no targets");
  }
  for (const [target, asset] of Object.entries(manifest.targets)) {
    if (!asset || typeof asset.archive !== "string" || typeof asset.sha256 !== "string") {
      throw new Error(`Node runtime manifest target ${target} is incomplete`);
    }
    if (!/^node-v\d+\.\d+\.\d+-[A-Za-z0-9._-]+\.tar\.gz$/.test(asset.archive)) {
      throw new Error(`Node runtime archive name is invalid: ${asset.archive}`);
    }
    if (!asset.archive.startsWith(`node-v${manifest.version}-`)) {
      throw new Error(
        `Node runtime archive ${asset.archive} does not match version ${manifest.version}`,
      );
    }
    if (!/^[0-9a-f]{64}$/.test(asset.sha256)) {
      throw new Error(`Node runtime sha256 for ${target} is not lowercase hex`);
    }
  }
  return manifest;
}

export function planFor(manifest, target, baseUrl = DEFAULT_BASE_URL) {
  const asset = manifest.targets[target];
  if (!asset) {
    throw new Error(`unsupported Node target: ${target}`);
  }
  return {
    version: manifest.version,
    target,
    archive: asset.archive,
    sha256: asset.sha256,
    url: `${String(baseUrl).replace(/\/+$/, "")}/v${manifest.version}/${asset.archive}`,
    top: asset.archive.replace(/\.tar\.gz$/, ""),
    executable: EXECUTABLE_NAME,
    license: LICENSE_NAME,
  };
}

export function parseVersionOutput(stdout, expected) {
  const line = String(stdout).split("\n")[0].trim();
  const major = /^v(\d+)\.\d+\.\d+$/.exec(line)?.[1];
  if (major !== expected.split(".")[0]) {
    throw new Error(
      `Node version mismatch: expected v${expected.split(".")[0]}.x, got ${line}`,
    );
  }
  return line;
}

// Old version archives stay cached unless a successful stage removes them, so
// repeated version bumps cannot grow target/node-cache without bound.
function pruneCache(cacheDir, keep, suffix) {
  for (const name of readdirSync(cacheDir)) {
    if (name !== keep && name.startsWith("node-v") && name.endsWith(suffix)) {
      rmSync(join(cacheDir, name), { recursive: true, force: true });
    }
  }
}

export function hostTarget() {
  const version = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const host = /^host: (.+)$/m.exec(version)?.[1];
  if (!host) {
    throw new Error("cannot read the host target triple from rustc -vV");
  }
  return host;
}

export async function stage({
  manifest,
  target,
  outputDir,
  cacheDir,
  baseUrl = DEFAULT_BASE_URL,
  log = console.log,
}) {
  const plan = planFor(manifest, target, baseUrl);
  const archive = join(cacheDir, plan.archive);
  const destination = join(outputDir, plan.executable);
  const license = join(outputDir, plan.license);
  const url = plan.url;

  // Best-effort exact-path removal. A symlink is unlinked, never followed.
  const removePath = (path) => {
    try {
      rmSync(path, { recursive: true, force: true });
    } catch {
      // The failure that triggered cleanup stays the one reported to the caller.
    }
  };
  // Every failure after these paths are known - including reading or validating
  // the cached archive - removes this target's staged outputs and the archive;
  // a previous success is never left behind as a fallback.
  const removeStaged = () => {
    for (const path of [destination, license, archive]) removePath(path);
  };

  let staging;
  try {
    mkdirSync(outputDir, { recursive: true });
    mkdirSync(cacheDir, { recursive: true });

    // A cached archive that cannot be read (directory, directory symlink,
    // permissions) fails the whole stage through the cleanup boundary below.
    const cached = existsSync(archive) ? readFileSync(archive) : null;
    if (cached === null || sha256Hex(cached) !== plan.sha256) {
      removePath(archive);
      log(`downloading ${url}`);
      const response = await fetch(url);
      if (!response.ok) {
        throw new Error(`Node download failed: ${response.status} ${response.statusText}`);
      }
      writeFileSync(archive, Buffer.from(await response.arrayBuffer()));
    }

    const actual = sha256Hex(readFileSync(archive));
    if (actual !== plan.sha256) {
      throw new Error(`Node archive sha256 mismatch: expected ${plan.sha256}, got ${actual}`);
    }

    staging = mkdtempSync(join(outputDir, ".node-stage-"));
    const members = execFileSync("tar", ["-tzf", archive], { encoding: "utf8" })
      .split("\n")
      .map((line) => line.trim())
      .filter(Boolean);
    if (!members.includes(`${plan.top}/bin/node`)) {
      throw new Error(`Node archive did not contain ${plan.top}/bin/node`);
    }
    if (!members.includes(`${plan.top}/${LICENSE_NAME}`)) {
      throw new Error(`Node archive did not contain ${plan.top}/${LICENSE_NAME}`);
    }
    execFileSync(
      "tar",
      [
        "-xzf",
        archive,
        "-C",
        staging,
        "--strip-components=1",
        `${plan.top}/bin/node`,
        `${plan.top}/${LICENSE_NAME}`,
      ],
      { stdio: "pipe" },
    );
    const extracted = join(staging, "bin/node");
    const extractedLicense = join(staging, LICENSE_NAME);
    chmodSync(extracted, 0o755);
    const version = execFileSync(extracted, ["--version"], { encoding: "utf8" });
    parseVersionOutput(version, plan.version);

    // Replacing a running/signed binary in place can invalidate macOS's cached
    // code signature. Rename a verified inode on the destination filesystem.
    renameSync(extracted, destination);
    renameSync(extractedLicense, license);
    pruneCache(cacheDir, plan.archive, `${plan.top.slice(`node-v${plan.version}`.length)}.tar.gz`);

    log(`Node ${plan.version} (${target}) -> ${destination}`);
    return { ...plan, destination, license };
  } catch (error) {
    removeStaged();
    throw error;
  } finally {
    if (staging !== undefined) removePath(staging);
  }
}

function argument(name, fallback) {
  const index = process.argv.indexOf(name);
  return index >= 0 ? process.argv[index + 1] : fallback;
}

async function main() {
  if (process.argv.includes("--help") || process.argv.includes("-h")) {
    console.log(
      "Usage: node fetch-node.mjs [--target <triple>] [--output-dir <dir>] [--cache-dir <dir>] [--base-url <url>] [--manifest <path>] [--print-plan]",
    );
    return;
  }
  const manifest = loadManifest(argument("--manifest", DEFAULT_MANIFEST_PATH));
  const target = argument("--target") || hostTarget();
  if (process.argv.includes("--print-plan")) {
    console.log(JSON.stringify(planFor(manifest, target, argument("--base-url", DEFAULT_BASE_URL)), null, 2));
    return;
  }
  await stage({
    manifest,
    target,
    outputDir: resolve(
      argument("--output-dir", join(desktopRoot, "src-tauri/resources/node")),
    ),
    cacheDir: resolve(argument("--cache-dir", join(desktopRoot, "../../target/node-cache"))),
    baseUrl: argument("--base-url", DEFAULT_BASE_URL),
  });
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await main();
}