// Deterministic checks for the local-loop asset staging boundary. Fixtures
// stay in temporary directories; no Cursor download or host app is used.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  chmodSync,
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

import {
  BRIDGE_FILES,
  DEFAULT_RESOURCES_DIR,
  RUNTIME_MODULES,
  assertBinaryArchitecture,
  inspectBinary,
  probeVersion,
  stage,
  verifyStaged,
} from "./fetch-local-loop-assets.mjs";

const roots = [];
function temporary(label) {
  const root = mkdtempSync(join(tmpdir(), `cursor-byok-assets-${label}-`));
  roots.push(root);
  return root;
}
after(() => {
  for (const root of roots) rmSync(root, { recursive: true, force: true });
});

const HOST = "aarch64-apple-darwin";
const CROSS = "x86_64-apple-darwin";
const sha = (value) => createHash("sha256").update(value).digest("hex");

function macho(arch) {
  const buffer = Buffer.alloc(32);
  buffer.writeUInt32LE(0xfeedfacf, 0);
  buffer.writeUInt32LE(arch === "aarch64" ? 0x0100000c : 0x01000007, 4);
  return buffer;
}

function macho32(cpuType) {
  const buffer = Buffer.alloc(32);
  buffer.writeUInt32LE(0xfeedface, 0);
  buffer.writeUInt32LE(cpuType, 4);
  return buffer;
}

function elf(arch, elfClass = 2) {
  const buffer = Buffer.alloc(64);
  buffer.set([0x7f, 0x45, 0x4c, 0x46, elfClass, 1, 1], 0);
  buffer.writeUInt16LE(arch === "aarch64" ? 183 : 62, 18);
  return buffer;
}

function binary(triple, arch = triple.startsWith("aarch64") ? "aarch64" : "x86_64") {
  return triple.includes("linux") ? elf(arch) : macho(arch);
}

function universalMachO(archs) {
  return universalMachORaw(
    archs.map((arch) => (arch === "aarch64" ? 0x0100000c : 0x01000007)),
  );
}

function universalMachORaw(cpuTypes) {
  const buffer = Buffer.alloc(8 + cpuTypes.length * 20);
  buffer.writeUInt32BE(0xcafebabe, 0);
  buffer.writeUInt32BE(cpuTypes.length, 4);
  cpuTypes.forEach((cpuType, index) => {
    buffer.writeUInt32BE(cpuType, 8 + index * 20);
  });
  return buffer;
}

function write(path, contents) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, contents);
}

function makeFixture({ triple = CROSS, hostTriple = HOST } = {}) {
  const root = temporary("fixture");
  const supportDir = join(root, "support");
  const resourcesDir = join(root, "resources");
  const generated = join(supportDir, "generated");
  const bridge = join(supportDir, "bridge");

  const files = new Map([
    ["runtime.cjs", "runtime"],
    ["worker.js", "worker"],
    ["native.node", binary(triple)],
  ]);
  const records = [...files].map(([path, contents]) => ({
    path,
    bytes: contents.length,
    sha256: sha(contents),
  }));
  const manifest = {
    formatVersion: 2,
    clientVersion: "3.27.22",
    clientDistro: "d".repeat(40),
    target: triple === CROSS ? "darwin-x64" : "darwin-arm64",
    sourceLayout: "macos-app",
    bundle: { path: "bundle.js", sha256: "a".repeat(64) },
    extractor: { path: "extract.mjs", sha256: "" },
    sourcePatches: [{ path: "patches/serve_run.mjs", sha256: "", id: "serve_run.test" }],
    extraction: { captureCount: 1, captures: [] },
    files: records,
  };
  for (const [path, contents] of files) write(join(generated, path), contents);
  write(join(supportDir, "extract.mjs"), "// extractor\n");
  write(join(supportDir, "patches/serve_run.mjs"), "// patch\n");
  for (const relative of RUNTIME_MODULES) {
    write(join(supportDir, relative), `// ${relative}\n`);
  }
  manifest.extractor.sha256 = sha(readFileSync(join(supportDir, "extract.mjs")));
  manifest.sourcePatches[0].sha256 = sha(readFileSync(join(supportDir, "patches/serve_run.mjs")));
  write(join(generated, "manifest.json"), `${JSON.stringify(manifest)}\n`);
  write(join(supportDir, "index.cjs"), "module.exports = {};\n");
  for (const name of BRIDGE_FILES) write(join(bridge, name), `// ${name}\n`);
  write(join(bridge, "protocol.test.mjs"), "// tests are not packaged\n");

  const nodeManifest = join(root, "node-runtime.json");
  write(
    nodeManifest,
    `${JSON.stringify({
      version: "26.14.0",
      targets: {
        [triple]: {
          archive: "node-v26.14.0-darwin-x64.tar.gz",
          sha256: "c".repeat(64),
        },
      },
    })}\n`,
  );
  const denoManifest = join(root, "deno-runtime.json");
  write(
    denoManifest,
    `${JSON.stringify({ version: "2.9.8", targets: { [triple]: "e".repeat(64) } })}\n`,
  );

  const node = join(resourcesDir, "node/cursor-byok-node");
  const deno = join(resourcesDir, "deno/deno");
  write(join(resourcesDir, "node/LICENSE"), "node license\n");
  write(join(resourcesDir, "deno-LICENSE"), "deno license\n");
  write(node, binary(triple));
  write(deno, binary(triple));

  return {
    root,
    supportDir,
    resourcesDir,
    nodeManifestPath: nodeManifest,
    denoManifestPath: denoManifest,
    triple,
    hostTriple,
    manifest,
    files,
  };
}

