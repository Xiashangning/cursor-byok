// Deterministic artifact-shape checks. Fixtures are built locally with
// zip/ar/tar; Tauri, network and platform runners are not involved.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";

import { BRIDGE_FILES, RUNTIME_MODULES } from "./fetch-local-loop-assets.mjs";
import { verifyArtifact } from "./verify-release-artifacts.mjs";

const roots = [];
function temporary(label) {
  const root = mkdtempSync(join(tmpdir(), `cursor-byok-release-${label}-`));
  roots.push(root);
  return root;
}
after(() => {
  for (const root of roots) rmSync(root, { recursive: true, force: true });
});

const TRIPLES = {
  "aarch64-apple-darwin": "darwin-arm64",
  "x86_64-apple-darwin": "darwin-x64",
  "aarch64-unknown-linux-gnu": "linux-arm64",
  "x86_64-unknown-linux-gnu": "linux-x64",
};
const ARM = "aarch64-apple-darwin";
const X64 = "x86_64-apple-darwin";
const sha = (value) => createHash("sha256").update(value).digest("hex");

function macho(arch) {
  const buffer = Buffer.alloc(32);
  buffer.writeUInt32LE(0xfeedfacf, 0);
  buffer.writeUInt32LE(arch === "aarch64" ? 0x0100000c : 0x01000007, 4);
  return buffer;
}

function elf(arch) {
  const buffer = Buffer.alloc(64);
  buffer.set([0x7f, 0x45, 0x4c, 0x46, 2, 1, 1], 0);
  buffer.writeUInt16LE(arch === "aarch64" ? 183 : 62, 18);
  return buffer;
}

function binary(triple, requestedArch = triple.startsWith("aarch64") ? "aarch64" : "x86_64") {
  return triple.includes("linux") ? elf(requestedArch) : macho(requestedArch);
}

function write(path, contents, mode = 0o644) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, contents);
  chmodSync(path, mode);
}

function contract() {
  return {
    productName: "Cursor BYOK",
    identifier: "dev.cursorbyok.desktop",
    version: "1.1.0",
    executable: "cursor-byok-desktop",
    nodeManifest: {
      version: "26.14.0",
      targets: Object.fromEntries(
        Object.keys(TRIPLES).map((triple) => [
          triple,
          { archive: `node-v26.14.0-${triple}.tar.gz`, sha256: sha(`node-archive-${triple}`) },
        ]),
      ),
    },
    denoManifest: {
      version: "2.9.8",
      targets: Object.fromEntries(
        Object.keys(TRIPLES).map((triple) => [triple, sha(`deno-archive-${triple}`)]),
      ),
    },
    extractorSha256: sha("extractor"),
  };
}

function infoPlist(fields) {
  const values = {
    CFBundleIdentifier: "dev.cursorbyok.desktop",
    CFBundleName: "Cursor BYOK",
    CFBundleShortVersionString: "1.1.0",
    CFBundleVersion: "1.1.0",
    CFBundleExecutable: "cursor-byok-desktop",
    ...fields,
  };
  const body = Object.entries(values)
    .map(([key, value]) => `<key>${key}</key><string>${value}</string>`)
    .join("\n");
  return `<?xml version="1.0" encoding="UTF-8"?>\n<plist><dict>\n${body}\n</dict></plist>\n`;
}

