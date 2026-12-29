#!/usr/bin/env node
// Stages the pinned Cursor 3.27.22 local-loop module for one desktop target.
// The generated tree, bridge, patches, Node and Deno runtimes are validated
// before and after staging; a cache hit is re-hashed instead of trusted.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  readdirSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, posix, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const DESKTOP = resolve(HERE, "..");
const REPO = resolve(DESKTOP, "../..");

export const CLIENT_VERSION = "3.27.22";
export const NODE_VERSION = "26.14.0";
export const DENO_VERSION = "2.9.8";
export const DEFAULT_SUPPORT_DIR = join(REPO, "support/cursor-local-loop");
export const DEFAULT_RESOURCES_DIR = join(DESKTOP, "src-tauri/resources");
export const DEFAULT_NODE_MANIFEST = join(REPO, "server/node-runtime.json");
export const DEFAULT_DENO_MANIFEST = join(REPO, "server/deno-runtime.json");
export const PACKAGING_FILE = "packaging.json";

// Runtime modules required by bridge/transport.cjs, bridge/storage.cjs and
// bridge/switch.cjs. They are not extractor source patches: extract.mjs never
// applies or lists them.
export const RUNTIME_MODULES = Object.freeze([
  "patches/resources.mjs",
  "patches/storage.mjs",
  "patches/switch.mjs",
]);

export const TARGETS = Object.freeze({
  "aarch64-apple-darwin": "darwin-arm64",
  "x86_64-apple-darwin": "darwin-x64",
  "aarch64-unknown-linux-gnu": "linux-arm64",
  "x86_64-unknown-linux-gnu": "linux-x64",
});

// Every file entrypoint.cjs and index.cjs require at runtime.
export const BRIDGE_FILES = Object.freeze([
  "agent_tools.cjs",
  "background_shells.cjs",
  "client_blobs.cjs",
  "completion_receipts.cjs",
  "desktop_bridge.cjs",
  "entrypoint.cjs",
  "transport.cjs",
  "turn.cjs",
  "inference.cjs",
  "main.cjs",
  "protocol.cjs",
  "run.cjs",
  "send_message_to_agent.cjs",
  "subagent_context.cjs",
  "sessions.cjs",
  "subagents.cjs",
  "storage.cjs",
  "switch.cjs",
]);

const PATCH_PREFIX = "patches/";

export function sha256(contents) {
  return createHash("sha256").update(contents).digest("hex");
}

function sha256File(path) {
  return sha256(readFileSync(path));
}

function fail(message) {
  throw new Error(message);
}

function expect(condition, message) {
  if (!condition) fail(message);
}

export function readJson(path, label) {
  expect(existsSync(path), `${label} is missing: ${path}`);
  try {
    return JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    fail(`${label} is not valid JSON (${path}): ${error.message}`);
  }
}

function isSafeRelative(value) {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    !value.startsWith("/") &&
    !value.includes("\\") &&
    value.split("/").every((part) => part.length > 0 && part !== "." && part !== "..")
  );
}

// All files under one directory, sorted, rejecting symlinks and special files.
export function walkFiles(root, label) {
  expect(existsSync(root), `${label} is missing: ${root}`);
  expect(statSync(root).isDirectory(), `${label} is not a directory: ${root}`);
  const files = [];
  const visit = (directory, prefix) => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
      const absolute = join(directory, entry.name);
      expect(!entry.isSymbolicLink(), `${label} contains a symlink: ${relative}`);
      if (entry.isDirectory()) visit(absolute, relative);
      else if (entry.isFile()) files.push(relative);
      else fail(`${label} contains a non-file entry: ${relative}`);
    }
  };
  visit(root, "");
  return files.sort();
}

function expectHex64(value, label) {
  expect(typeof value === "string" && /^[0-9a-f]{64}$/.test(value), `${label} is not sha256 hex`);
}