function stageFixture(fixture, overrides = {}) {
  return stage({
    ...fixture,
    log: () => {},
    ...overrides,
  });
}

test("stages and re-verifies the exact generated, bridge, patch and runtime set", () => {
  const fixture = makeFixture();
  const summary = stageFixture(fixture);
  assert.equal(summary.target, "darwin-x64");
  assert.equal(summary.clientVersion, "3.27.22");
  assert.equal(summary.nodeVersion, "26.14.0");
  assert.equal(summary.bridgeFiles, BRIDGE_FILES.length);
  assert.equal(summary.nativeFiles.length, 1);

  const assets = join(fixture.resourcesDir, "local-loop");
  assert.ok(existsSync(join(assets, "generated/manifest.json")));
  assert.ok(existsSync(join(assets, "bridge/entrypoint.cjs")));
  assert.ok(existsSync(join(assets, "bridge/turn.cjs")));
  assert.ok(existsSync(join(assets, "patches/serve_run.mjs")));
  for (const relative of RUNTIME_MODULES) {
    assert.ok(existsSync(join(assets, relative)), `${relative} must be staged`);
  }
  assert.ok(existsSync(join(assets, "index.cjs")));
  assert.ok(existsSync(join(assets, "packaging.json")));
  assert.equal(existsSync(join(assets, "bridge/protocol.test.mjs")), false);

  const packaging = JSON.parse(readFileSync(join(assets, "packaging.json"), "utf8"));
  assert.equal(packaging.node.version, "26.14.0");
  assert.equal(packaging.deno.version, "2.9.8");
  assert.ok(packaging.localLoop.files.some((record) => record.path === "bridge/turn.cjs"));
  assert.equal(
    packaging.localLoop.files.length,
    3 + 1 + BRIDGE_FILES.length + 1 + RUNTIME_MODULES.length + 1,
  );
  for (const relative of RUNTIME_MODULES) {
    assert.ok(
      packaging.localLoop.files.some((record) => record.path === relative),
      `${relative} must be recorded in packaging.json`,
    );
  }

  // A cache hit is re-hashed rather than trusted.
  assert.equal(verifyStaged({ ...fixture, assetsDir: assets }).target, "darwin-x64");
});

test("rejects an asset hash mismatch", () => {
  const fixture = makeFixture();
  write(join(fixture.supportDir, "generated/runtime.cjs"), "runtimX");
  assert.throws(() => stageFixture(fixture), /hash mismatch/);
  assert.equal(existsSync(join(fixture.resourcesDir, "local-loop")), false);
});