// Builds one resources tree whose files, packaging.json and trusted contract
// agree for the requested triple.
function resources(root, triple, options = {}) {
  const cfg = options.contract ?? contract();
  const label = TRIPLES[triple];
  const generated = join(root, "local-loop/generated");
  const files = new Map([
    ["runtime.cjs", "runtime"],
    ["native.node", binary(triple, options.nativeArch)],
    ["THIRD_PARTY_NOTICES.txt", "notices"],
  ]);
  for (const [path, contents] of files) write(join(generated, path), contents);
  write(join(root, "local-loop/patches/serve_run.mjs"), "patch");
  for (const relative of RUNTIME_MODULES) {
    write(join(root, "local-loop", relative), `// ${relative}\n`);
  }
  write(join(root, "local-loop/index.cjs"), "index");
  for (const name of BRIDGE_FILES) write(join(root, "local-loop/bridge", name), `// ${name}\n`);
  const manifest = {
    formatVersion: 2,
    clientVersion: "3.27.22",
    target: label,
    extractor: { path: "extract.mjs", sha256: cfg.extractorSha256 },
    sourcePatches: [{ path: "patches/serve_run.mjs", sha256: sha("patch") }],
    files: [...files].map(([path, contents]) => ({
      path,
      bytes: contents.length,
      sha256: sha(contents),
    })),
  };
  write(join(generated, "manifest.json"), `${JSON.stringify(manifest)}\n`);

  write(join(root, "node/cursor-byok-node"), binary(triple, options.nodeArch), 0o755);
  write(join(root, "node/LICENSE"), "node license");
  write(join(root, "deno/deno"), binary(triple, options.denoArch), 0o755);
  write(join(root, "licenses/node-LICENSE"), "node license");
  write(join(root, "licenses/deno-LICENSE"), "deno license");
  write(join(root, "licenses/local-loop-THIRD_PARTY_NOTICES.txt"), "notices");

  const localLoopPaths = [
    "generated/runtime.cjs",
    "generated/native.node",
    "generated/THIRD_PARTY_NOTICES.txt",
    "generated/manifest.json",
    "patches/serve_run.mjs",
    ...RUNTIME_MODULES,
    "index.cjs",
    ...BRIDGE_FILES.map((name) => `bridge/${name}`),
  ];
  const packaging = {
    formatVersion: 1,
    clientVersion: "3.27.22",
    target: options.packagingTarget ?? label,
    targetTriple: triple,
    node: {
      version: "26.14.0",
      archive: cfg.nodeManifest.targets[triple].archive,
      archiveSha256: options.nodeArchiveSha ?? cfg.nodeManifest.targets[triple].sha256,
      executableSha256: sha(binary(triple, options.nodeArch)),
      licenseSha256: sha("node license"),
    },
    deno: {
      version: "2.9.8",
      archiveSha256: options.denoArchiveSha ?? cfg.denoManifest.targets[triple],
      executableSha256: sha(binary(triple, options.denoArch)),
      licenseSha256: sha("deno license"),
    },
    extractorSha256: options.extractorSha ?? cfg.extractorSha256,
    localLoop: {
      manifestSha256: sha(readFileSync(join(generated, "manifest.json"))),
      files: localLoopPaths.map((path) => {
        const contents = readFileSync(join(root, "local-loop", path));
        return { path, bytes: contents.length, sha256: sha(contents) };
      }),
    },
  };
  write(join(root, "local-loop/packaging.json"), `${JSON.stringify(packaging)}\n`);
  const supportDir = join(root, "support");
  for (const path of localLoopPaths) {
    mkdirSync(dirname(join(supportDir, path)), { recursive: true });
    cpSync(join(root, "local-loop", path), join(supportDir, path));
  }
  cfg.supportDir ??= supportDir;
  return { manifest, packaging, resourceRoot: root, cfg };
}

function makeZip(root, triple, options = {}) {
  const appName = "Cursor BYOK.app";
  const app = join(root, "zip", appName);
  const resourcesDir = join(root, "src");
  const built = resources(resourcesDir, triple, options);
  write(join(app, "Contents/Info.plist"), infoPlist(options.plist));
  cpSync(join(resourcesDir, "local-loop"), join(app, "Contents/Resources/local-loop"), {
    recursive: true,
  });
  cpSync(join(resourcesDir, "node"), join(app, "Contents/Resources/node"), { recursive: true });
  cpSync(join(resourcesDir, "deno"), join(app, "Contents/Resources/deno"), { recursive: true });
  cpSync(join(resourcesDir, "licenses"), join(app, "Contents/Resources/licenses"), {
    recursive: true,
  });
  write(
    join(app, "Contents/MacOS/cursor-byok-desktop"),
    binary(triple, options.mainArch),
    0o755,
  );
  const artifact = join(root, `${triple}.app.zip`);
  execFileSync("zip", ["-qry", artifact, appName], { cwd: join(root, "zip") });
  return { artifact, resourcesDir, cfg: built.cfg };
}

