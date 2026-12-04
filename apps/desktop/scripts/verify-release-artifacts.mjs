#!/usr/bin/env node
// Verifies one packaged desktop artifact against the staged asset manifest and
// the repository's trusted pins. macOS accepts only an .app.zip containing one
// .app; Linux accepts only a .deb.
import { execFileSync } from "node:child_process";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import {
  BRIDGE_FILES,
  RUNTIME_MODULES,
  assertBinaryArchitecture,
  readJson,
  sha256,
  targetLabel,
  verifyPackagingFiles,
} from "./fetch-local-loop-assets.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = resolve(HERE, "../../..");

export const CLIENT_VERSION = "3.27.22";
export const NODE_VERSION = "26.14.0";
export const DENO_VERSION = "2.9.8";
const LOCAL_LOOP_REQUIRED = Object.freeze([
  "index.cjs",
  "generated/manifest.json",
  "generated/runtime.cjs",
  "patches/serve_run.mjs",
  ...RUNTIME_MODULES,
  ...BRIDGE_FILES.map((file) => `bridge/${file}`),
]);
const REQUIRED_RESOURCES = Object.freeze([
  ...LOCAL_LOOP_REQUIRED.map((file) => `local-loop/${file}`),
  "local-loop/packaging.json",
  "node/cursor-byok-node",
  "node/LICENSE",
  "deno/deno",
  "licenses/deno-LICENSE",
  "licenses/node-LICENSE",
  "licenses/local-loop-THIRD_PARTY_NOTICES.txt",
]);
const FORBIDDEN = [
  /\.dmg$/i,
  /\.appimage$/i,
  /\.rpm$/i,
  /\.exe$/i,
  /\.msi$/i,
  /(^|\/)nsis(\/|$)/i,
  /(^|\/)dockerfile$/i,
  /(^|\/)\.dockerignore$/i,
];

function fail(message) {
  throw new Error(message);
}

function expect(condition, message) {
  if (!condition) fail(message);
}

function expectHex64(value, label) {
  expect(typeof value === "string" && /^[0-9a-f]{64}$/.test(value), `${label} is not sha256 hex`);
}

function isSafePath(value) {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    !value.startsWith("/") &&
    !value.includes("\\") &&
    value.split("/").every((part) => part.length > 0 && part !== "." && part !== "..")
  );
}

export function walk(root) {
  const files = [];
  const visit = (directory, prefix) => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
      const absolute = join(directory, entry.name);
      expect(!entry.isSymbolicLink(), `packaged tree contains a symlink: ${relative}`);
      if (entry.isDirectory()) visit(absolute, relative);
      else if (entry.isFile()) files.push(relative);
      else fail(`packaged tree contains a non-file entry: ${relative}`);
    }
  };
  visit(root, "");
  return files.sort();
}

function expectExecutable(path, label) {
  expect(existsSync(path), `${label} is missing: ${path}`);
  expect((statSync(path).mode & 0o111) !== 0, `${label} is not executable: ${path}`);
}

function expectExact(root, expected, label) {
  expect(existsSync(root), `${label} is missing: ${root}`);
  const actual = walk(root).sort();
  const wanted = [...expected].sort();
  const missing = wanted.filter((path) => !actual.includes(path));
  const extra = actual.filter((path) => !wanted.includes(path));
  expect(
    missing.length === 0 && extra.length === 0,
    `${label} does not match its allowlist (missing: ${missing.join(", ") || "none"}; extra: ${extra.join(", ") || "none"})`,
  );
}

export function loadContract(repoRoot = REPO) {
  const config = readJson(join(repoRoot, "apps/desktop/src-tauri/tauri.conf.json"), "Tauri config");
  const cargo = readFileSync(join(repoRoot, "apps/desktop/src-tauri/Cargo.toml"), "utf8");
  const executable = /^name\s*=\s*"([^"]+)"/m.exec(cargo)?.[1];
  expect(executable, "cannot read the desktop package name from Cargo.toml");
  return {
    productName: config.productName,
    identifier: config.identifier,
    version: config.version,
    executable,
    nodeManifest: readJson(join(repoRoot, "server/node-runtime.json"), "Node manifest"),
    denoManifest: readJson(join(repoRoot, "server/deno-runtime.json"), "Deno manifest"),
    extractorSha256: sha256(readFileSync(join(repoRoot, "support/cursor-local-loop/extract.mjs"))),
    supportDir: join(repoRoot, "support/cursor-local-loop"),
  };
}