function expectFile(path, label) {
  expect(existsSync(path), `${label} is missing: ${path}`);
  expect(lstatSync(path).isFile(), `${label} is not a regular file: ${path}`);
  return path;
}

export function targetLabel(triple) {
  const label = TARGETS[triple];
  expect(label, `unsupported desktop target: ${triple}`);
  return label;
}

export function expectedArchitecture(triple) {
  targetLabel(triple);
  return triple.startsWith("aarch64") ? "aarch64" : "x86_64";
}

// Only 64-bit CPU types are addressable. 0x0000000c (CPU_TYPE_ARM) and
// 0x00000007 (CPU_TYPE_I386) are 32-bit slices and must never map to a target.
const MACHO_CPU = new Map([
  [0x0100000c, "aarch64"],
  [0x01000007, "x86_64"],
]);
const ELF_MACHINE = new Map([
  [183, "aarch64"],
  [62, "x86_64"],
]);

function headerBytes(path, length = 4096) {
  const fd = openSync(path, "r");
  try {
    const buffer = Buffer.alloc(length);
    const read = readSync(fd, buffer, 0, length, 0);
    return buffer.subarray(0, read);
  } finally {
    closeSync(fd);
  }
}

function machoArchs(buffer) {
  const little = buffer.readUInt32LE(0);
  const big = buffer.readUInt32BE(0);
  if (little === 0xfeedfacf) {
    const arch = MACHO_CPU.get(buffer.readUInt32LE(4));
    return arch ? { format: "mach-o", archs: [arch] } : null;
  }
  let offset = 8;
  let count = 0;
  let readCpu;
  if (big === 0xcafebabe) {
    count = buffer.readUInt32BE(4);
    readCpu = (entry) => buffer.readUInt32BE(entry);
  } else if (little === 0xcafebabe) {
    count = buffer.readUInt32LE(4);
    readCpu = (entry) => buffer.readUInt32LE(entry);
  } else {
    return null;
  }
  const archs = [];
  for (let index = 0; index < count; index += 1) {
    const entry = offset + index * 20;
    if (entry + 4 > buffer.length) return null;
    const arch = MACHO_CPU.get(readCpu(entry));
    // Every slice must be a recognized 64-bit architecture; a 32-bit or
    // unknown slice rejects the whole binary.
    if (!arch) return null;
    archs.push(arch);
  }
  return archs.length > 0 ? { format: "mach-o-fat", archs: [...new Set(archs)] } : null;
}

function elfArchs(buffer) {
  if (
    buffer.length < 20 ||
    buffer[0] !== 0x7f ||
    buffer[1] !== 0x45 ||
    buffer[2] !== 0x4c ||
    buffer[3] !== 0x46 ||
    buffer[4] !== 2
  ) {
    return null;
  }
  const little = buffer[5] === 1;
  const machine = little ? buffer.readUInt16LE(18) : buffer.readUInt16BE(18);
  const arch = ELF_MACHINE.get(machine);
  return arch ? { format: "elf", archs: [arch] } : null;
}

export function inspectBinary(path) {
  const header = headerBytes(path);
  const macho = machoArchs(header);
  if (macho) return macho;
  const elf = elfArchs(header);
  if (elf) return elf;
  fail(`unsupported binary format: ${path}`);
}

export function assertBinaryArchitecture(path, triple, label) {
  const expected = expectedArchitecture(triple);
  const inspected = inspectBinary(path);
  expect(
    inspected.archs.every((arch) => arch === expected),
    `${label} architecture ${inspected.archs.join("/")} does not match ${expected} (${triple})`,
  );
  return inspected;
}

export function hostTarget() {
  const version = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const host = /^host: (.+)$/m.exec(version)?.[1];
  expect(host, "cannot read the host target triple from rustc -vV");
  return host;
}