function makeDeb(root, triple, options = {}) {
  const resourcesDir = join(root, "src");
  const built = resources(resourcesDir, triple, options);
  const stage = join(root, "deb");
  const data = join(stage, "data");
  const control = join(stage, "control");
  write(join(data, "usr/share/applications/cursor-byok.desktop"), "[Desktop Entry]\n");
  cpSync(resourcesDir, join(data, "usr/lib/Cursor BYOK"), { recursive: true });
  const architecture = triple.startsWith("aarch64") ? "arm64" : "amd64";
  write(
    join(control, "control"),
    `Package: ${options.package ?? "cursor-byok"}\nVersion: ${options.version ?? "1.1.0"}\nArchitecture: ${options.architecture ?? architecture}\n`,
  );
  execFileSync("tar", ["-czf", "control.tar.gz", "-C", control, "."], { cwd: stage });
  execFileSync("tar", ["-czf", "data.tar.gz", "-C", data, "."], { cwd: stage });
  const artifact = join(root, `${triple}.deb`);
  execFileSync("ar", ["-rcS", artifact, "control.tar.gz", "data.tar.gz"], { cwd: stage });
  return { artifact, resourcesDir, cfg: built.cfg };
}

function verify(artifact, triple, cfg = contract()) {
  return verifyArtifact({ artifact, triple, contract: cfg });
}

test("accepts per-target macOS .app.zip packages with pinned resources", () => {
  for (const triple of [ARM, X64]) {
    const root = temporary("zip");
    const { artifact, cfg } = makeZip(root, triple);
    const summary = verify(artifact, triple, cfg);
    assert.equal(summary.target, TRIPLES[triple]);
    assert.equal(summary.localLoopFiles, 6 + BRIDGE_FILES.length + RUNTIME_MODULES.length);
    assert.equal(summary.nativeFiles, 1);
    assert.equal(summary.metadata.bundleIdentifier, "dev.cursorbyok.desktop");
  }
});

test("accepts per-target x64 and arm64 .deb packages", () => {
  for (const triple of ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]) {
    const root = temporary("deb");
    const { artifact, cfg } = makeDeb(root, triple);
    const summary = verify(artifact, triple, cfg);
    assert.equal(summary.target, TRIPLES[triple]);
    assert.equal(summary.metadata.architecture, triple.startsWith("aarch64") ? "arm64" : "amd64");
  }
});

test("rejects a zip with multiple or non-app top-level entries", () => {
  const root = temporary("top");
  const stage = join(root, "two");
  for (const name of ["One.app", "Two.app"]) write(join(stage, name, "Contents/Info.plist"), "<plist/>");
  const artifact = join(root, "two.app.zip");
  execFileSync("zip", ["-qry", artifact, "One.app", "Two.app"], { cwd: stage });
  assert.throws(() => verify(artifact, ARM), /exactly one top-level/);

  const stray = join(root, "stray");
  write(join(stray, "Cursor BYOK.app/Contents/Info.plist"), "<plist/>");
  write(join(stray, "README.txt"), "stray");
  execFileSync("zip", ["-qry", artifact, "Cursor BYOK.app", "README.txt"], { cwd: stray });
  assert.throws(() => verify(artifact, ARM), /exactly one top-level/);
});

test("rejects required bridge files even when packaging.json also drops them", () => {
  const root = temporary("bridge");
  const { artifact } = makeZip(root, ARM);
  const resourcesDir = join(root, "src");
  rmSync(join(resourcesDir, "local-loop/bridge/main.cjs"));
  rmSync(join(resourcesDir, "local-loop/bridge/run.cjs"));
  rmSync(join(resourcesDir, "local-loop/bridge/switch.cjs"));
  const packagingPath = join(resourcesDir, "local-loop/packaging.json");
  const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
  packaging.localLoop.files = packaging.localLoop.files.filter(
    (record) =>
      !["bridge/main.cjs", "bridge/run.cjs", "bridge/switch.cjs"].includes(record.path),
  );
  write(packagingPath, `${JSON.stringify(packaging)}\n`);
  const rebuilt = makeZipFromResources(root, resourcesDir);
  assert.throws(
    () => verify(rebuilt, ARM),
    /bridge does not match the allowlist .*missing: main\.cjs, run\.cjs, switch\.cjs/,
  );
});