function checkProvenance(packaging, triple, contract) {
  const node = contract.nodeManifest.targets?.[triple];
  const deno = contract.denoManifest.targets?.[triple];
  expect(node, `Node manifest has no target ${triple}`);
  expect(deno, `Deno manifest has no target ${triple}`);
  expect(packaging.node?.version === contract.nodeManifest.version, `packaging Node version is ${packaging.node?.version}`);
  expect(packaging.deno?.version === contract.denoManifest.version, `packaging Deno version is ${packaging.deno?.version}`);
  expect(
    packaging.node?.archiveSha256 === node.sha256,
    "packaging Node archive hash does not match server/node-runtime.json",
  );
  expect(
    packaging.deno?.archiveSha256 === deno,
    "packaging Deno archive hash does not match server/deno-runtime.json",
  );
  expect(
    packaging.extractorSha256 === contract.extractorSha256,
    "packaging extractor hash does not match support/cursor-local-loop/extract.mjs",
  );
}

function verifyLocalLoop(resourceRoot, packaging, triple, supportDir) {
  const assetsDir = join(resourceRoot, "local-loop");
  const manifest = readJson(join(assetsDir, "generated/manifest.json"), "packaged local-loop manifest");
  expect(manifest.formatVersion === 2, `packaged manifest formatVersion is ${manifest.formatVersion}`);
  expect(manifest.clientVersion === CLIENT_VERSION, `packaged client version is ${manifest.clientVersion}`);
  expect(manifest.target === packaging.target, "packaged manifest target does not match packaging.json");
  expect(Array.isArray(manifest.files) && manifest.files.length > 0, "packaged manifest has no files");
  expect(Array.isArray(manifest.sourcePatches) && manifest.sourcePatches.length > 0, "packaged manifest has no source patches");

  const generated = walk(join(assetsDir, "generated"));
  const expectedGenerated = [...manifest.files.map((record) => record.path), "manifest.json"].sort();
  const missing = expectedGenerated.filter((path) => !generated.includes(path));
  const extra = generated.filter((path) => !expectedGenerated.includes(path));
  expect(
    missing.length === 0 && extra.length === 0,
    `packaged generated assets do not match the manifest (missing: ${missing.join(", ") || "none"}; extra: ${extra.join(", ") || "none"})`,
  );

  let native = 0;
  for (const record of manifest.files) {
    expect(isSafePath(record.path), `unsafe packaged manifest path: ${record.path}`);
    expectHex64(record.sha256, `packaged asset ${record.path}`);
    const path = join(assetsDir, "generated", record.path);
    const contents = readFileSync(path);
    if (record.bytes !== undefined) {
      expect(contents.length === record.bytes, `packaged asset ${record.path} has the wrong size`);
    }
    expect(sha256(contents) === record.sha256, `packaged asset ${record.path} hash mismatch`);
    if (record.path.endsWith(".node")) {
      native += 1;
      assertBinaryArchitecture(path, triple, `packaged asset ${record.path}`);
    }
  }
  expect(native > 0, "packaged local-loop has no native .node asset");
  expect(
    sha256(readFileSync(join(assetsDir, "generated/manifest.json"))) === packaging.localLoop.manifestSha256,
    "packaged manifest hash does not match packaging.json",
  );

  for (const patch of manifest.sourcePatches) {
    expect(isSafePath(patch.path), `unsafe packaged patch path: ${patch.path}`);
    const path = join(assetsDir, patch.path);
    expect(existsSync(path), `packaged source patch is missing: ${patch.path}`);
    expect(sha256(readFileSync(path)) === patch.sha256, `packaged source patch ${patch.path} hash mismatch`);
  }

  const manifestPatches = manifest.sourcePatches.map((patch) => patch.path);
  for (const relative of RUNTIME_MODULES) {
    expect(!manifestPatches.includes(relative), `source patch ${relative} is also a runtime module`);
    expect(existsSync(join(assetsDir, relative)), `packaged runtime module is missing: ${relative}`);
  }
  const actualPatches = walk(join(assetsDir, "patches")).map((path) => `patches/${path}`);
  const expectedPatches = [...manifestPatches, ...RUNTIME_MODULES].sort();
  const missingPatches = expectedPatches.filter((path) => !actualPatches.includes(path));
  const extraPatches = actualPatches.filter((path) => !expectedPatches.includes(path));
  expect(
    missingPatches.length === 0 && extraPatches.length === 0,
    `packaged patches do not match the runtime module and source patch set (missing: ${missingPatches.join(", ") || "none"}; extra: ${extraPatches.join(", ") || "none"})`,
  );

  const actualBridge = walk(join(assetsDir, "bridge")).filter(
    (path) => path.endsWith(".cjs") && !path.endsWith(".test.cjs"),
  );
  const missingBridge = BRIDGE_FILES.filter((path) => !actualBridge.includes(path));
  const extraBridge = actualBridge.filter((path) => !BRIDGE_FILES.includes(path));
  expect(
    missingBridge.length === 0 && extraBridge.length === 0,
    `packaged bridge does not match the allowlist (missing: ${missingBridge.join(", ") || "none"}; extra: ${extraBridge.join(", ") || "none"})`,
  );

  verifyPackagingFiles({
    assetsDir,
    packaging,
    manifest,
    triple,
    supportDir,
    label: "packaged",
    sourceMode: "tracked",
  });
  return { manifest, native };
}