export function probeVersion(executable, expected) {
  let output;
  try {
    output = execFileSync(executable, ["--version"], {
      encoding: "utf8",
      timeout: 10_000,
      stdio: ["ignore", "pipe", "pipe"],
    });
  } catch (error) {
    fail(`cannot run ${executable} --version: ${error.message}`);
  }
  const line = output.split("\n")[0].trim();
  const expectedMajor = /(\d+)\.\d+\.\d+/.exec(expected)?.[1];
  const reported = /v?(\d+)\.\d+\.\d+/.exec(line)?.[1];
  expect(expectedMajor !== undefined, `invalid expected version ${expected}`);
  expect(
    reported === expectedMajor,
    `${executable} reported ${JSON.stringify(line)}, expected ${expectedMajor}.x`,
  );
  return line;
}

function validateGenerated(manifest, generatedDir, triple) {
  expect(manifest.formatVersion === 2, `local-loop manifest formatVersion is ${manifest.formatVersion}`);
  expect(
    typeof manifest.sourceLayout === "string",
    "local-loop manifest has no sourceLayout",
  );
  expect(Array.isArray(manifest.files) && manifest.files.length > 0, "local-loop manifest has no files");
  expect(
    Array.isArray(manifest.sourcePatches) && manifest.sourcePatches.length > 0,
    "local-loop manifest has no source patches",
  );

  const listed = new Set();
  let runtime = false;
  let native = false;
  for (const record of manifest.files) {
    expect(isSafeRelative(record.path), `unsafe local-loop manifest path: ${record.path}`);
    expect(!listed.has(record.path), `duplicate local-loop manifest path: ${record.path}`);
    listed.add(record.path);
    expectHex64(record.sha256, `local-loop asset ${record.path}`);
    if (record.path === "runtime.cjs") runtime = true;
    if (record.path.endsWith(".node")) native = true;
  }
  expect(runtime, "local-loop manifest does not list runtime.cjs");
  expect(native, "local-loop manifest does not list a native .node asset");

  const actual = walkFiles(generatedDir, "generated local-loop assets");
  const expected = [...listed, "manifest.json"].sort();
  const missing = expected.filter((path) => !actual.includes(path));
  const extra = actual.filter((path) => !expected.includes(path));
  expect(
    missing.length === 0 && extra.length === 0,
    `generated local-loop assets do not match the manifest (missing: ${missing.join(", ") || "none"}; extra: ${extra.join(", ") || "none"})`,
  );
  for (const record of manifest.files) {
    const path = join(generatedDir, record.path);
    expectFile(path, `local-loop asset ${record.path}`);
    const contents = readFileSync(path);
    if (record.bytes !== undefined) {
      expect(contents.length === record.bytes, `local-loop asset ${record.path} has the wrong size`);
    }
    expect(sha256(contents) === record.sha256, `local-loop asset ${record.path} hash mismatch`);
    if (record.path.endsWith(".node")) {
      assertBinaryArchitecture(path, triple, `local-loop asset ${record.path}`);
    }
  }
  return { files: actual, nativeFiles: actual.filter((path) => path.endsWith(".node")) };
}