test("rejects a tenth bridge .cjs even when packaging.json records it", () => {
  const root = temporary("bridge-extra");
  makeZip(root, ARM);
  const resourcesDir = join(root, "src");
  write(join(resourcesDir, "local-loop/bridge/EXTRA-STALE.cjs"), "// stale\n");
  const packagingPath = join(resourcesDir, "local-loop/packaging.json");
  const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
  packaging.localLoop.files.push({
    path: "bridge/EXTRA-STALE.cjs",
    bytes: "// stale\n".length,
    sha256: sha("// stale\n"),
  });
  write(packagingPath, `${JSON.stringify(packaging)}\n`);
  const rebuilt = makeZipFromResources(root, resourcesDir);
  assert.throws(
    () => verify(rebuilt, ARM),
    /bridge does not match the allowlist .*extra: EXTRA-STALE\.cjs/,
  );
});

test("requires all packaged runtime modules and rejects extras", () => {
  for (const relative of RUNTIME_MODULES) {
    const root = temporary("runtime-missing");
    makeZip(root, ARM);
    const resourcesDir = join(root, "src");
    rmSync(join(resourcesDir, "local-loop", relative));
    const packagingPath = join(resourcesDir, "local-loop/packaging.json");
    const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
    packaging.localLoop.files = packaging.localLoop.files.filter(
      (record) => record.path !== relative,
    );
    write(packagingPath, `${JSON.stringify(packaging)}\n`);
    const rebuilt = makeZipFromResources(root, resourcesDir);
    assert.throws(
      () => verify(rebuilt, ARM),
      new RegExp(`runtime module is missing: ${relative.replaceAll("/", "\\/")}`),
    );
  }

  for (const relative of RUNTIME_MODULES) {
    const tampered = temporary("runtime-tampered");
    const built = makeZip(tampered, ARM);
    write(join(tampered, "src/local-loop", relative), "// tampered\n");
    const tamperedArtifact = makeZipFromResources(tampered, join(tampered, "src"));
    assert.throws(
      () => verify(tamperedArtifact, ARM, built.cfg),
      new RegExp(`${relative.replaceAll("/", "\\/")} (hash mismatch|has the wrong size)`),
    );
  }

  const extra = temporary("runtime-extra");
  makeZip(extra, ARM);
  const resourcesDir = join(extra, "src");
  write(join(resourcesDir, "local-loop/patches/EXTRA.mjs"), "// extra\n");
  const packagingPath = join(resourcesDir, "local-loop/packaging.json");
  const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
  packaging.localLoop.files.push({
    path: "patches/EXTRA.mjs",
    bytes: "// extra\n".length,
    sha256: sha("// extra\n"),
  });
  write(packagingPath, `${JSON.stringify(packaging)}\n`);
  const rebuilt = makeZipFromResources(extra, resourcesDir);
  assert.throws(() => verify(rebuilt, ARM), /extra: patches\/EXTRA\.mjs/);

  for (const relative of ["patches/switch.mjs", "bridge/switch.cjs"]) {
    const root = temporary("runtime-synchronized-tamper");
    const { cfg } = makeZip(root, ARM);
    const resourcesDir = join(root, "src");
    const contents = `// synchronized tamper: ${relative}\n`;
    write(join(resourcesDir, "local-loop", relative), contents);
    const packagingPath = join(resourcesDir, "local-loop/packaging.json");
    const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
    const record = packaging.localLoop.files.find((entry) => entry.path === relative);
    record.bytes = contents.length;
    record.sha256 = sha(contents);
    write(packagingPath, `${JSON.stringify(packaging)}\n`);
    const tamperedArtifact = makeZipFromResources(root, resourcesDir);
    assert.throws(
      () => verify(tamperedArtifact, ARM, cfg),
      /bytes\/SHA do not match support\/cursor-local-loop source/,
    );
  }

  for (const [path, message] of [
    ["patches/switch.mjs", /duplicate packaging path identity/],
    ["patches/./switch.mjs", /unsafe packaging path/],
    ["patches/SWITCH.mjs", /conflicting packaging path identity/],
    ["patches\\switch.mjs", /unsafe packaging path/],
  ]) {
    const root = temporary("duplicate-record");
    const { cfg } = makeZip(root, ARM);
    const resourcesDir = join(root, "src");
    const packagingPath = join(resourcesDir, "local-loop/packaging.json");
    const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
    const record = packaging.localLoop.files.find(
      (entry) => entry.path === "patches/switch.mjs",
    );
    packaging.localLoop.files.push({ ...record, path });
    write(packagingPath, `${JSON.stringify(packaging)}\n`);
    const duplicateArtifact = makeZipFromResources(root, resourcesDir);
    assert.throws(() => verify(duplicateArtifact, ARM, cfg), message);
  }

  const linux = temporary("linux-case-record");
  const linuxTriple = "x86_64-unknown-linux-gnu";
  const linuxBuild = makeZip(linux, linuxTriple);
  const linuxPackagingPath = join(linux, "src/local-loop/packaging.json");
  const linuxPackaging = JSON.parse(readFileSync(linuxPackagingPath, "utf8"));
  const linuxRecord = linuxPackaging.localLoop.files.find(
    (entry) => entry.path === "patches/switch.mjs",
  );
  linuxPackaging.localLoop.files.push({
    ...linuxRecord,
    path: "patches/SWITCH.mjs",
    bytes: linuxRecord.bytes + 1,
    sha256: "0".repeat(64),
  });
  write(linuxPackagingPath, `${JSON.stringify(linuxPackaging)}\n`);
  const linuxArtifact = makeZipFromResources(linux, join(linux, "src"));
  assert.throws(
    () => verify(linuxArtifact, linuxTriple, linuxBuild.cfg),
    /packaging records do not match the exact allowlist/,
  );

  const duplicateContent = temporary("duplicate-content");
  const duplicateBuild = makeZip(duplicateContent, ARM);
  const duplicatePackagingPath = join(duplicateContent, "src/local-loop/packaging.json");
  const duplicatePackaging = JSON.parse(readFileSync(duplicatePackagingPath, "utf8"));
  const switchRecord = duplicatePackaging.localLoop.files.find(
    (entry) => entry.path === "patches/switch.mjs",
  );
  const resourcesRecord = duplicatePackaging.localLoop.files.find(
    (entry) => entry.path === "patches/resources.mjs",
  );
  resourcesRecord.bytes = switchRecord.bytes;
  resourcesRecord.sha256 = switchRecord.sha256;
  write(duplicatePackagingPath, `${JSON.stringify(duplicatePackaging)}\n`);
  const duplicateArtifact = makeZipFromResources(duplicateContent, join(duplicateContent, "src"));
  assert.throws(
    () => verify(duplicateArtifact, ARM, duplicateBuild.cfg),
    /duplicate packaging content identity/,
  );
});