test("rejects a manifest target that does not match the requested triple", () => {
  const fixture = makeFixture();
  fixture.manifest.target = "darwin-arm64";
  write(
    join(fixture.supportDir, "generated/manifest.json"),
    `${JSON.stringify(fixture.manifest)}\n`,
  );
  assert.throws(() => stageFixture(fixture), /does not match darwin-x64/);
});

test("rejects unsupported targets instead of guessing assets", () => {
  const fixture = makeFixture();
  assert.throws(
    () => stageFixture(fixture, { triple: "aarch64-pc-windows-msvc" }),
    /unsupported desktop target/,
  );
});

test("rejects generated cache pollution", () => {
  const fixture = makeFixture();
  write(join(fixture.supportDir, "generated/extra.txt"), "extra");
  assert.throws(() => stageFixture(fixture), /extra: extra\.txt/);
});

test("rejects a manifest without a native .node asset", () => {
  const fixture = makeFixture();
  rmSync(join(fixture.supportDir, "generated/native.node"));
  fixture.manifest.files = fixture.manifest.files.filter((record) => record.path !== "native.node");
  write(
    join(fixture.supportDir, "generated/manifest.json"),
    `${JSON.stringify(fixture.manifest)}\n`,
  );
  assert.throws(() => stageFixture(fixture), /native \.node/);
});

test("rejects every missing bridge .cjs, including turn.cjs", () => {
  for (const name of BRIDGE_FILES) {
    const fixture = makeFixture();
    rmSync(join(fixture.supportDir, "bridge", name));
    assert.throws(
      () => stageFixture(fixture),
      new RegExp(`bridge is missing ${name.replaceAll(".", "\\.")}`),
    );
  }
});

test("rejects a tenth bridge .cjs instead of packaging it", () => {
  const fixture = makeFixture();
  write(join(fixture.supportDir, "bridge/EXTRA-STALE.cjs"), "// stale\n");
  assert.throws(
    () => stageFixture(fixture),
    /bridge contains unexpected \.cjs files: EXTRA-STALE\.cjs/,
  );
  assert.equal(existsSync(join(fixture.resourcesDir, "local-loop")), false);
});

test("requires all runtime modules and rejects an extra patch file", () => {
  for (const relative of RUNTIME_MODULES) {
    const fixture = makeFixture();
    rmSync(join(fixture.supportDir, relative));
    assert.throws(
      () => stageFixture(fixture),
      new RegExp(`runtime module ${relative.replaceAll("/", "\\/")} is missing`),
    );
  }

  const fixture = makeFixture();
  stageFixture(fixture);
  write(join(fixture.resourcesDir, "local-loop/patches/EXTRA.mjs"), "// extra\n");
  assert.throws(
    () => verifyStaged({ ...fixture, assetsDir: join(fixture.resourcesDir, "local-loop") }),
    /extra: patches\/EXTRA\.mjs/,
  );
});