function validateSource({ triple, supportDir }) {
  const generatedDir = join(supportDir, "generated");
  const manifestPath = join(generatedDir, "manifest.json");
  const manifest = readJson(manifestPath, "local-loop manifest");
  const label = targetLabel(triple);

  expect(manifest.clientVersion === CLIENT_VERSION, `local-loop client version is ${manifest.clientVersion}`);
  expect(manifest.target === label, `local-loop target ${manifest.target} does not match ${label}`);

  const extractorPath = join(supportDir, "extract.mjs");
  expectFile(extractorPath, "local-loop extractor");
  expectHex64(manifest.extractor?.sha256, "local-loop extractor hash");
  expect(
    sha256File(extractorPath) === manifest.extractor.sha256,
    "extract.mjs does not match the generated manifest",
  );

  const patchPaths = [];
  for (const patch of manifest.sourcePatches) {
    expect(isSafeRelative(patch.path), `unsafe source patch path: ${patch.path}`);
    expect(patch.path.startsWith(PATCH_PREFIX), `source patch is outside ${PATCH_PREFIX}: ${patch.path}`);
    const path = join(supportDir, patch.path);
    expectFile(path, `source patch ${patch.path}`);
    expect(sha256File(path) === patch.sha256, `source patch ${patch.path} hash mismatch`);
    patchPaths.push(patch.path);
  }

  const generated = validateGenerated(manifest, generatedDir, triple);

  const bridgeDir = join(supportDir, "bridge");
  const bridgeFiles = walkFiles(bridgeDir, "local-loop bridge").filter(
    (path) => path.endsWith(".cjs") && !path.endsWith(".test.cjs"),
  );
  const missingBridge = BRIDGE_FILES.filter((path) => !bridgeFiles.includes(path));
  expect(
    missingBridge.length === 0,
    `local-loop bridge is missing ${missingBridge.join(", ")}`,
  );
  const extraBridge = bridgeFiles.filter((path) => !BRIDGE_FILES.includes(path));
  expect(
    extraBridge.length === 0,
    `local-loop bridge contains unexpected .cjs files: ${extraBridge.join(", ")}`,
  );
  for (const relative of RUNTIME_MODULES) {
    expectFile(join(supportDir, relative), `local-loop runtime module ${relative}`);
  }
  expectFile(join(supportDir, "index.cjs"), "local-loop index.cjs");

  return {
    manifest,
    manifestBytes: readFileSync(manifestPath),
    generatedFiles: generated.files,
    nativeFiles: generated.nativeFiles,
    bridgeFiles,
    patchPaths,
    runtimeModules: [...RUNTIME_MODULES],
    supportDir,
  };
}

function runtimeManifest(path, label, executable) {
  const manifest = readJson(path, `${label} manifest`);
  expect(manifest.version === executable.version, `${label} version is ${manifest.version}`);
  expect(manifest.targets && typeof manifest.targets === "object", `${label} manifest has no targets`);
  return manifest;
}

export function validateRuntimes({
  triple,
  resourcesDir,
  nodeManifestPath = DEFAULT_NODE_MANIFEST,
  denoManifestPath = DEFAULT_DENO_MANIFEST,
  hostTriple,
}) {
  const nodeManifest = runtimeManifest(nodeManifestPath, "Node", { version: NODE_VERSION });
  const nodeAsset = nodeManifest.targets[triple];
  expect(nodeAsset, `Node manifest has no target ${triple}`);
  expect(typeof nodeAsset.archive === "string", `Node asset ${triple} has no archive`);
  expectHex64(nodeAsset.sha256, `Node asset ${triple}`);

  const denoManifest = runtimeManifest(denoManifestPath, "Deno", { version: DENO_VERSION });
  const denoSha = denoManifest.targets[triple];
  expect(typeof denoSha === "string", `Deno manifest has no target ${triple}`);
  expectHex64(denoSha, `Deno asset ${triple}`);

  const nodeExecutable = expectFile(
    join(resourcesDir, "node", "cursor-byok-node"),
    "staged Node runtime",
  );
  const nodeLicense = expectFile(join(resourcesDir, "node", "LICENSE"), "staged Node license");
  const denoExecutable = expectFile(
    join(resourcesDir, "deno", "deno"),
    "staged Deno runtime",
  );
  const denoLicense = expectFile(join(resourcesDir, "deno-LICENSE"), "staged Deno license");

  assertBinaryArchitecture(nodeExecutable, triple, "staged Node runtime");
  assertBinaryArchitecture(denoExecutable, triple, "staged Deno runtime");
  if (hostTriple === triple) {
    probeVersion(nodeExecutable, `v${NODE_VERSION}`);
    probeVersion(denoExecutable, `deno ${DENO_VERSION}`);
  }

  return {
    node: {
      version: NODE_VERSION,
      archive: nodeAsset.archive,
      archiveSha256: nodeAsset.sha256,
      executableSha256: sha256File(nodeExecutable),
      licenseSha256: sha256File(nodeLicense),
    },
    deno: {
      version: DENO_VERSION,
      archiveSha256: denoSha,
      executableSha256: sha256File(denoExecutable),
      licenseSha256: sha256File(denoLicense),
    },
  };
}