function parseInfoPlist(xml, path) {
  const values = {};
  for (const key of [
    "CFBundleIdentifier",
    "CFBundleName",
    "CFBundleShortVersionString",
    "CFBundleVersion",
    "CFBundleExecutable",
  ]) {
    const match = new RegExp(`<key>${key}</key>\\s*<string>([^<]*)</string>`).exec(xml);
    expect(match, `Info.plist is missing ${key}: ${path}`);
    values[key] = match[1].replaceAll("&amp;", "&").replaceAll("&lt;", "<").replaceAll("&gt;", ">");
  }
  return values;
}

function verifyMacMetadata(appRoot, contract, triple) {
  const plistPath = join(appRoot, "Contents/Info.plist");
  const plist = parseInfoPlist(readFileSync(plistPath, "utf8"), plistPath);
  expect(plist.CFBundleIdentifier === contract.identifier, `Info.plist bundle id is ${plist.CFBundleIdentifier}`);
  expect(plist.CFBundleName === contract.productName, `Info.plist bundle name is ${plist.CFBundleName}`);
  expect(
    plist.CFBundleShortVersionString === contract.version && plist.CFBundleVersion === contract.version,
    `Info.plist version is ${plist.CFBundleShortVersionString}/${plist.CFBundleVersion}`,
  );
  expect(plist.CFBundleExecutable === contract.executable, `Info.plist executable is ${plist.CFBundleExecutable}`);
  const macos = join(appRoot, "Contents/MacOS");
  expectExact(macos, [contract.executable], "Contents/MacOS");
  expectExecutable(join(macos, contract.executable), "packaged main binary");
  assertBinaryArchitecture(join(macos, contract.executable), triple, "packaged main binary");
}

function parseControl(text, path) {
  const fields = {};
  for (const line of text.split(/\r?\n/)) {
    const match = /^([A-Za-z][A-Za-z0-9-]*):\s*(.*)$/.exec(line);
    if (match) fields[match[1].toLowerCase()] = match[2].trim();
  }
  expect(fields.package, `deb control is missing Package: ${path}`);
  expect(fields.version, `deb control is missing Version: ${path}`);
  expect(fields.architecture, `deb control is missing Architecture: ${path}`);
  return fields;
}

function expectedDebPackage(contract) {
  return contract.productName.toLowerCase().replace(/[^a-z0-9+.-]+/g, "-");
}

function expectedDebArchitecture(triple) {
  return triple.startsWith("aarch64") ? "arm64" : "amd64";
}