test("rejects extra files in node, deno and local-loop", () => {
  for (const directory of ["node", "deno", "local-loop"]) {
    const root = temporary("extra");
    const { cfg } = makeZip(root, ARM);
    const resourcesDir = join(root, "src");
    write(join(resourcesDir, directory, "EXTRA-STALE"), "stale");
    const rebuilt = makeZipFromResources(root, resourcesDir);
    assert.throws(() => verify(rebuilt, ARM, cfg), /allowlist|do not match packaging\.json/);
  }
});

test("rejects a missing native module", () => {
  const root = temporary("native");
  const { artifact } = makeZip(root, ARM);
  const resourcesDir = join(root, "src");
  rmSync(join(resourcesDir, "local-loop/generated/native.node"));
  const manifestPath = join(resourcesDir, "local-loop/generated/manifest.json");
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  manifest.files = manifest.files.filter((record) => record.path !== "native.node");
  write(manifestPath, `${JSON.stringify(manifest)}\n`);
  const packagingPath = join(resourcesDir, "local-loop/packaging.json");
  const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
  packaging.localLoop.files = packaging.localLoop.files.filter(
    (record) => record.path !== "generated/native.node",
  );
  packaging.localLoop.manifestSha256 = sha(readFileSync(manifestPath));
  write(packagingPath, `${JSON.stringify(packaging)}\n`);
  const rebuilt = makeZipFromResources(root, resourcesDir);
  assert.throws(() => verify(rebuilt, ARM), /no native \.node/);
});

test("rejects a target mismatch, bad hash and forbidden payload", () => {
  const targetRoot = temporary("target");
  const target = makeZip(targetRoot, ARM);
  assert.throws(() => verify(target.artifact, X64, target.cfg), /packaging target .* does not match/);

  const hashRoot = temporary("hash");
  const hash = makeZip(hashRoot, ARM);
  write(join(hashRoot, "src/local-loop/generated/runtime.cjs"), "runtimX");
  const rebuilt = makeZipFromResources(hashRoot, join(hashRoot, "src"));
  assert.throws(() => verify(rebuilt, ARM, hash.cfg), /hash mismatch|wrong size/);

  const dmgRoot = temporary("dmg");
  const dmg = makeZip(dmgRoot, ARM);
  write(join(dmgRoot, "zip/Cursor BYOK.app/Contents/Cursor.dmg"), "dmg");
  const dmgArtifact = join(dmgRoot, "forbidden.app.zip");
  execFileSync("zip", ["-qry", dmgArtifact, "Cursor BYOK.app"], { cwd: join(dmgRoot, "zip") });
  assert.throws(() => verify(dmgArtifact, ARM, dmg.cfg), /forbidden file/);
});