function recordsFor(supportDir, paths) {
  return paths
    .map((path) => {
      const contents = readFileSync(join(supportDir, path));
      return { path, bytes: contents.length, sha256: sha256(contents) };
    })
    .sort((left, right) => left.path.localeCompare(right.path));
}

export function buildPackaging({ source, runtimes, triple, extractorSha256 }) {
  const localLoopFiles = [
    ...source.generatedFiles.map((path) => `generated/${path}`),
    ...source.bridgeFiles.map((path) => `bridge/${path}`),
    ...source.patchPaths,
    ...source.runtimeModules,
    "index.cjs",
  ].sort();
  return {
    formatVersion: 1,
    clientVersion: CLIENT_VERSION,
    target: targetLabel(triple),
    targetTriple: triple,
    node: runtimes.node,
    deno: runtimes.deno,
    extractorSha256,
    localLoop: {
      manifestSha256: sha256(source.manifestBytes),
      files: recordsFor(source.supportDir, localLoopFiles),
    },
  };
}

function verifyManifestTree(assetsDir, manifest, triple) {
  const generatedDir = join(assetsDir, "generated");
  expect(manifest.clientVersion === CLIENT_VERSION, `staged client version is ${manifest.clientVersion}`);
  expect(Array.isArray(manifest.sourcePatches) && manifest.sourcePatches.length > 0, "staged manifest has no source patches");

  const generated = validateGenerated(manifest, generatedDir, triple);
  const manifestPatches = manifest.sourcePatches.map((patch) => patch.path);
  for (const patch of manifest.sourcePatches) {
    expect(isSafeRelative(patch.path), ` unsafe source patch path: ${patch.path}`);
    const path = join(assetsDir, patch.path);
    expectFile(path, `staged source patch ${patch.path}`);
    expect(sha256File(path) === patch.sha256, `staged source patch ${patch.path} hash mismatch`);
  }
  for (const relative of RUNTIME_MODULES) {
    expect(!manifestPatches.includes(relative), `source patch ${relative} is also a runtime module`);
    expectFile(join(assetsDir, relative), `staged runtime module ${relative}`);
  }
  const actualPatches = walkFiles(join(assetsDir, "patches"), "staged local-loop patches").map(
    (path) => `${PATCH_PREFIX}${path}`,
  );
  const expectedPatches = [...manifestPatches, ...RUNTIME_MODULES].sort();
  const missingPatches = expectedPatches.filter((path) => !actualPatches.includes(path));
  const extraPatches = actualPatches.filter((path) => !expectedPatches.includes(path));
  expect(
    missingPatches.length === 0 && extraPatches.length === 0,
    `staged patches do not match the runtime module and source patch set (missing: ${missingPatches.join(", ") || "none"}; extra: ${extraPatches.join(", ") || "none"})`,
  );

  const bridgeFiles = walkFiles(join(assetsDir, "bridge"), "staged local-loop bridge").filter(
    (path) => path.endsWith(".cjs") && !path.endsWith(".test.cjs"),
  );
  const missingBridge = BRIDGE_FILES.filter((path) => !bridgeFiles.includes(path));
  const extraBridge = bridgeFiles.filter((path) => !BRIDGE_FILES.includes(path));
  expect(
    missingBridge.length === 0 && extraBridge.length === 0,
    `staged bridge does not match the allowlist (missing: ${missingBridge.join(", ") || "none"}; extra: ${extraBridge.join(", ") || "none"})`,
  );
  expectFile(join(assetsDir, "index.cjs"), "staged index.cjs");
  return generated;
}