export function verifyTree({ root, resourceRoot, triple, contract, kind, appRoot, debControl }) {
  const label = targetLabel(triple);
  const packaging = readJson(join(resourceRoot, "local-loop/packaging.json"), "packaging.json");
  expect(packaging.formatVersion === 1, `packaging formatVersion is ${packaging.formatVersion}`);
  expect(packaging.clientVersion === CLIENT_VERSION, `packaging client version is ${packaging.clientVersion}`);
  expect(packaging.targetTriple === triple, `packaging target ${packaging.targetTriple} does not match ${triple}`);
  expect(packaging.target === label, `packaging label ${packaging.target} does not match ${label}`);
  checkProvenance(packaging, triple, contract);

  const localLoop = verifyLocalLoop(resourceRoot, packaging, triple, contract.supportDir);
  expect(
    localLoop.manifest.extractor?.sha256 === contract.extractorSha256,
    "packaged manifest extractor hash does not match support/cursor-local-loop/extract.mjs",
  );

  for (const relative of REQUIRED_RESOURCES) {
    expect(existsSync(join(resourceRoot, relative)), `packaged resource is missing: ${relative}`);
  }
  expectExact(join(resourceRoot, "node"), ["cursor-byok-node", "LICENSE"], "node resource directory");
  expectExact(join(resourceRoot, "deno"), ["deno"], "deno resource directory");
  expectExact(
    join(resourceRoot, "licenses"),
    ["deno-LICENSE", "node-LICENSE", "local-loop-THIRD_PARTY_NOTICES.txt"],
    "license directory",
  );

  const nodeExecutable = join(resourceRoot, "node/cursor-byok-node");
  const denoExecutable = join(resourceRoot, "deno/deno");
  expectExecutable(nodeExecutable, "packaged Node runtime");
  expectExecutable(denoExecutable, "packaged Deno runtime");
  assertBinaryArchitecture(nodeExecutable, triple, "packaged Node runtime");
  assertBinaryArchitecture(denoExecutable, triple, "packaged Deno runtime");

  const hashes = [
    [nodeExecutable, packaging.node.executableSha256, "Node runtime"],
    [join(resourceRoot, "node/LICENSE"), packaging.node.licenseSha256, "Node license"],
    [join(resourceRoot, "licenses/node-LICENSE"), packaging.node.licenseSha256, "installed Node license"],
    [denoExecutable, packaging.deno.executableSha256, "Deno runtime"],
    [join(resourceRoot, "licenses/deno-LICENSE"), packaging.deno.licenseSha256, "installed Deno license"],
  ];
  for (const [path, expected, labelText] of hashes) {
    expectHex64(expected, labelText);
    expect(sha256(readFileSync(path)) === expected, `${labelText} hash mismatch`);
  }
  const notices = packaging.localLoop.files.find(
    (record) => record.path === "generated/THIRD_PARTY_NOTICES.txt",
  );
  expect(notices, "packaging.json does not list THIRD_PARTY_NOTICES.txt");
  expect(
    sha256(readFileSync(join(resourceRoot, "licenses/local-loop-THIRD_PARTY_NOTICES.txt"))) === notices.sha256,
    "installed local-loop notice hash mismatch",
  );

  const files = walk(root);
  for (const path of files) {
    expect(!FORBIDDEN.some((pattern) => pattern.test(path)), `packaged artifact contains a forbidden file: ${path}`);
  }
  for (const path of ["usr/bin/node", "usr/bin/deno"]) {
    expect(!files.includes(path), `packaged artifact installs ${path}`);
  }

  let metadata = null;
  if (kind === "zip") {
    expect(appRoot, "zip app root is missing");
    verifyMacMetadata(appRoot, contract, triple);
    metadata = { bundleIdentifier: contract.identifier, version: contract.version };
  } else if (kind === "deb") {
    expect(debControl, "deb control is missing");
    const control = debControl;
    expect(control.package === expectedDebPackage(contract), `deb Package is ${control.package}`);
    expect(control.version === contract.version, `deb Version is ${control.version}`);
    expect(
      control.architecture === expectedDebArchitecture(triple),
      `deb Architecture is ${control.architecture}`,
    );
    metadata = control;
  }

  return {
    target: packaging.target,
    targetTriple: packaging.targetTriple,
    clientVersion: packaging.clientVersion,
    nodeVersion: packaging.node.version,
    denoVersion: packaging.deno.version,
    localLoopFiles: packaging.localLoop.files.length,
    nativeFiles: localLoop.native,
    files: files.length,
    metadata,
  };
}

function extractZip({ artifact, temporary, run }) {
  const entries = run("unzip", ["-Z1", artifact], { encoding: "utf8" })
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
  expect(entries.length > 0, `zip is empty: ${artifact}`);
  const top = new Set();
  for (const entry of entries) {
    const normalized = entry.endsWith("/") ? entry.slice(0, -1) : entry;
    expect(isSafePath(normalized), `zip contains an unsafe path: ${entry}`);
    top.add(normalized.split("/")[0]);
  }
  expect(top.size === 1, `zip must contain exactly one top-level directory, found: ${[...top].join(", ")}`);
  const [directory] = [...top];
  expect(directory.endsWith(".app"), `zip top-level entry is not an .app: ${directory}`);
  const apps = new Set(
    entries.map((entry) => entry.split("/").find((part) => part.endsWith(".app"))).filter(Boolean),
  );
  expect(apps.size === 1, `zip contains multiple .app bundles: ${[...apps].join(", ")}`);

  run("unzip", ["-q", artifact, "-d", temporary]);
  return { extractRoot: temporary, appRoot: join(temporary, directory) };
}