test("rejects tampering in every staged runtime module", () => {
  for (const relative of RUNTIME_MODULES) {
    const fixture = makeFixture();
    stageFixture(fixture);
    write(join(fixture.resourcesDir, "local-loop", relative), "// tampered\n");
    assert.throws(
      () => verifyStaged({ ...fixture, assetsDir: join(fixture.resourcesDir, "local-loop") }),
      new RegExp(`${relative.replaceAll("/", "\\/")} (hash mismatch|has the wrong size)`),
    );
  }

  for (const relative of ["patches/switch.mjs", "bridge/switch.cjs"]) {
    const fixture = makeFixture();
    stageFixture(fixture);
    const assets = join(fixture.resourcesDir, "local-loop");
    const contents = `// synchronized tamper: ${relative}\n`;
    write(join(assets, relative), contents);
    const packagingPath = join(assets, "packaging.json");
    const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
    const record = packaging.localLoop.files.find((entry) => entry.path === relative);
    record.bytes = contents.length;
    record.sha256 = sha(contents);
    write(packagingPath, `${JSON.stringify(packaging)}\n`);
    assert.throws(
      () => verifyStaged({ ...fixture, assetsDir: assets }),
      /bytes\/SHA do not match support\/cursor-local-loop source/,
    );
  }

  for (const [path, message] of [
    ["patches/switch.mjs", /duplicate packaging path identity/],
    ["patches/./switch.mjs", /unsafe packaging path/],
    ["patches/SWITCH.mjs", /conflicting packaging path identity/],
    ["patches\\switch.mjs", /unsafe packaging path/],
  ]) {
    const fixture = makeFixture();
    stageFixture(fixture);
    const assets = join(fixture.resourcesDir, "local-loop");
    const packagingPath = join(assets, "packaging.json");
    const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
    const record = packaging.localLoop.files.find(
      (entry) => entry.path === "patches/switch.mjs",
    );
    packaging.localLoop.files.push({ ...record, path });
    write(packagingPath, `${JSON.stringify(packaging)}\n`);
    assert.throws(() => verifyStaged({ ...fixture, assetsDir: assets }), message);
  }

  const fixture = makeFixture();
  stageFixture(fixture);
  const assets = join(fixture.resourcesDir, "local-loop");
  const packagingPath = join(assets, "packaging.json");
  const packaging = JSON.parse(readFileSync(packagingPath, "utf8"));
  const switchRecord = packaging.localLoop.files.find(
    (entry) => entry.path === "patches/switch.mjs",
  );
  const resourcesRecord = packaging.localLoop.files.find(
    (entry) => entry.path === "patches/resources.mjs",
  );
  resourcesRecord.bytes = switchRecord.bytes;
  resourcesRecord.sha256 = switchRecord.sha256;
  write(packagingPath, `${JSON.stringify(packaging)}\n`);
  assert.throws(
    () => verifyStaged({ ...fixture, assetsDir: assets }),
    /duplicate packaging content identity/,
  );
});

test("re-verify rejects tampered archive and extractor pins", () => {
  for (const [mutate, message] of [
    [(packaging) => (packaging.node.archiveSha256 = "a".repeat(64)), /Node archive hash/],
    [(packaging) => (packaging.deno.archiveSha256 = "b".repeat(64)), /Deno archive hash/],
    [(packaging) => (packaging.extractorSha256 = "c".repeat(64)), /extractor hash/],
  ]) {
    const fixture = makeFixture();
    stageFixture(fixture);
    const assets = join(fixture.resourcesDir, "local-loop");
    const path = join(assets, "packaging.json");
    const packaging = JSON.parse(readFileSync(path, "utf8"));
    mutate(packaging);
    write(path, `${JSON.stringify(packaging)}\n`);
    assert.throws(() => verifyStaged({ ...fixture, assetsDir: assets }), message);
  }
});

test("rejects a missing runtime license", () => {
  const fixture = makeFixture();
  rmSync(join(fixture.resourcesDir, "node/LICENSE"));
  assert.throws(() => stageFixture(fixture), /staged Node license is missing/);
});

test("rejects a missing pinned runtime target", () => {
  const fixture = makeFixture();
  write(
    fixture.denoManifestPath,
    `${JSON.stringify({ version: "2.9.8", targets: {} })}\n`,
  );
  assert.throws(() => stageFixture(fixture), /Deno manifest has no target/);
});

test("detects tampering in a staged cache and repairs it by restaging", () => {
  const fixture = makeFixture();
  stageFixture(fixture);
  const assets = join(fixture.resourcesDir, "local-loop");
  write(join(assets, "generated/runtime.cjs"), "runtimX");
  assert.throws(
    () => verifyStaged({ ...fixture, assetsDir: assets }),
    /hash mismatch/,
  );
  stageFixture(fixture);
  assert.equal(verifyStaged({ ...fixture, assetsDir: assets }).target, "darwin-x64");
});

test("rejects an extra file in a staged cache", () => {
  const fixture = makeFixture();
  stageFixture(fixture);
  const assets = join(fixture.resourcesDir, "local-loop");
  write(join(assets, "generated/extra.txt"), "extra");
  assert.throws(
    () => verifyStaged({ ...fixture, assetsDir: assets }),
    /extra: extra\.txt/,
  );
  stageFixture(fixture);
  assert.equal(existsSync(join(assets, "generated/extra.txt")), false);
});