export function expectedLocalLoopFiles(manifest) {
  const expected = [
    ...manifest.files.map((record) => `generated/${record.path}`),
    "generated/manifest.json",
    ...manifest.sourcePatches.map((patch) => patch.path),
    ...RUNTIME_MODULES,
    "index.cjs",
    ...BRIDGE_FILES.map((file) => `bridge/${file}`),
  ].sort();
  expect(
    new Set(expected).size === expected.length,
    "local-loop manifest and runtime allowlist contain a duplicate path",
  );
  return expected;
}

// Validates the packaging record against the exact asset set and repository
// sources. Release verification uses "tracked" because generated/ is an
// extraction output and is not present in a fresh release-verifier checkout;
// every repository-owned bridge, patch and entrypoint is still source-checked.
export function verifyPackagingFiles({
  assetsDir,
  packaging,
  manifest,
  triple,
  supportDir,
  label,
  sourceMode = "all",
}) {
  expect(packaging.formatVersion === 1, `packaging formatVersion is ${packaging.formatVersion}`);
  expect(packaging.clientVersion === CLIENT_VERSION, `packaging client version is ${packaging.clientVersion}`);
  expect(packaging.node?.version === NODE_VERSION, `packaging Node version is ${packaging.node?.version}`);
  expect(packaging.deno?.version === DENO_VERSION, `packaging Deno version is ${packaging.deno?.version}`);
  expectHex64(packaging.extractorSha256, "packaging extractor hash");
  expectHex64(packaging.localLoop?.manifestSha256, "packaging manifest hash");
  expect(Array.isArray(packaging.localLoop?.files), "packaging localLoop.files is not an array");
  expect(sourceMode === "all" || sourceMode === "tracked", `unknown source verification mode: ${sourceMode}`);
  expect(typeof supportDir === "string", "trusted local-loop source directory is missing");

  const expected = expectedLocalLoopFiles(manifest);
  const actual = walkFiles(assetsDir, `${label} local-loop assets`).filter(
    (path) => path !== PACKAGING_FILE,
  );
  const missingActual = expected.filter((path) => !actual.includes(path));
  const extraActual = actual.filter((path) => !expected.includes(path));
  expect(
    missingActual.length === 0 && extraActual.length === 0,
    `${label} local-loop assets do not match the exact allowlist (missing: ${missingActual.join(", ") || "none"}; extra: ${extraActual.join(", ") || "none"})`,
  );

  const records = packaging.localLoop.files;
  const pathIdentities = new Map();
  const contentIdentities = new Map();
  const caseInsensitive = targetLabel(triple).startsWith("darwin-");
  for (const record of records) {
    expect(isSafeRelative(record.path), `unsafe packaging path: ${record.path}`);
    expectHex64(record.sha256, `packaging asset ${record.path}`);
    const normalized = posix.normalize(record.path);
    const identity = caseInsensitive ? normalized.normalize("NFD").toLowerCase() : normalized;
    if (pathIdentities.has(identity)) {
      const first = pathIdentities.get(identity);
      const kind = first === record.path ? "duplicate" : "conflicting";
      fail(`${kind} packaging path identity: ${first} and ${record.path}`);
    }
    pathIdentities.set(identity, record.path);

    const contentIdentity = `${record.bytes}:${record.sha256}`;
    if (contentIdentities.has(contentIdentity)) {
      fail(
        `duplicate packaging content identity: ${contentIdentities.get(contentIdentity)} and ${record.path}`,
      );
    }
    contentIdentities.set(contentIdentity, record.path);
  }

  const listed = records.map((record) => record.path);
  const missing = expected.filter((path) => !listed.includes(path));
  const extra = listed.filter((path) => !expected.includes(path));
  expect(
    records.length === expected.length && missing.length === 0 && extra.length === 0,
    `${label} packaging records do not match the exact allowlist (expected: ${expected.length}; actual: ${records.length}; missing: ${missing.join(", ") || "none"}; extra: ${extra.join(", ") || "none"})`,
  );

  for (const record of records) {
    const contents = readFileSync(expectFile(join(assetsDir, record.path), `${label} asset ${record.path}`));
    expect(contents.length === record.bytes, `${label} asset ${record.path} has the wrong size`);
    expect(sha256(contents) === record.sha256, `${label} asset ${record.path} hash mismatch`);
    if (sourceMode === "all" || !record.path.startsWith("generated/")) {
      const source = readFileSync(
        expectFile(join(supportDir, record.path), `trusted local-loop source ${record.path}`),
      );
      expect(
        contents.length === source.length &&
          record.bytes === source.length &&
          record.sha256 === sha256(source) &&
          contents.equals(source),
        `${label} asset ${record.path} bytes/SHA do not match support/cursor-local-loop source`,
      );
    }
  }
  expect(
    sha256File(join(assetsDir, "generated/manifest.json")) === packaging.localLoop.manifestSha256,
    `${label} manifest hash does not match packaging.json`,
  );
}