function debDataMember(members) {
  const member = members.find((name) => /^data\.tar\.(gz|zst|xz)$/.test(name));
  expect(member, `deb has no data.tar.gz/zst/xz member (found: ${members.join(", ")})`);
  return member;
}

function tarFlags(member) {
  if (member.endsWith(".gz")) return ["-xzf"];
  if (member.endsWith(".zst")) return ["--zstd", "-xf"];
  return ["-xJf"];
}

function extractDeb({ artifact, temporary, run }) {
  // `ar p` writes a whole member. data.tar.* is nearly the artifact size, so
  // the default 1 MiB child-process buffer is far too small for a real deb.
  const memberBuffer = statSync(artifact).size + 1024 * 1024;
  const members = run("ar", ["t", artifact], { encoding: "utf8" })
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
  const controlMember = members.find((name) => /^control\.tar\.(gz|zst|xz)$/.test(name));
  expect(controlMember, `deb has no control.tar.gz/zst/xz member (found: ${members.join(", ")})`);
  const dataMember = debDataMember(members);

  const controlDir = join(temporary, "control");
  mkdirSync(controlDir, { recursive: true });
  const controlArchive = join(temporary, "control.tar");
  writeFileSync(controlArchive, run("ar", ["p", artifact, controlMember], { maxBuffer: memberBuffer }));
  run("tar", [...tarFlags(controlMember), controlArchive, "-C", controlDir]);
  const controlPath = walk(controlDir).find((path) => path === "control" || path.endsWith("/control"));
  expect(controlPath, "deb control archive has no control file");
  const control = parseControl(readFileSync(join(controlDir, controlPath), "utf8"), controlPath);

  const dataArchive = join(temporary, "data.tar");
  writeFileSync(dataArchive, run("ar", ["p", artifact, dataMember], { maxBuffer: memberBuffer }));
  run("tar", [...tarFlags(dataMember), dataArchive, "-C", temporary]);
  const files = walk(temporary).filter((path) => path !== "data.tar" && path !== "control.tar");
  const manifests = files.filter((path) => path.endsWith("local-loop/generated/manifest.json"));
  expect(manifests.length === 1, `deb must contain exactly one local-loop manifest, found ${manifests.length}`);
  const suffix = "local-loop/generated/manifest.json";
  const prefix = manifests[0].slice(0, -suffix.length);
  expect(prefix.startsWith("usr/lib/"), `deb local-loop resources are not under usr/lib: ${prefix}`);
  return { extractRoot: temporary, resourceRoot: join(temporary, prefix), control };
}

export function verifyArtifact({ artifact, triple, contract = loadContract(), run = execFileSync }) {
  expect(existsSync(artifact), `artifact is missing: ${artifact}`);
  const temporary = mkdtempSync(join(tmpdir(), "byok-release-verify-"));
  try {
    if (artifact.endsWith(".app.zip")) {
      const { appRoot } = extractZip({ artifact, temporary, run });
      return verifyTree({
        root: temporary,
        resourceRoot: join(appRoot, "Contents/Resources"),
        triple,
        contract,
        kind: "zip",
        appRoot,
      });
    }
    if (artifact.endsWith(".deb")) {
      const { extractRoot, resourceRoot, control } = extractDeb({ artifact, temporary, run });
      return verifyTree({ root: extractRoot, resourceRoot, triple, contract, kind: "deb", debControl: control });
    }
    fail(`unsupported artifact extension: ${basename(artifact)}`);
  } finally {
    rmSync(temporary, { recursive: true, force: true });
  }
}

function main() {
  if (process.argv.includes("--help") || process.argv.includes("-h")) {
    console.log("Usage: node verify-release-artifacts.mjs --target <triple> --artifact <path>");
    return;
  }
  const index = process.argv.indexOf("--target");
  const artifactIndex = process.argv.indexOf("--artifact");
  const triple = index >= 0 ? process.argv[index + 1] : null;
  const artifact = artifactIndex >= 0 ? process.argv[artifactIndex + 1] : null;
  expect(triple, "--target is required");
  expect(artifact, "--artifact is required");
  const summary = verifyArtifact({ artifact: resolve(artifact), triple });
  console.log(JSON.stringify(summary, null, 2));
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}