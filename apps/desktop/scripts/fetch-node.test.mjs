// Deterministic checks for the pinned Node 26.14.0 fetch/verification path.
// The archive server is local; the real network download is a separate gate.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createServer } from "node:http";
import {
  chmodSync,
  existsSync,
  lstatSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import {
  DEFAULT_MANIFEST_PATH,
  EXECUTABLE_NAME,
  LICENSE_NAME,
  loadManifest,
  parseVersionOutput,
  planFor,
  sha256Hex,
  stage,
} from "./fetch-node.mjs";

const roots = [];
function tempRoot(label) {
  const root = mkdtempSync(join(tmpdir(), `cursor-byok-node-test-${label}-`));
  roots.push(root);
  return root;
}
after(() => {
  for (const root of roots) rmSync(root, { recursive: true, force: true });
});

function makeArchive({ version = "26.14.0", license = true, includeNode = true, nodeBody } = {}) {
  const root = tempRoot("archive");
  const top = `node-v${version}-test-target`;
  const bin = join(root, top, "bin");
  mkdirSync(bin, { recursive: true });
  if (includeNode) {
    writeFileSync(
      join(bin, "node"),
      nodeBody ?? "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo v26.14.0; fi\n",
    );
    chmodSync(join(bin, "node"), 0o755);
  }
  if (license) writeFileSync(join(root, top, LICENSE_NAME), "Node.js license\n");
  const archive = join(root, `${top}.tar.gz`);
  execFileSync("tar", ["-czf", archive, "-C", root, top]);
  return { archive, top, sha256: sha256Hex(readFileSync(archive)) };
}

function manifestFor(archive, sha256) {
  return {
    version: "26.14.0",
    targets: { "test-target": { archive: archive.split("/").pop(), sha256 } },
  };
}

async function serveArchive(archive) {
  const requests = { count: 0 };
  const server = createServer((request, response) => {
    requests.count += 1;
    if (!request.url.endsWith(".tar.gz")) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { "content-type": "application/gzip" });
    response.end(readFileSync(archive));
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const { port } = server.address();
  return { server, requests, baseUrl: `http://127.0.0.1:${port}` };
}

async function serveSequence(archives) {
  const requests = { count: 0 };
  const server = createServer((request, response) => {
    requests.count += 1;
    if (!request.url.endsWith(".tar.gz")) {
      response.writeHead(404).end();
      return;
    }
    const archive = archives[Math.min(requests.count - 1, archives.length - 1)];
    response.writeHead(200, { "content-type": "application/gzip" });
    response.end(readFileSync(archive));
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const { port } = server.address();
  return { server, requests, baseUrl: `http://127.0.0.1:${port}` };
}

async function serve404ThenArchive(archive) {
  const requests = { count: 0 };
  const server = createServer((request, response) => {
    requests.count += 1;
    if (requests.count === 1) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { "content-type": "application/gzip" });
    response.end(readFileSync(archive));
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const { port } = server.address();
  return { server, requests, baseUrl: `http://127.0.0.1:${port}` };
}

function seedOutputs(outputDir, cacheDir, archiveName) {
  mkdirSync(outputDir, { recursive: true });
  mkdirSync(cacheDir, { recursive: true });
  writeFileSync(join(outputDir, EXECUTABLE_NAME), "old runtime\n");
  writeFileSync(join(outputDir, LICENSE_NAME), "old license\n");
  writeFileSync(join(cacheDir, archiveName), "old archive\n");
}

function seedCachedArchive(cacheDir, archive) {
  mkdirSync(cacheDir, { recursive: true });
  writeFileSync(join(cacheDir, archive.split("/").pop()), readFileSync(archive));
}

function stageArgs(manifest, outputDir, cacheDir, baseUrl) {
  return { manifest, target: "test-target", outputDir, cacheDir, baseUrl, log: () => {} };
}

function isEisdir(error) {
  return error.code === "EISDIR";
}

function assertStagedAbsent(outputDir, cacheDir, archiveName) {
  assert.equal(existsSync(join(outputDir, EXECUTABLE_NAME)), false);
  assert.equal(existsSync(join(outputDir, LICENSE_NAME)), false);
  assert.equal(existsSync(join(cacheDir, archiveName)), false);
}

test("tracked manifest pins four official Node 26.14.0 archives", () => {
  const manifest = loadManifest(DEFAULT_MANIFEST_PATH);
  assert.equal(manifest.version, "26.14.0");
  assert.deepEqual(Object.keys(manifest.targets).sort(), [
    "aarch64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-gnu",
  ]);
  assert.deepEqual(manifest.targets["aarch64-apple-darwin"], {
    archive: "node-v26.14.0-darwin-arm64.tar.gz",
    sha256: "1c65aaa7d4f1a86e3448f09c536ea45f6e23e2ef472390eee080e9a8deb9a1fe",
  });
  assert.deepEqual(manifest.targets["x86_64-apple-darwin"], {
    archive: "node-v26.14.0-darwin-x64.tar.gz",
    sha256: "beb83702da2b17cef03a9b714ece776ccdc4cc424c21d6403e4f5d12d9a74ce8",
  });
  assert.deepEqual(manifest.targets["aarch64-unknown-linux-gnu"], {
    archive: "node-v26.14.0-linux-arm64.tar.gz",
    sha256: "206121672327663b8b41d73a3a72bd412f4e5d336aad55cbdb3abe4af06787c7",
  });
  assert.deepEqual(manifest.targets["x86_64-unknown-linux-gnu"], {
    archive: "node-v26.14.0-linux-x64.tar.gz",
    sha256: "a7fa9204c3f21869de0e3e6658ad8fbd119ade99de373d5791c3b72a7f34341c",
  });
});

test("plan names the official URL, archive root, executable and license", () => {
  const manifest = loadManifest(DEFAULT_MANIFEST_PATH);
  const plan = planFor(manifest, "aarch64-apple-darwin");
  assert.equal(
    plan.url,
    "https://nodejs.org/dist/v26.14.0/node-v26.14.0-darwin-arm64.tar.gz",
  );
  assert.equal(plan.top, "node-v26.14.0-darwin-arm64");
  assert.equal(plan.executable, EXECUTABLE_NAME);
  assert.equal(plan.license, LICENSE_NAME);
  assert.throws(() => planFor(manifest, "x86_64-pc-windows-msvc"), /unsupported Node target/);
});

test("manifest rejects uppercase or short hashes and unsafe archive names", () => {
  const manifest = loadManifest(DEFAULT_MANIFEST_PATH);
  const invalidHash = structuredClone(manifest);
  invalidHash.targets["aarch64-apple-darwin"].sha256 =
    manifest.targets["aarch64-apple-darwin"].sha256.toUpperCase();
  assert.throws(() => loadManifest(tempManifest(invalidHash)), /lowercase hex/);

  const invalidName = structuredClone(manifest);
  invalidName.targets["aarch64-apple-darwin"].archive = "../node.tar.gz";
  assert.throws(() => loadManifest(tempManifest(invalidName)), /archive name is invalid/);

  const wrongVersion = structuredClone(manifest);
  wrongVersion.targets["aarch64-apple-darwin"].archive = "node-v9.9.9-darwin-arm64.tar.gz";
  assert.throws(
    () => loadManifest(tempManifest(wrongVersion)),
    /does not match version 26\.14\.0/,
  );
});

function tempManifest(value) {
  const path = join(tempRoot("manifest"), "node-runtime.json");
  writeFileSync(path, JSON.stringify(value));
  return path;
}

test("version parsing accepts any patch of the pinned major", () => {
  assert.equal(parseVersionOutput("v26.14.0\n", "26.14.0"), "v26.14.0");
  assert.equal(parseVersionOutput("v26.1.0\n", "26.14.0"), "v26.1.0");
  for (const text of ["v27.0.0\n", "26.14.0\n", "v26.14\n", ""]) {
    assert.throws(() => parseVersionOutput(text, "26.14.0"), /Node version mismatch/);
  }
});

test("stage downloads, verifies, extracts the runtime and license, then reuses the cache", async () => {
  const { archive, sha256 } = makeArchive();
  const manifest = manifestFor(archive, sha256);
  const { server, requests, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  try {
    const result = await stage({
      manifest,
      target: "test-target",
      outputDir,
      cacheDir,
      baseUrl,
      log: () => {},
    });
    assert.equal(result.destination, join(outputDir, EXECUTABLE_NAME));
    assert.equal(readFileSync(join(outputDir, LICENSE_NAME), "utf8"), "Node.js license\n");
    assert.equal(
      execFileSync(join(outputDir, EXECUTABLE_NAME), ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
    assert.ok(existsSync(join(cacheDir, archive.split("/").pop())));
  } finally {
    server.close();
  }

  const cachedRequests = requests.count;
  await stage({
    manifest,
    target: "test-target",
    outputDir,
    cacheDir,
    baseUrl,
    log: () => {},
  });
  assert.equal(requests.count, cachedRequests, "a cached archive must not be downloaded again");
});

test("a wrong archive hash removes pre-existing outputs and the archive, then a retry succeeds", async () => {
  const { archive, sha256 } = makeArchive();
  const { server, requests, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  seedOutputs(outputDir, cacheDir, archiveName);
  try {
    await assert.rejects(
      stage({
        manifest: manifestFor(archive, "0".repeat(64)),
        target: "test-target",
        outputDir,
        cacheDir,
        baseUrl,
        log: () => {},
      }),
      /sha256 mismatch/,
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(requests.count, 1);

    const result = await stage({
      manifest: manifestFor(archive, sha256),
      target: "test-target",
      outputDir,
      cacheDir,
      baseUrl,
      log: () => {},
    });
    assert.equal(requests.count, 2, "the retry must download instead of reusing a removed archive");
    assert.equal(
      execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
  } finally {
    server.close();
  }
});

test("a wrong node --version fails and removes the archive and staged files", async () => {
  const { archive, sha256 } = makeArchive({
    nodeBody: "#!/bin/sh\necho v27.0.0\n",
  });
  const manifest = manifestFor(archive, sha256);
  const { server, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  seedOutputs(outputDir, cacheDir, archiveName);
  try {
    await assert.rejects(
      stage({ manifest, target: "test-target", outputDir, cacheDir, baseUrl, log: () => {} }),
      /Node version mismatch/,
    );
  } finally {
    server.close();
  }
  assertStagedAbsent(outputDir, cacheDir, archiveName);
});

test("an archive without the Node license is rejected", async () => {
  const { archive, sha256 } = makeArchive({ license: false });
  const manifest = manifestFor(archive, sha256);
  const { server, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  seedOutputs(outputDir, cacheDir, archiveName);
  try {
    await assert.rejects(
      stage({ manifest, target: "test-target", outputDir, cacheDir, baseUrl, log: () => {} }),
      /did not contain/,
    );
  } finally {
    server.close();
  }
  assertStagedAbsent(outputDir, cacheDir, archiveName);
});
test("a missing bin/node member is rejected", async () => {
  const { archive, sha256 } = makeArchive({ includeNode: false });
  const manifest = manifestFor(archive, sha256);
  const { server, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  seedOutputs(outputDir, cacheDir, archiveName);
  try {
    await assert.rejects(
      stage({ manifest, target: "test-target", outputDir, cacheDir, baseUrl, log: () => {} }),
      /did not contain/,
    );
  } finally {
    server.close();
  }
  assertStagedAbsent(outputDir, cacheDir, archiveName);
});

test("an HTTP error removes pre-existing outputs and the archive, then a retry succeeds", async () => {
  const { archive, sha256 } = makeArchive();
  const { server, requests, baseUrl } = await serve404ThenArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  seedOutputs(outputDir, cacheDir, archiveName);
  try {
    await assert.rejects(
      stage({
        manifest: manifestFor(archive, sha256),
        target: "test-target",
        outputDir,
        cacheDir,
        baseUrl,
        log: () => {},
      }),
      /Node download failed: 404/,
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(requests.count, 1);

    const result = await stage({
      manifest: manifestFor(archive, sha256),
      target: "test-target",
      outputDir,
      cacheDir,
      baseUrl,
      log: () => {},
    });
    assert.equal(requests.count, 2);
    assert.equal(
      execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
  } finally {
    server.close();
  }
});

test("an interrupted download removes pre-existing outputs and the archive", async () => {
  const server = createServer((_request, response) => {
    response.writeHead(200, { "content-type": "application/gzip", "content-length": "1000" });
    response.write(Buffer.from("partial"));
    response.destroy();
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const { port } = server.address();
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = "node-v26.14.0-test-target.tar.gz";
  seedOutputs(outputDir, cacheDir, archiveName);
  try {
    await assert.rejects(
      stage({
        manifest: manifestFor(archiveName, "0".repeat(64)),
        target: "test-target",
        outputDir,
        cacheDir,
        baseUrl: `http://127.0.0.1:${port}`,
        log: () => {},
      }),
    );
  } finally {
    server.close();
  }
  assertStagedAbsent(outputDir, cacheDir, archiveName);
});

test("a structurally invalid archive is removed and a retry downloads again", async () => {
  const bad = makeArchive({ license: false });
  const good = makeArchive();
  const { server, requests, baseUrl } = await serveSequence([bad.archive, good.archive]);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const cached = join(cacheDir, bad.archive.split("/").pop());
  seedOutputs(outputDir, cacheDir, bad.archive.split("/").pop());
  try {
    await assert.rejects(
      stage({
        manifest: manifestFor(bad.archive, bad.sha256),
        target: "test-target",
        outputDir,
        cacheDir,
        baseUrl,
        log: () => {},
      }),
      /did not contain/,
    );
    assert.equal(existsSync(cached), false, "the invalid archive must not be cached");
    assertStagedAbsent(outputDir, cacheDir, bad.archive.split("/").pop());
    assert.equal(requests.count, 1);

    const result = await stage({
      manifest: manifestFor(good.archive, good.sha256),
      target: "test-target",
      outputDir,
      cacheDir,
      baseUrl,
      log: () => {},
    });
    assert.equal(requests.count, 2, "the retry must download instead of reusing a bad archive");
    assert.equal(result.destination, join(outputDir, EXECUTABLE_NAME));
    assert.equal(
      execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
  } finally {
    server.close();
  }
});

test("staged output and LICENSE directories are removed recursively before a retry", async () => {
  const { archive, sha256 } = makeArchive();
  const manifest = manifestFor(archive, sha256);
  const { server, requests, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  mkdirSync(join(outputDir, EXECUTABLE_NAME, "stale"), { recursive: true });
  writeFileSync(join(outputDir, EXECUTABLE_NAME, "stale", "leftover"), "stale runtime\n");
  mkdirSync(join(outputDir, LICENSE_NAME, "stale"), { recursive: true });
  writeFileSync(join(outputDir, LICENSE_NAME, "stale", "leftover"), "stale license\n");
  seedCachedArchive(cacheDir, archive);
  try {
    await assert.rejects(
      stage(stageArgs(manifest, outputDir, cacheDir, baseUrl)),
      isEisdir,
      "the copy failure must be reported instead of the cleanup error",
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(requests.count, 0, "the seeded archive must be reused");

    const result = await stage(stageArgs(manifest, outputDir, cacheDir, baseUrl));
    assert.equal(requests.count, 1, "the retry must download after the archive was removed");
    assert.equal(
      execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
    assert.equal(readFileSync(result.license, "utf8"), "Node.js license\n");
  } finally {
    server.close();
  }
});

test("a symlinked staged output is atomically replaced without following its target", async () => {
  const { archive, sha256 } = makeArchive();
  const manifest = manifestFor(archive, sha256);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const external = tempRoot("external");
  writeFileSync(join(external, "keep"), "keep\n");
  mkdirSync(outputDir, { recursive: true });
  symlinkSync(external, join(outputDir, EXECUTABLE_NAME));
  seedCachedArchive(cacheDir, archive);
  const result = await stage(stageArgs(manifest, outputDir, cacheDir, "http://127.0.0.1:1"));
  assert.equal(readFileSync(join(external, "keep"), "utf8"), "keep\n");
  assert.equal(lstatSync(result.destination).isFile(), true);
  assert.equal(execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(), "v26.14.0");
});

test("a symlinked output, a LICENSE directory and a symlinked archive are cleaned independently", async () => {
  const { archive, sha256 } = makeArchive();
  const manifest = manifestFor(archive, sha256);
  const { server, requests, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  const external = tempRoot("external");
  writeFileSync(join(external, "keep"), "keep\n");
  writeFileSync(join(external, archiveName), readFileSync(archive));
  mkdirSync(outputDir, { recursive: true });
  symlinkSync(external, join(outputDir, EXECUTABLE_NAME));
  mkdirSync(join(outputDir, LICENSE_NAME, "stale"), { recursive: true });
  writeFileSync(join(outputDir, LICENSE_NAME, "stale", "leftover"), "stale license\n");
  mkdirSync(cacheDir, { recursive: true });
  symlinkSync(join(external, archiveName), join(cacheDir, archiveName));
  try {
    await assert.rejects(
      stage(stageArgs(manifest, outputDir, cacheDir, baseUrl)),
      isEisdir,
      "the copy through the directory symlink fails",
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(existsSync(join(external, "keep")), true);
    assert.equal(
      existsSync(join(external, archiveName)),
      true,
      "cleanup must unlink the archive symlink, not its target",
    );

    const result = await stage(stageArgs(manifest, outputDir, cacheDir, baseUrl));
    assert.equal(requests.count, 1);
    assert.equal(lstatSync(result.destination).isFile(), true);
    assert.equal(readFileSync(result.license, "utf8"), "Node.js license\n");
    assert.equal(
      execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
  } finally {
    server.close();
  }
});

test("cleanup is safe when no staged path exists", async () => {
  const bad = makeArchive({ license: false });
  const { server, baseUrl } = await serveArchive(bad.archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = bad.archive.split("/").pop();
  seedCachedArchive(cacheDir, bad.archive);
  try {
    await assert.rejects(
      stage(stageArgs(manifestFor(bad.archive, bad.sha256), outputDir, cacheDir, baseUrl)),
      /did not contain/,
    );
  } finally {
    server.close();
  }
  assertStagedAbsent(outputDir, cacheDir, archiveName);
});

test("a directory at the archive path is cleaned on every attempt, then a retry downloads", async () => {
  const { archive, sha256 } = makeArchive();
  const manifest = manifestFor(archive, sha256);
  const { server, requests, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  const cached = join(cacheDir, archiveName);
  const seedOutputsOnly = () => {
    mkdirSync(outputDir, { recursive: true });
    writeFileSync(join(outputDir, EXECUTABLE_NAME), "old runtime\n");
    writeFileSync(join(outputDir, LICENSE_NAME), "old license\n");
  };
  const seedArchiveDirectory = () => {
    mkdirSync(cached, { recursive: true });
    writeFileSync(join(cached, "stale"), "stale archive\n");
  };
  seedOutputsOnly();
  seedArchiveDirectory();
  try {
    await assert.rejects(
      stage(stageArgs(manifest, outputDir, cacheDir, baseUrl)),
      isEisdir,
      "reading a directory archive fails with the original EISDIR",
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(requests.count, 0, "a failed cache read must not download");

    seedOutputsOnly();
    seedArchiveDirectory();
    await assert.rejects(
      stage(stageArgs(manifest, outputDir, cacheDir, baseUrl)),
      isEisdir,
      "a consecutive attempt cleans the recreated directory again",
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(requests.count, 0);

    const result = await stage(stageArgs(manifest, outputDir, cacheDir, baseUrl));
    assert.equal(requests.count, 1, "the retry must download after cleanup");
    assert.equal(
      execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
    assert.equal(readFileSync(result.license, "utf8"), "Node.js license\n");
  } finally {
    server.close();
  }
});

test("a directory symlink at the archive path is unlinked on every attempt, then a retry downloads", async () => {
  const { archive, sha256 } = makeArchive();
  const manifest = manifestFor(archive, sha256);
  const { server, requests, baseUrl } = await serveArchive(archive);
  const outputDir = join(tempRoot("output"), "node");
  const cacheDir = join(tempRoot("cache"), "node");
  const archiveName = archive.split("/").pop();
  const cached = join(cacheDir, archiveName);
  const external = tempRoot("external");
  writeFileSync(join(external, "keep"), "keep\n");
  const seedOutputsOnly = () => {
    mkdirSync(outputDir, { recursive: true });
    writeFileSync(join(outputDir, EXECUTABLE_NAME), "old runtime\n");
    writeFileSync(join(outputDir, LICENSE_NAME), "old license\n");
  };
  const seedArchiveSymlink = () => {
    mkdirSync(cacheDir, { recursive: true });
    symlinkSync(external, cached);
  };
  seedOutputsOnly();
  seedArchiveSymlink();
  try {
    await assert.rejects(
      stage(stageArgs(manifest, outputDir, cacheDir, baseUrl)),
      isEisdir,
      "reading through the directory symlink fails with the original EISDIR",
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(existsSync(join(external, "keep")), true, "cleanup must not follow the symlink");
    assert.equal(requests.count, 0);

    seedOutputsOnly();
    seedArchiveSymlink();
    await assert.rejects(
      stage(stageArgs(manifest, outputDir, cacheDir, baseUrl)),
      isEisdir,
      "a consecutive attempt cleans the recreated symlink again",
    );
    assertStagedAbsent(outputDir, cacheDir, archiveName);
    assert.equal(existsSync(join(external, "keep")), true);
    assert.equal(requests.count, 0);

    const result = await stage(stageArgs(manifest, outputDir, cacheDir, baseUrl));
    assert.equal(requests.count, 1);
    assert.equal(lstatSync(result.destination).isFile(), true);
    assert.equal(
      execFileSync(result.destination, ["--version"], { encoding: "utf8" }).trim(),
      "v26.14.0",
    );
    assert.equal(readFileSync(result.license, "utf8"), "Node.js license\n");
    assert.equal(existsSync(join(external, "keep")), true);
  } finally {
    server.close();
  }
});


test("staging replaces the executable without writing the previous inode", async () => {
  const { archive, sha256 } = makeArchive();
  const manifest = manifestFor(archive, sha256);
  const outputDir = join(tempRoot("atomic-output"), "node");
  const cacheDir = join(tempRoot("atomic-cache"), "node");
  mkdirSync(outputDir, { recursive: true });
  const destination = join(outputDir, EXECUTABLE_NAME);
  const oldInode = join(outputDir, "previous-inode");
  writeFileSync(destination, "previous running executable");
  linkSync(destination, oldInode);
  seedCachedArchive(cacheDir, archive);
  await stage(stageArgs(manifest, outputDir, cacheDir, "http://127.0.0.1:1"));
  assert.equal(readFileSync(oldInode, "utf8"), "previous running executable");
  assert.notEqual(lstatSync(destination).ino, lstatSync(oldInode).ino);
  assert.equal(execFileSync(destination, ["--version"], { encoding: "utf8" }).trim(), "v26.14.0");
});