export function verifyStaged({
  assetsDir,
  triple,
  resourcesDir,
  supportDir = DEFAULT_SUPPORT_DIR,
  nodeManifestPath = DEFAULT_NODE_MANIFEST,
  denoManifestPath = DEFAULT_DENO_MANIFEST,
  hostTriple,
}) {
  const packagingPath = join(assetsDir, PACKAGING_FILE);
  expectFile(packagingPath, "local-loop packaging record");
  const packaging = readJson(packagingPath, "local-loop packaging record");
  expect(packaging.targetTriple === triple, `packaging target ${packaging.targetTriple} does not match ${triple}`);
  expect(packaging.target === targetLabel(triple), `packaging label ${packaging.target} does not match ${targetLabel(triple)}`);

  const manifestPath = join(assetsDir, "generated/manifest.json");
  expectFile(manifestPath, "staged local-loop manifest");
  const manifest = readJson(manifestPath, "staged local-loop manifest");
  expect(manifest.target === packaging.target, "staged manifest target does not match packaging.json");
  const generated = verifyManifestTree(assetsDir, manifest, triple);
  expect(
    sha256(readFileSync(manifestPath)) === packaging.localLoop.manifestSha256,
    "staged manifest hash does not match packaging.json",
  );
  verifyPackagingFiles({
    assetsDir,
    packaging,
    manifest,
    triple,
    supportDir,
    label: "staged",
  });

  const runtimes = validateRuntimes({
    triple,
    resourcesDir,
    nodeManifestPath,
    denoManifestPath,
    hostTriple,
  });
  expect(
    runtimes.node.executableSha256 === packaging.node.executableSha256,
    "staged Node runtime hash does not match packaging.json",
  );
  expect(
    runtimes.node.licenseSha256 === packaging.node.licenseSha256,
    "staged Node license hash does not match packaging.json",
  );
  expect(
    runtimes.deno.executableSha256 === packaging.deno.executableSha256,
    "staged Deno runtime hash does not match packaging.json",
  );
  expect(
    runtimes.deno.licenseSha256 === packaging.deno.licenseSha256,
    "staged Deno license hash does not match packaging.json",
  );
  expect(
    runtimes.node.archiveSha256 === packaging.node.archiveSha256,
    "packaging Node archive hash does not match server/node-runtime.json",
  );
  expect(
    runtimes.deno.archiveSha256 === packaging.deno.archiveSha256,
    "packaging Deno archive hash does not match server/deno-runtime.json",
  );
  expect(
    manifest.extractor?.sha256 === packaging.extractorSha256,
    "staged manifest extractor hash does not match packaging.json",
  );
  expect(
    sha256File(join(supportDir, "extract.mjs")) === packaging.extractorSha256,
    "packaging extractor hash does not match support/cursor-local-loop/extract.mjs",
  );

  return {
    target: packaging.target,
    targetTriple: packaging.targetTriple,
    clientVersion: packaging.clientVersion,
    nodeVersion: packaging.node.version,
    denoVersion: packaging.deno.version,
    files: packaging.localLoop.files.length,
    bridgeFiles: BRIDGE_FILES.length,
    nativeFiles: generated.nativeFiles,
  };
}