test("rejects binaries whose architecture does not match the target", () => {
  for (const [factory, key] of [
    [makeZip, "nodeArch"],
    [makeZip, "denoArch"],
    [makeZip, "nativeArch"],
    [makeZip, "mainArch"],
  ]) {
    const root = temporary("arch");
    const built = factory(root, ARM, { [key]: "x86_64" });
    assert.throws(() => verify(built.artifact, ARM, built.cfg), /does not match aarch64/);
  }
});

test("rejects packaging that disagrees with the repository pins", () => {
  for (const [key, message] of [
    ["nodeArchiveSha", /Node archive hash/],
    ["denoArchiveSha", /Deno archive hash/],
    ["extractorSha", /extractor hash/],
  ]) {
    const root = temporary("pin");
    const built = makeZip(root, ARM, { [key]: "f".repeat(64) });
    assert.throws(() => verify(built.artifact, ARM, built.cfg), message);
  }
});

test("validates deb control Package, Version and Architecture", () => {
  for (const [options, message] of [
    [{ package: "wrong" }, /deb Package/],
    [{ version: "9.9.9" }, /deb Version/],
    [{ architecture: "amd64" }, /deb Architecture/],
  ]) {
    const root = temporary("control");
    const built = makeDeb(root, "aarch64-unknown-linux-gnu", options);
    assert.throws(() => verify(built.artifact, "aarch64-unknown-linux-gnu", built.cfg), message);
  }
});

test("validates Info.plist bundle fields and the main binary", () => {
  for (const [plist, message] of [
    [{ CFBundleIdentifier: "wrong" }, /bundle id/],
    [{ CFBundleName: "Wrong" }, /bundle name/],
    [{ CFBundleShortVersionString: "9.9.9" }, /version is/],
    [{ CFBundleExecutable: "wrong" }, /executable is/],
  ]) {
    const root = temporary("plist");
    const built = makeZip(root, ARM, { plist });
    assert.throws(() => verify(built.artifact, ARM, built.cfg), message);
  }

  const root = temporary("main");
  const built = makeZip(root, ARM);
  rmSync(join(root, "zip/Cursor BYOK.app/Contents/MacOS/cursor-byok-desktop"));
  const artifact = join(root, "missing-main.app.zip");
  execFileSync("zip", ["-qry", artifact, "Cursor BYOK.app"], { cwd: join(root, "zip") });
  assert.throws(() => verify(artifact, ARM, built.cfg), /Contents\/MacOS/);
});

test("rejects unsupported extensions and target triples", () => {
  const root = temporary("ext");
  write(join(root, "artifact.tar.gz"), "x");
  assert.throws(() => verify(join(root, "artifact.tar.gz"), ARM), /unsupported artifact extension/);
  const built = makeZip(root, ARM);
  assert.throws(() => verify(built.artifact, "aarch64-pc-windows-msvc", built.cfg), /unsupported desktop target/);
});

// Rebuilds a zip/deb from an already-mutated resources tree. The tree keeps
// the original zip wrapper so tests exercise the verifier, not the builder.
function makeZipFromResources(root, resourcesDir) {
  const source = join(root, "zip/Cursor BYOK.app");
  const staging = join(root, "rebuild");
  const app = join(staging, "Cursor BYOK.app");
  cpSync(source, app, { recursive: true });
  rmSync(join(app, "Contents/Resources"), { recursive: true, force: true });
  mkdirSync(join(app, "Contents/Resources"), { recursive: true });
  for (const name of ["local-loop", "node", "deno", "licenses"]) {
    cpSync(join(resourcesDir, name), join(app, "Contents/Resources", name), { recursive: true });
  }
  const artifact = join(root, "rebuilt.app.zip");
  execFileSync("zip", ["-qry", artifact, "Cursor BYOK.app"], { cwd: staging });
  return artifact;
}