test("rejects a runtime or native binary built for another architecture", () => {
  const nodeFixture = makeFixture();
  write(join(nodeFixture.resourcesDir, "node/cursor-byok-node"), macho("aarch64"));
  assert.throws(() => stageFixture(nodeFixture), /does not match x86_64/);

  const nativeFixture = makeFixture();
  write(join(nativeFixture.supportDir, "generated/native.node"), macho("aarch64"));
  const manifest = nativeFixture.manifest;
  manifest.files.find((record) => record.path === "native.node").sha256 = sha(macho("aarch64"));
  write(
    join(nativeFixture.supportDir, "generated/manifest.json"),
    `${JSON.stringify(manifest)}\n`,
  );
  assert.throws(() => stageFixture(nativeFixture), /does not match x86_64/);
});

test("probes an independent wrong-version executable and the host Node", () => {
  const root = temporary("version-probe");
  const wrongNode = join(root, "wrong-node");
  write(wrongNode, "#!/bin/sh\necho v0.0.0\n");
  chmodSync(wrongNode, 0o755);
  assert.throws(
    () => probeVersion(wrongNode, "v26.14.0"),
    /reported "v0\.0\.0", expected 26\.x/,
  );

  // Any patch of the pinned major is accepted by make check and CI.
  const otherPatch = join(root, "node-26.13.0");
  write(otherPatch, "#!/bin/sh\necho v26.13.0\n");
  chmodSync(otherPatch, 0o755);
  assert.equal(probeVersion(otherPatch, "v26.14.0"), "v26.13.0");

  assert.equal(probeVersion(process.execPath, "v26.14.0"), `v${process.versions.node}`);
});

test("reads thin, universal Mach-O and ELF architecture headers", () => {
  const root = temporary("formats");
  const thin = join(root, "thin");
  const fat = join(root, "fat");
  const elfFile = join(root, "elf");
  write(thin, macho("aarch64"));
  write(fat, universalMachO(["x86_64", "aarch64"]));
  write(elfFile, elf("x86_64"));
  assert.deepEqual(inspectBinary(thin), { format: "mach-o", archs: ["aarch64"] });
  assert.deepEqual(inspectBinary(fat), { format: "mach-o-fat", archs: ["x86_64", "aarch64"] });
  assert.deepEqual(inspectBinary(elfFile), { format: "elf", archs: ["x86_64"] });
  const unknown = join(root, "unknown");
  write(unknown, "#!/bin/sh\necho v26.14.0\n");
  assert.throws(() => inspectBinary(unknown), /unsupported binary format/);
});

test("rejects 32-bit Mach-O and ELF binaries and mixed fat slices", () => {
  const root = temporary("bits");
  const thinArm = join(root, "thin-arm");
  const thinI386 = join(root, "thin-i386");
  const fatMixed = join(root, "fat-mixed");
  const elf32 = join(root, "elf32");
  write(thinArm, macho32(0x0000000c));
  write(thinI386, macho32(0x00000007));
  write(fatMixed, universalMachORaw([0x0100000c, 0x0000000c]));
  write(elf32, elf("aarch64", 1));
  for (const path of [thinArm, thinI386, fatMixed, elf32]) {
    assert.throws(() => inspectBinary(path), /unsupported binary format/, path);
  }

  const nativeFixture = makeFixture();
  write(join(nativeFixture.supportDir, "generated/native.node"), macho32(0x0000000c));
  nativeFixture.manifest.files.find((record) => record.path === "native.node").sha256 = sha(
    macho32(0x0000000c),
  );
  write(
    join(nativeFixture.supportDir, "generated/manifest.json"),
    `${JSON.stringify(nativeFixture.manifest)}\n`,
  );
  assert.throws(() => stageFixture(nativeFixture), /unsupported binary format/);

  const universal = join(root, "universal");
  write(universal, universalMachO(["x86_64", "aarch64"]));
  assert.throws(
    () => assertBinaryArchitecture(universal, HOST, "universal"),
    /architecture x86_64\/aarch64 does not match aarch64/,
  );
});

test("uses the packaged resource directory by default", () => {
  assert.ok(DEFAULT_RESOURCES_DIR.endsWith("apps/desktop/src-tauri/resources"));
});