export function stage({
  triple,
  supportDir = DEFAULT_SUPPORT_DIR,
  resourcesDir = DEFAULT_RESOURCES_DIR,
  nodeManifestPath = DEFAULT_NODE_MANIFEST,
  denoManifestPath = DEFAULT_DENO_MANIFEST,
  hostTriple = hostTarget(),
  log = console.log,
}) {
  const label = targetLabel(triple);
  const source = validateSource({ triple, supportDir });
  const runtimes = validateRuntimes({
    triple,
    resourcesDir,
    nodeManifestPath,
    denoManifestPath,
    hostTriple,
  });
  const extractorSha256 = sha256File(join(supportDir, "extract.mjs"));
  const packaging = buildPackaging({ source, runtimes, triple, extractorSha256 });

  const assetsDir = join(resourcesDir, "local-loop");
  const temporary = join(resourcesDir, `.local-loop-${process.pid}-${Date.now()}`);
  mkdirSync(temporary, { recursive: true });
  try {
    for (const record of packaging.localLoop.files) {
      const destination = join(temporary, record.path);
      mkdirSync(dirname(destination), { recursive: true });
      cpSync(join(supportDir, record.path), destination);
    }
    writeFileSync(join(temporary, PACKAGING_FILE), `${JSON.stringify(packaging, null, 2)}\n`);
    verifyStaged({
      assetsDir: temporary,
      triple,
      resourcesDir,
      supportDir,
      nodeManifestPath,
      denoManifestPath,
      hostTriple,
    });
    rmSync(assetsDir, { recursive: true, force: true });
    renameSync(temporary, assetsDir);
  } catch (error) {
    rmSync(temporary, { recursive: true, force: true });
    throw error;
  }

  const summary = verifyStaged({
    assetsDir,
    triple,
    resourcesDir,
    supportDir,
    nodeManifestPath,
    denoManifestPath,
    hostTriple,
  });
  log(
    `local-loop ${label} -> ${assetsDir} (${summary.files} files, ${summary.nativeFiles.length} native)`,
  );
  return summary;
}

function argument(name, fallback) {
  const index = process.argv.indexOf(name);
  return index >= 0 ? process.argv[index + 1] : fallback;
}

function main() {
  if (process.argv.includes("--help") || process.argv.includes("-h")) {
    console.log(
      "Usage: node fetch-local-loop-assets.mjs [--target <triple>] [--support-dir <dir>] [--resources-dir <dir>] [--node-manifest <path>] [--deno-manifest <path>] [--verify] [--print-plan]",
    );
    return;
  }
  const triple = argument("--target") || hostTarget();
  const options = {
    triple,
    supportDir: resolve(argument("--support-dir", DEFAULT_SUPPORT_DIR)),
    resourcesDir: resolve(argument("--resources-dir", DEFAULT_RESOURCES_DIR)),
    nodeManifestPath: resolve(argument("--node-manifest", DEFAULT_NODE_MANIFEST)),
    denoManifestPath: resolve(argument("--deno-manifest", DEFAULT_DENO_MANIFEST)),
  };
  if (process.argv.includes("--print-plan")) {
    console.log(
      JSON.stringify(
        {
          target: triple,
          label: targetLabel(triple),
          supportDir: options.supportDir,
          resourcesDir: options.resourcesDir,
          assetsDir: join(options.resourcesDir, "local-loop"),
        },
        null,
        2,
      ),
    );
    return;
  }
  if (process.argv.includes("--verify")) {
    const summary = verifyStaged({
      assetsDir: join(options.resourcesDir, "local-loop"),
      ...options,
      hostTriple: hostTarget(),
    });
    console.log(JSON.stringify(summary, null, 2));
    return;
  }
  stage(options);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
