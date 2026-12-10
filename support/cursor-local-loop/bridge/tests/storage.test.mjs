import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";

import runtime from "../../index.cjs";
import storageModule from "../storage.cjs";
import entrypoint from "../entrypoint.cjs";
import { createClientBlobStore } from "../client_blobs.cjs";

const { createHostStorage, createDurableStorageBackend } = storageModule;
const { createSessionHost } = entrypoint;

function temporaryDirectory(name = "local-loop-storage-") {
  return fs.mkdtempSync(path.join(os.tmpdir(), name));
}

function hashBytes(bytes) {
  return crypto.createHash("sha256").update(bytes).digest("hex");
}

function turnBytes(index) {
  // A ConversationTurnStructure with a single unknown varint field. It decodes
  // as a valid turn and gives each turn a distinct content hash.
  return Buffer.from([0xa0, 0x06, index]);
}

function turnId(index) {
  return Buffer.from(hashBytes(turnBytes(index)), "hex");
}

function conversation(turns, extra = {}) {
  return new runtime.ConversationStateStructure({ turns: turns.map(turnId), ...extra });
}

function history(turns, extra = {}) {
  return Buffer.from(conversation(turns, extra).toBinary());
}

function makeStorage(directory, options = {}) {
  const backend = createDurableStorageBackend({
    storageDir: directory,
    runtime,
    log: () => {},
    ...options,
  });
  return { backend, storage: createHostStorage({ backend }) };
}

function prepareInput(sessionId, initialHistory, resolver, extra = {}) {
  return {
    sessionId,
    requestId: "request-1",
    initialHistory,
    prefetchedBlobs: [],
    blobResolver: resolver,
    allowCreate: true,
    retryContext: "run",
    signal: new AbortController().signal,
    ...extra,
  };
}

function resolverFor(turns, behavior = "found") {
  const resolver = {
    calls: [],
    async getBlob(input) {
      resolver.calls.push(input.hash);
      if (behavior === "missing") return { status: "not_found" };
      if (behavior === "timeout") return { status: "timeout", message: "timed out" };
      if (behavior === "error") return { status: "error", message: "unavailable" };
      if (behavior === "throw") throw new Error("channel failed");
      const bytes = turns.map(turnBytes).find((candidate) => hashBytes(candidate) === input.hash);
      if (!bytes) return { status: "not_found" };
      if (behavior === "wrong-bytes") return { status: "found", bytes: Buffer.from("wrong") };
      return { status: "found", bytes };
    },
  };
  return resolver;
}

async function seedHost(directory, turns, options = {}) {
  const { storage } = makeStorage(directory, options);
  await storage.recoverLifecycle();
  const resolver = resolverFor(turns);
  const prepared = await storage.prepareSession(prepareInput("session", history(turns), resolver));
  assert.equal(prepared.status, "ready");
  await storage.consumePreparedSessionStore(prepared);
  await storage.closeSession("session");
  await storage.closeLifecycle();
}


function runtimeType(name) {
  const registry = new Map();
  const visit = (type) => {
    if (!type || typeof type !== "function" || typeof type.typeName !== "string" || registry.has(type.typeName)) return;
    registry.set(type.typeName, type);
    for (const field of type.fields?.list?.() ?? []) {
      if (field.T) visit(field.T);
      if (field.V) visit(field.V);
    }
  };
  for (const value of Object.values(runtime)) visit(value);
  return registry.get(name);
}

function protocolVarint(value) {
  const bytes = [];
  let remaining = value;
  while (remaining >= 0x80) {
    bytes.push((remaining & 0x7f) | 0x80);
    remaining = Math.floor(remaining / 128);
  }
  bytes.push(remaining);
  return Buffer.from(bytes);
}

function protocolBytesField(fieldNumber, bytes) {
  return Buffer.concat([protocolVarint((fieldNumber << 3) | 2), protocolVarint(bytes.length), bytes]);
}

function wrapAgentTurn(agentBytes) {
  return protocolBytesField(1, agentBytes);
}

function fixtureStore() {
  const blobs = new Map();
  return {
    blobs,
    put(bytes) {
      const value = Buffer.from(bytes);
      const hash = hashBytes(value);
      blobs.set(hash, value);
      return hash;
    },
    resolver() {
      const resolver = {
        calls: [],
        async getBlob(input) {
          resolver.calls.push(input.hash);
          const bytes = blobs.get(input.hash);
          return bytes === undefined ? { status: "not_found" } : { status: "found", bytes };
        },
      };
      return resolver;
    },
  };
}

function nestedTurnFixture({ includeData = true, prompt = false } = {}) {
  const store = fixtureStore();
  const Step = runtimeType("agent.v1.ConversationStep");
  const ToolCall = runtimeType("agent.v1.ToolCall");
  const ReadToolCall = runtimeType("agent.v1.ReadToolCall");
  const ReadToolResult = runtimeType("agent.v1.ReadToolResult");
  const ReadToolSuccess = runtimeType("agent.v1.ReadToolSuccess");
  const UserMessage = runtimeType("agent.v1.UserMessage");
  let dataHash;
  let promptHash;
  let stepHash;
  let agentBytes;
  if (prompt) {
    promptHash = store.put(Buffer.from("root-prompt-payload"));
    const nestedState = new runtime.ConversationStateStructure({
      rootPromptMessagesJson: [Buffer.from(promptHash, "hex")],
    });
    const nestedHash = store.put(Buffer.from(nestedState.toBinary()));
    const userHash = store.put(
      Buffer.from(new UserMessage({ conversationStateBlobId: Buffer.from(nestedHash, "hex") }).toBinary()),
    );
    agentBytes = protocolBytesField(1, Buffer.from(userHash, "hex"));
  } else {
    const data = Buffer.from("nested-step-data");
    dataHash = hashBytes(data);
    if (includeData) store.blobs.set(dataHash, data);
    const success = new ReadToolSuccess({
      output: { case: "dataBlobId", value: Buffer.from(dataHash, "hex") },
    });
    const result = new ReadToolResult({ result: { case: "success", value: success } });
    const read = new ReadToolCall({ result });
    const tool = new ToolCall({ tool: { case: "readToolCall", value: read } });
    const step = new Step({ message: { case: "toolCall", value: tool } });
    stepHash = store.put(Buffer.from(step.toBinary()));
    agentBytes = protocolBytesField(2, Buffer.from(stepHash, "hex"));
  }
  const turnHash = store.put(wrapAgentTurn(agentBytes));
  const stateBytes = Buffer.from(
    new runtime.ConversationStateStructure({ turns: [Buffer.from(turnHash, "hex")] }).toBinary(),
  );
  return { store, stateBytes, turnHash, stepHash, dataHash, promptHash };
}

function bareUserMessageFixture() {
  const store = fixtureStore();
  const UserMessage = runtimeType("agent.v1.UserMessage");
  const user = new UserMessage({ text: "bare user message", messageId: "message-1" });
  assert.equal(user.conversationStateBlobId.length, 0);
  const userHash = store.put(Buffer.from(user.toBinary()));
  const turnHash = store.put(wrapAgentTurn(protocolBytesField(1, Buffer.from(userHash, "hex"))));
  const stateBytes = Buffer.from(
    new runtime.ConversationStateStructure({ turns: [Buffer.from(turnHash, "hex")] }).toBinary(),
  );
  return { store, stateBytes, userHash };
}

async function seedHostState(directory, stateBytes, resolver, options = {}) {
  const { storage } = makeStorage(directory, options);
  await storage.recoverLifecycle();
  const prepared = await storage.prepareSession(prepareInput("session", stateBytes, resolver));
  assert.equal(prepared.status, "ready");
  await storage.consumePreparedSessionStore(prepared);
  await storage.closeSession("session");
  await storage.closeLifecycle();
}

function tempNames(directory) {
  const sessions = path.join(directory, "sessions");
  if (!fs.existsSync(sessions)) return [];
  return fs.readdirSync(sessions).filter((name) => name.startsWith("."));
}

function readMeta(directory, sessionId = "session") {
  return JSON.parse(fs.readFileSync(path.join(directory, "sessions", sessionId, "meta.json"), "utf8"));
}

function writeMeta(directory, patch, sessionId = "session") {
  const file = path.join(directory, "sessions", sessionId, "meta.json");
  const current = JSON.parse(fs.readFileSync(file, "utf8"));
  fs.writeFileSync(file, JSON.stringify({ ...current, ...patch }));
}

function deleteHostBlob(directory, hash, sessionId = "session") {
  const db = new DatabaseSync(path.join(directory, "sessions", sessionId, "session.sqlite"));
  try {
    db.prepare("DELETE FROM cursorDiskKV WHERE key = ?").run(`agentKv:blob:${hash}`);
  } finally {
    db.close();
  }
}

function readManifest(directory, sessionId = "session") {
  const db = new DatabaseSync(path.join(directory, "sessions", sessionId, "session.sqlite"));
  try {
    for (const table of ["cursorDiskKV", "ItemTable"]) {
      const row = db.prepare(`SELECT value FROM ${table} WHERE key = ?`).get("agentHost:sessionManifest");
      if (row !== undefined) return JSON.parse(Buffer.from(row.value).toString("utf8"));
    }
    throw new Error("session manifest not found");
  } finally {
    db.close();
  }
}

function copySessionDir(directory, kind) {
  const source = path.join(directory, "sessions", "session");
  const target = path.join(
    directory,
    "sessions",
    `.session.${kind}-${crypto.randomUUID()}`,
  );
  fs.cpSync(source, target, { recursive: true });
  return target;
}

test("prefetched duplicates keep the first copy and reject conflicting bytes before any resolver call", async () => {
  const directory = temporaryDirectory();
  try {
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const bytes = turnBytes(1);
    const hash = hashBytes(bytes);
    const resolver = resolverFor([1]);
    const prepared = await storage.prepareSession(
      prepareInput("session", history([1]), resolver, {
        prefetchedBlobs: [
          { hash, bytes },
          { hash, bytes: Buffer.from(bytes) },
        ],
      }),
    );
    assert.equal(prepared.status, "ready");
    assert.equal(resolver.calls.length, 0);
    await storage.consumePreparedSessionStore(prepared);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }

  const conflicting = temporaryDirectory();
  try {
    const { storage } = makeStorage(conflicting);
    await storage.recoverLifecycle();
    const resolver = resolverFor([1]);
    const prepared = await storage.prepareSession(
      prepareInput("session", history([1]), resolver, {
        prefetchedBlobs: [
          { hash: hashBytes(turnBytes(1)), bytes: turnBytes(1) },
          { hash: hashBytes(turnBytes(1)), bytes: Buffer.from("different") },
        ],
      }),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-invalid");
    assert.equal(resolver.calls.length, 0);
    assert.equal(fs.existsSync(path.join(conflicting, "sessions", "session")), false);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(conflicting, { recursive: true, force: true });
  }
});

test("blob resolver results map to the fixed checkpoint errors and one GET per hash", async () => {
  const cases = [
    ["missing", "checkpoint-blob-missing"],
    ["timeout", "checkpoint-blob-timeout"],
    ["error", "checkpoint-blob-unavailable"],
    ["throw", "checkpoint-blob-unavailable"],
    ["wrong-bytes", "checkpoint-invalid"],
  ];
  for (const [behavior, code] of cases) {
    const directory = temporaryDirectory();
    try {
      const { storage } = makeStorage(directory, { blobDeadlineMs: 100 });
      await storage.recoverLifecycle();
      const resolver = resolverFor([1], behavior);
      const prepared = await storage.prepareSession(prepareInput("session", history([1]), resolver));
      assert.equal(prepared.status, "error", behavior);
      assert.equal(prepared.error.code, code, behavior);
      assert.equal(resolver.calls.length, 1, behavior);
      assert.equal(fs.existsSync(path.join(directory, "sessions", "session")), false, behavior);
      await storage.closeLifecycle();
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }

  const directory = temporaryDirectory();
  try {
    const { storage } = makeStorage(directory, { blobDeadlineMs: 20 });
    await storage.recoverLifecycle();
    const resolver = { calls: 0, getBlob: () => new Promise(() => {}) };
    const started = Date.now();
    const prepared = await storage.prepareSession(prepareInput("session", history([1]), resolver));
    const elapsed = Date.now() - started;
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-blob-timeout");
    assert.ok(elapsed >= 15, `deadline fired too early: ${elapsed}ms`);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }

  const repeated = temporaryDirectory();
  try {
    const { storage } = makeStorage(repeated);
    await storage.recoverLifecycle();
    const resolver = resolverFor([1]);
    const shared = conversation([1]);
    shared.turns = [turnId(1), turnId(1)];
    const prepared = await storage.prepareSession(
      prepareInput("session", Buffer.from(shared.toBinary()), resolver),
    );
    assert.equal(prepared.status, "ready");
    assert.equal(resolver.calls.length, 1);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(repeated, { recursive: true, force: true });
  }
});

test("prepare cancellation is durable-zero and consume is single-use", async () => {
  const directory = temporaryDirectory();
  try {
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const aborted = new AbortController();
    aborted.abort();
    const resolver = resolverFor([1]);
    const prepared = await storage.prepareSession(
      prepareInput("session", history([1]), resolver, { signal: aborted.signal }),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "request-cancelled");
    assert.equal(resolver.calls.length, 0);
    assert.deepEqual(tempNames(directory), []);
    assert.equal(fs.existsSync(path.join(directory, "sessions", "session")), false);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }

  const during = temporaryDirectory();
  try {
    const { storage } = makeStorage(during);
    await storage.recoverLifecycle();
    const controller = new AbortController();
    const resolver = {
      calls: 0,
      getBlob: () => new Promise(() => {}),
    };
    const pending = storage.prepareSession(
      prepareInput("session", history([1]), resolver, { signal: controller.signal }),
    );
    await new Promise((resolve) => setTimeout(resolve, 10));
    controller.abort();
    const prepared = await pending;
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "request-cancelled");
    assert.deepEqual(tempNames(during), []);
    assert.equal(fs.existsSync(path.join(during, "sessions", "session")), false);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(during, { recursive: true, force: true });
  }

  const consumeDirectory = temporaryDirectory();
  try {
    const { storage } = makeStorage(consumeDirectory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("session", history([1]), resolverFor([1])),
    );
    assert.equal(prepared.status, "ready");
    await storage.consumePreparedSessionStore(prepared);
    await assert.rejects(() => storage.consumePreparedSessionStore(prepared), /already consumed/);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(consumeDirectory, { recursive: true, force: true });
  }
});

test("empty without create is refused before resolver and before any durable write", async () => {
  const directory = temporaryDirectory();
  try {
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const resolver = resolverFor([]);
    const prepared = await storage.prepareSession(
      prepareInput("session", Buffer.alloc(0), resolver, { allowCreate: false }),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-create-forbidden");
    assert.equal(prepared.error.retry, "never");
    assert.equal(resolver.calls.length, 0);
    assert.equal(fs.existsSync(path.join(directory, "sessions", "session")), false);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("client checkpoint replacement keeps title, archive, workspace and creation metadata", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const active = path.join(directory, "sessions", "session");
    const metaPath = path.join(active, "meta.json");
    const meta = JSON.parse(fs.readFileSync(metaPath, "utf8"));
    fs.writeFileSync(
      metaPath,
      JSON.stringify({
        ...meta,
        title: "kept title",
        isArchived: true,
        workspacePaths: ["/workspace/a"],
        updatedAtMs: 1234,
      }),
    );
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("session", history([3]), resolverFor([3])),
    );
    assert.equal(prepared.status, "ready");
    const store = await storage.consumePreparedSessionStore(prepared);
    assert.deepEqual(Buffer.from(store.getConversationState().toBinary()), history([3]));
    const replaced = JSON.parse(fs.readFileSync(metaPath, "utf8"));
    assert.equal(replaced.title, "kept title");
    assert.equal(replaced.isArchived, true);
    assert.deepEqual(replaced.workspacePaths, ["/workspace/a"]);
    assert.equal(replaced.createdAtMs, meta.createdAtMs);
    assert.equal(replaced.updatedAtMs, 1234);
    assert.notEqual(replaced.latestRootBlobIdHex, meta.latestRootBlobIdHex);
    assert.equal(replaced.latestRootBlobIdHex, hashBytes(history([3])));
    assert.equal(fs.existsSync(path.join(directory, "sessions", "session", "replace.json")), false);
    assert.deepEqual(tempNames(directory), []);
    await storage.closeSession("session");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

async function assertActiveHistory(directory, turns) {
  const { storage } = makeStorage(directory);
  await storage.recoverLifecycle();
  const snapshot = await storage.exportLatestCheckpoint("session");
  assert.deepEqual(snapshot.history, history(turns));
  await storage.closeLifecycle();
}

test("every pre-commit replace fault restores the old store and its metadata", async () => {
  const faults = [
    "beforeCloseHandles",
    "beforeFsync",
    "afterFsync",
    "beforeCheckpoint",
    "beforeRenameOld",
    "afterRenameOld",
    "beforeRenameStaging",
    "afterRenameStaging",
    "beforeReopen",
    "afterReopen",
  ];
  for (const fault of faults) {
    const directory = temporaryDirectory();
    try {
      await seedHost(directory, [1]);
      writeMeta(directory, { title: "old title", isArchived: true, workspacePaths: ["/old"], updatedAtMs: 1234 });
      const createdAtMs = readMeta(directory).createdAtMs;
      let fired = false;
      const { storage } = makeStorage(directory, {
        faults: {
          [fault]() {
            if (fired) return;
            fired = true;
            throw new Error(`injected ${fault}`);
          },
        },
      });
      await storage.recoverLifecycle();
      const prepared = await storage.prepareSession(
        prepareInput("session", history([3]), resolverFor([3])),
      );
      assert.equal(prepared.status, "ready", fault);
      await assert.rejects(
        () => storage.consumePreparedSessionStore(prepared),
        (error) => error.code === "storage-recovery-failed",
        fault,
      );
      assert.equal(fired, true, fault);
      assert.deepEqual(tempNames(directory), [], fault);
      await storage.closeLifecycle();
      const reopened = makeStorage(directory);
      const recovery = await reopened.storage.recoverLifecycle();
      assert.deepEqual(recovery.failures, [], fault);
      await reopened.storage.closeLifecycle();
      await assertActiveHistory(directory, [1]);
      const meta = readMeta(directory);
      assert.equal(meta.title, "old title", fault);
      assert.equal(meta.isArchived, true, fault);
      assert.deepEqual(meta.workspacePaths, ["/old"], fault);
      assert.equal(meta.createdAtMs, createdAtMs, fault);
      assert.equal(meta.updatedAtMs, 1234, fault);
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }
});

test("post-commit cleanup faults keep the new store and recovery removes leftovers", async () => {
  const faults = ["beforeMarkerCleanup", "beforeDeleteBackup", "afterDeleteBackup"];
  for (const fault of faults) {
    const directory = temporaryDirectory();
    try {
      await seedHost(directory, [1]);
      writeMeta(directory, { title: "old title", isArchived: true, workspacePaths: ["/old"], updatedAtMs: 1234 });
      const createdAtMs = readMeta(directory).createdAtMs;
      let fired = false;
      const { storage } = makeStorage(directory, {
        faults: {
          [fault]() {
            if (fired) return;
            fired = true;
            throw new Error(`injected ${fault}`);
          },
        },
      });
      await storage.recoverLifecycle();
      const prepared = await storage.prepareSession(
        prepareInput("session", history([3]), resolverFor([3])),
      );
      assert.equal(prepared.status, "ready", fault);
      const store = await storage.consumePreparedSessionStore(prepared);
      assert.deepEqual(Buffer.from(store.getConversationState().toBinary()), history([3]), fault);
      assert.equal(fired, true, fault);
      if (fault === "beforeDeleteBackup") {
        assert.equal(tempNames(directory).length, 1, "the old backup must still exist before cleanup");
      }
      const snapshot = await storage.exportLatestCheckpoint("session");
      assert.deepEqual(snapshot.history, history([3]), fault);
      assert.equal(readMeta(directory).title, "old title", fault);
      await storage.closeSession("session");
      await storage.closeLifecycle();
      const reopened = makeStorage(directory);
      const recovery = await reopened.storage.recoverLifecycle();
      assert.deepEqual(recovery.failures, [], fault);
      await reopened.storage.closeLifecycle();
      await assertActiveHistory(directory, [3]);
      assert.deepEqual(tempNames(directory), [], fault);
      const meta = readMeta(directory);
      assert.equal(meta.title, "old title", fault);
      assert.equal(meta.isArchived, true, fault);
      assert.deepEqual(meta.workspacePaths, ["/old"], fault);
      assert.equal(meta.createdAtMs, createdAtMs, fault);
      assert.equal(meta.updatedAtMs, 1234, fault);
      assert.equal(fs.existsSync(path.join(directory, "sessions", "session", "replace.json")), false, fault);
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }
});

test("prepare seed faults leave the active store unchanged", async () => {
  for (const fault of ["beforeSeed", "afterSeed"]) {
    const directory = temporaryDirectory();
    try {
      await seedHost(directory, [1]);
      writeMeta(directory, { title: "old title" });
      let fired = false;
      const { storage } = makeStorage(directory, {
        faults: {
          [fault]() {
            if (fired) return;
            fired = true;
            throw new Error(`injected ${fault}`);
          },
        },
      });
      await storage.recoverLifecycle();
      const prepared = await storage.prepareSession(
        prepareInput("session", history([3]), resolverFor([3])),
      );
      assert.equal(prepared.status, "error", fault);
      assert.equal(fired, true, fault);
      assert.deepEqual(tempNames(directory), [], fault);
      await storage.closeLifecycle();
      await assertActiveHistory(directory, [1]);
      assert.equal(readMeta(directory).title, "old title", fault);
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }
});

test("startup recovery rolls back prepare-only staging and commits a prepared replacement", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const first = makeStorage(directory);
    await first.storage.recoverLifecycle();
    const prepared = await first.backend.prepareSession(
      prepareInput("session", history([3]), resolverFor([3])),
    );
    assert.equal(prepared.status, "ready");
    // Abandon the preparation without consume: this is the prepare-only crash.
    const staged = tempNames(directory);
    assert.equal(staged.length, 1);
    first.backend.abandonForTest();

    const recovered = makeStorage(directory);
    const result = await recovered.storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.rolledBack, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    const snapshot = await recovered.storage.exportLatestCheckpoint("session");
    assert.deepEqual(snapshot.history, history([1]));
    await recovered.storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }

  const commitDirectory = temporaryDirectory();
  try {
    await seedHost(commitDirectory, [1]);
    const backend = createDurableStorageBackend({
      storageDir: commitDirectory,
      runtime,
      log: () => {},
    });
    await backend.recoverLifecycle();
    const prepared = await backend.prepareSession(prepareInput("session", history([3]), resolverFor([3])));
    assert.equal(prepared.status, "ready");
    const stagingRoot = prepared.staging.root;
    const active = path.join(commitDirectory, "sessions", "session");
    const backup = path.join(commitDirectory, "sessions", ".session.backup-00000000-0000-4000-8000-000000000000");
    fs.writeFileSync(path.join(stagingRoot, "replace.json"), JSON.stringify({
      schemaVersion: 1,
      sessionId: "session",
      staging: stagingRoot,
      backup,
      phase: "prepared",
      createdAtMs: Date.now(),
    }));
    fs.renameSync(active, backup);
    backend.abandonForTest();

    const recovered = makeStorage(commitDirectory);
    const result = await recovered.storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.committed, ["session"]);
    const snapshot = await recovered.storage.exportLatestCheckpoint("session");
    assert.deepEqual(snapshot.history, history([3]));
    assert.deepEqual(tempNames(commitDirectory), []);
    await recovered.storage.closeLifecycle();
  } finally {
    fs.rmSync(commitDirectory, { recursive: true, force: true });
  }
});

test("unknown temp state blocks recovery instead of guessing", async () => {
  const directory = temporaryDirectory();
  try {
    fs.mkdirSync(path.join(directory, "sessions", ".session.staging-00000000-0000-4000-8000-000000000000"), {
      recursive: true,
    });
    fs.writeFileSync(
      path.join(directory, "sessions", ".session.staging-00000000-0000-4000-8000-000000000000", "replace.json"),
      "{not-json",
    );
    const { storage } = makeStorage(directory);
    await assert.rejects(
      () => storage.recoverLifecycle(),
      (error) => error.code === "storage-recovery-failed",
    );
    const prepared = await storage.prepareSession(prepareInput("session", history([1]), resolverFor([1])));
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "storage-recovery-failed");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("export returns the committed history and a hash-validated blob closure", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1, 2]);
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.deepEqual(snapshot.history, history([1, 2]));
    assert.equal(snapshot.lastEventId, null);
    assert.ok(snapshot.blobs.length >= 2);
    for (const blob of snapshot.blobs) {
      assert.equal(hashBytes(blob.bytes), blob.hash);
    }
    assert.ok(snapshot.blobs.some((blob) => blob.hash === hashBytes(turnBytes(1))));
    assert.ok(snapshot.blobs.some((blob) => blob.hash === hashBytes(turnBytes(2))));
    await assert.rejects(
      () => storage.exportLatestCheckpoint("missing"),
      (error) => error.code === "stale-request",
    );
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("a missing initialHistory is rejected without creating a store", async () => {
  const directory = temporaryDirectory();
  try {
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("session", undefined, resolverFor([1])),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-invalid");
    assert.equal(fs.existsSync(path.join(directory, "sessions", "session")), false);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});
test("durable storage refuses a runtime without the required symbols or anchors", () => {
  const directory = temporaryDirectory();
  try {
    assert.throws(
      () =>
        createDurableStorageBackend({
          storageDir: directory,
          runtime: { ...runtime, AgentHostStorage: undefined },
        }),
      /AgentHostStorage/,
    );
    class BrokenRegistry {}
    assert.throws(
      () =>
        createDurableStorageBackend({
          storageDir: directory,
          runtime: { ...runtime, HostSessionRegistry: BrokenRegistry },
        }),
      /HostSessionRegistry\.prepareSession/,
    );
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("linear host stores preserve their layout across client checkpoints", async () => {
  const directory = temporaryDirectory();
  try {
    const clock = {
      now: () => Date.now(),
      schedule: (ms, fn) => {
        const timer = setTimeout(fn, ms);
        return { dispose: () => clearTimeout(timer) };
      },
    };
    const log = { info: () => {}, warn: () => {}, error: () => {} };
    const hostStorage = new runtime.AgentHostStorage(directory);
    const registry = new runtime.HostSessionRegistry({
      storage: hostStorage,
      log,
      clock,
      rootLayout: "linear",
    });
    const seeded = await registry.prepareSession({
      sessionId: "linear",
      initialHistory: history([1]),
      allowCreate: true,
      legacyGetBlob: async (blobId) => {
        const bytes = turnBytes(1);
        return Buffer.from(blobId).toString("hex") === hashBytes(bytes) ? bytes : undefined;
      },
    });
    assert.equal(seeded.kind, "seeded");
    registry.consumePreparedSessionStore("linear").dispose();
    registry.dispose();

    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const resolver = resolverFor([1]);
    const initial = await storage.prepareSession(prepareInput("linear", history([1]), resolver));
    assert.equal(initial.status, "ready");
    assert.equal(resolver.calls.length, 0, "durable blobs satisfy the client closure");
    const store = await storage.consumePreparedSessionStore(initial);
    const snapshot = await storage.exportLatestCheckpoint("linear");
    assert.deepEqual(snapshot.history, history([1]));
    assert.ok(snapshot.blobs.some((blob) => blob.hash === hashBytes(turnBytes(1))));
    for (const blob of snapshot.blobs) assert.equal(hashBytes(blob.bytes), blob.hash);
    assert.deepEqual(Buffer.from(store.getConversationState().toBinary()), history([1]));
    await storage.closeSession("linear");

    const next = await storage.prepareSession(prepareInput("linear", history([3]), resolverFor([3])));
    assert.equal(next.status, "ready");
    const replaced = await storage.consumePreparedSessionStore(next);
    assert.deepEqual(Buffer.from(replaced.getConversationState().toBinary()), history([3]));
    assert.equal(readManifest(directory, "linear").manifestVersion, 2);
    const replacedSnapshot = await storage.exportLatestCheckpoint("linear");
    assert.deepEqual(replacedSnapshot.history, history([3]));
    assert.ok(replacedSnapshot.blobs.some((blob) => blob.hash === hashBytes(turnBytes(3))));
    for (const blob of replacedSnapshot.blobs) assert.equal(hashBytes(blob.bytes), blob.hash);
    await storage.closeSession("linear");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("client reads enter the durable store only with an acknowledged checkpoint", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(prepareInput("session", history([1]), resolverFor([1])));
    const snapshotStore = await storage.consumePreparedSessionStore(prepared);
    const binding = createClientBlobStore(snapshotStore);
    const client = new runtime.InMemoryBlobStore();
    const ctx = runtime.createContext();
    await client.setBlob(ctx, turnId(2), turnBytes(2));
    const release = binding.bind(client);
    assert.deepEqual(Buffer.from(await binding.store.getBlobStore().getBlob(ctx, turnId(2))), turnBytes(2));
    assert.equal(await snapshotStore.getBlobStore().getBlob(ctx, turnId(2)), undefined);
    await binding.store.handleCheckpoint(ctx, conversation([1, 2]));
    release();
    const exported = await storage.exportLatestCheckpoint("session");
    assert.deepEqual(exported.history, history([1, 2]));
    assert.ok(exported.blobs.some(blob => blob.hash === hashBytes(turnBytes(2))));
    await storage.closeSession("session");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("valid active plus a stale backup is cleaned without blocking recovery", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    writeMeta(directory, { title: "old title", isArchived: true, workspacePaths: ["/old"] });
    copySessionDir(directory, "backup");
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.rolledBack, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    await storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
    assert.equal(readMeta(directory).title, "old title");
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("invalid staging beside a valid active store is rolled back", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const staging = path.join(
      directory,
      "sessions",
      `.session.staging-${crypto.randomUUID()}`,
    );
    fs.mkdirSync(staging, { recursive: true });
    fs.writeFileSync(
      path.join(staging, "replace.json"),
      JSON.stringify({
        schemaVersion: 1,
        sessionId: "session",
        staging,
        backup: path.join(directory, "sessions", `.session.backup-${crypto.randomUUID()}`),
        phase: "prepared",
        createdAtMs: Date.now(),
      }),
    );
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.rolledBack, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    await storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("an unreadable active store is replaced by its valid backup", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    writeMeta(directory, { title: "old title", isArchived: true, workspacePaths: ["/old"] });
    copySessionDir(directory, "backup");
    fs.rmSync(path.join(directory, "sessions", "session", "session.sqlite"));
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.committed, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    await storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
    assert.equal(readMeta(directory).title, "old title");
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("a crash after staging became active restores old metadata from the backup", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    writeMeta(directory, { title: "old title", isArchived: true, workspacePaths: ["/old"], updatedAtMs: 1234 });
    const createdAtMs = readMeta(directory).createdAtMs;
    const backend = createDurableStorageBackend({
      storageDir: directory,
      runtime,
      log: () => {},
    });
    await backend.recoverLifecycle();
    const prepared = await backend.prepareSession(
      prepareInput("session", history([3]), resolverFor([3])),
    );
    assert.equal(prepared.status, "ready");
    const stagingRoot = prepared.staging.root;
    const active = path.join(directory, "sessions", "session");
    const backup = path.join(directory, "sessions", `.session.backup-${crypto.randomUUID()}`);
    fs.writeFileSync(
      path.join(stagingRoot, "replace.json"),
      JSON.stringify({
        schemaVersion: 1,
        sessionId: "session",
        staging: stagingRoot,
        backup,
        phase: "prepared",
        createdAtMs: Date.now(),
      }),
    );
    fs.renameSync(active, backup);
    fs.renameSync(path.join(stagingRoot, "sessions", "session"), active);
    fs.rmSync(stagingRoot, { recursive: true, force: true });
    backend.abandonForTest();

    const recovered = makeStorage(directory);
    const result = await recovered.storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.rolledBack, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    await recovered.storage.closeLifecycle();
    await assertActiveHistory(directory, [3]);
    const meta = readMeta(directory);
    assert.equal(meta.title, "old title");
    assert.equal(meta.isArchived, true);
    assert.deepEqual(meta.workspacePaths, ["/old"]);
    assert.equal(meta.createdAtMs, createdAtMs);
    assert.equal(meta.updatedAtMs, 1234);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("metadata falls back to the store listing projection when the sidecar is missing", async () => {
  const directory = temporaryDirectory();
  let storage;
  try {
    await seedHost(directory, [1]);
    const writer = makeStorage(directory);
    await writer.storage.recoverLifecycle();
    const prepared = await writer.storage.prepareSession(
      prepareInput("session", history([1]), resolverFor([1])),
    );
    const store = await writer.storage.consumePreparedSessionStore(prepared);
    store.writeListingProjection({ title: "projection title", isArchived: true });
    await writer.storage.closeSession("session");
    await writer.storage.closeLifecycle();
    fs.rmSync(path.join(directory, "sessions", "session", "meta.json"));

    ({ storage } = makeStorage(directory));
    await storage.recoverLifecycle();
    const replaced = await storage.prepareSession(
      prepareInput("session", history([3]), resolverFor([3])),
    );
    assert.equal(replaced.status, "ready");
    await storage.consumePreparedSessionStore(replaced);
    const meta = readMeta(directory);
    assert.equal(meta.title, "projection title");
    assert.equal(meta.isArchived, true);
    await storage.closeSession("session");
    await storage.closeLifecycle();
  } finally {
    try {
      await storage?.closeLifecycle();
    } catch {}
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("export carries the caller event cursor and excludes inline json leaves from blobs", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const cursor = await storage.exportLatestCheckpoint("session", { lastEventId: "7" });
    assert.equal(cursor.lastEventId, "7");
    const noCursor = await storage.exportLatestCheckpoint("session");
    assert.equal(noCursor.lastEventId, null);
    for (const blob of noCursor.blobs) assert.equal(hashBytes(blob.bytes), blob.hash);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }

  const inlineDirectory = temporaryDirectory();
  try {
    const inline = Buffer.from(JSON.stringify({ role: "user", content: "inline" }));
    const state = new runtime.ConversationStateStructure({ rootPromptMessagesJson: [inline] });
    const encoded = Buffer.from(state.toBinary());
    const { storage } = makeStorage(inlineDirectory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("inline", encoded, resolverFor([])),
    );
    assert.equal(prepared.status, "ready");
    await storage.consumePreparedSessionStore(prepared);
    const snapshot = await storage.exportLatestCheckpoint("inline");
    assert.deepEqual(snapshot.history, encoded);
    assert.equal(
      snapshot.blobs.some((blob) => blob.hash === inline.toString("hex")),
      false,
    );
    for (const blob of snapshot.blobs) assert.equal(hashBytes(blob.bytes), blob.hash);
    await storage.closeSession("inline");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(inlineDirectory, { recursive: true, force: true });
  }
});

test("abort after prepare but before consume is durable-zero", async () => {
  const directory = temporaryDirectory();
  try {
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const controller = new AbortController();
    const prepared = await storage.prepareSession(
      prepareInput("session", history([1]), resolverFor([1]), { signal: controller.signal }),
    );
    assert.equal(prepared.status, "ready");
    controller.abort();
    await assert.rejects(
      () => storage.consumePreparedSessionStore(prepared),
      (error) => error.code === "request-cancelled",
    );
    assert.equal(fs.existsSync(path.join(directory, "sessions", "session")), false);
    assert.deepEqual(tempNames(directory), []);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("invalid active beside a valid backup is restored without blocking recovery", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    writeMeta(directory, {
      title: "old title",
      isArchived: true,
      workspacePaths: ["/old"],
      updatedAtMs: 1234,
    });
    const createdAtMs = readMeta(directory).createdAtMs;
    copySessionDir(directory, "backup");
    deleteHostBlob(directory, readManifest(directory).latestRootBlobIdHex);
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.committed, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    await storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
    const meta = readMeta(directory);
    assert.equal(meta.title, "old title");
    assert.equal(meta.isArchived, true);
    assert.deepEqual(meta.workspacePaths, ["/old"]);
    assert.equal(meta.createdAtMs, createdAtMs);
    assert.equal(meta.updatedAtMs, 1234);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("valid staging beside an invalid active and a backup rolls back to the backup", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    writeMeta(directory, {
      title: "old title",
      isArchived: true,
      workspacePaths: ["/old"],
      updatedAtMs: 4321,
    });
    const createdAtMs = readMeta(directory).createdAtMs;
    const backend = createDurableStorageBackend({
      storageDir: directory,
      runtime,
      log: () => {},
    });
    await backend.recoverLifecycle();
    const prepared = await backend.prepareSession(
      prepareInput("session", history([3]), resolverFor([3])),
    );
    assert.equal(prepared.status, "ready");
    const stagingRoot = prepared.staging.root;
    const backup = copySessionDir(directory, "backup");
    deleteHostBlob(directory, readManifest(directory).latestRootBlobIdHex);
    fs.writeFileSync(
      path.join(stagingRoot, "replace.json"),
      JSON.stringify({
        schemaVersion: 1,
        sessionId: "session",
        staging: stagingRoot,
        backup,
        phase: "preparing",
        createdAtMs: Date.now(),
      }),
    );
    backend.abandonForTest();

    const recovered = makeStorage(directory);
    const result = await recovered.storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.rolledBack, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    await recovered.storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
    const meta = readMeta(directory);
    assert.equal(meta.title, "old title");
    assert.equal(meta.isArchived, true);
    assert.deepEqual(meta.workspacePaths, ["/old"]);
    assert.equal(meta.createdAtMs, createdAtMs);
    assert.equal(meta.updatedAtMs, 4321);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("inline root prompts still require the complete turn closure", async () => {
  const directory = temporaryDirectory();
  try {
    const inline = Buffer.from(JSON.stringify({ role: "user", content: "inline" }));
    const state = new runtime.ConversationStateStructure({
      rootPromptMessagesJson: [inline],
      turns: [turnId(1)],
    });
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const resolver = resolverFor([]);
    const prepared = await storage.prepareSession(
      prepareInput("inline", Buffer.from(state.toBinary()), resolver),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-blob-missing");
    assert.ok(resolver.calls.includes(hashBytes(turnBytes(1))));
    assert.equal(fs.existsSync(path.join(directory, "sessions", "inline")), false);
    assert.deepEqual(tempNames(directory), []);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("closeSession is idempotent and a later prepare reopens the store", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const first = await storage.prepareSession(
      prepareInput("session", history([1]), resolverFor([1])),
    );
    await storage.consumePreparedSessionStore(first);
    await storage.closeSession("session");
    await storage.closeSession("session");
    const second = await storage.prepareSession(
      prepareInput("session", history([1]), resolverFor([1])),
    );
    assert.equal(second.status, "ready");
    await storage.closeSession("session");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("switch checkpoint errors request an explicit model retry", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const switching = await storage.prepareSession(
      prepareInput("session", history([2]), resolverFor([]), { retryContext: "switch" }),
    );
    assert.equal(switching.status, "error");
    assert.equal(switching.error.code, "checkpoint-blob-missing");
    assert.equal(switching.error.retry, "explicit-model");
    const running = await storage.prepareSession(
      prepareInput("session", history([2]), resolverFor([]), { retryContext: "run" }),
    );
    assert.equal(running.status, "error");
    assert.equal(running.error.code, "checkpoint-blob-missing");
    assert.equal(running.error.retry, "new-request");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("the storage shell rejects a checkpoint snapshot with unverified or duplicate blobs", async () => {
  const base = {
    async prepareSession() {
      throw new Error("unused");
    },
    async consumePreparedSessionStore() {
      throw new Error("unused");
    },
    async closeSession() {},
    async recoverLifecycle() {
      return { sessions: [], committed: [], rolledBack: [], failures: [] };
    },
    async closeLifecycle() {},
  };
  const invalid = createHostStorage({
    backend: {
      ...base,
      async exportLatestCheckpoint(sessionId) {
        return {
          sessionId,
          history: Buffer.alloc(0),
          blobs: [{ hash: "0".repeat(64), bytes: Buffer.from("not-the-hash") }],
          lastEventId: null,
        };
      },
    },
  });
  await assert.rejects(
    () => invalid.exportLatestCheckpoint("session"),
    (error) => error.code === "storage-recovery-failed",
  );
  const duplicate = createHostStorage({
    backend: {
      ...base,
      async exportLatestCheckpoint(sessionId) {
        const bytes = Buffer.from("blob");
        const hash = hashBytes(bytes);
        return {
          sessionId,
          history: Buffer.alloc(0),
          blobs: [{ hash, bytes }, { hash, bytes }],
          lastEventId: null,
        };
      },
    },
  });
  await assert.rejects(
    () => duplicate.exportLatestCheckpoint("session"),
    (error) => error.code === "protocol-error",
  );
  const badCursor = createHostStorage({
    backend: {
      ...base,
      async exportLatestCheckpoint(sessionId) {
        return { sessionId, history: Buffer.alloc(0), blobs: [], lastEventId: 7 };
      },
    },
  });
  await assert.rejects(
    () => badCursor.exportLatestCheckpoint("session"),
    (error) => error.code === "protocol-error",
  );
});

test("a quarantine without an active session blocks recovery instead of deleting data", async () => {
  const directory = temporaryDirectory();
  try {
    const quarantine = path.join(
      directory,
      "sessions",
      `.session.invalid-${crypto.randomUUID()}`,
    );
    fs.mkdirSync(quarantine, { recursive: true });
    fs.writeFileSync(path.join(quarantine, "session.sqlite"), "not-a-database");
    const { backend, storage } = makeStorage(directory);
    await assert.rejects(
      () => storage.recoverLifecycle(),
      (error) => error.code === "storage-recovery-failed",
    );
    assert.equal(fs.existsSync(quarantine), true);
    const result = await backend.recoverLifecycle();
    assert.equal(result.failures.length, 1);
    assert.equal(result.failures[0].path, quarantine);
    assert.equal(fs.existsSync(quarantine), true);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("a quarantine left beside a valid backup is resolved by restoring the backup", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    writeMeta(directory, { title: "old title", isArchived: true, workspacePaths: ["/old"] });
    const backup = copySessionDir(directory, "backup");
    const quarantine = path.join(
      directory,
      "sessions",
      `.session.invalid-${crypto.randomUUID()}`,
    );
    fs.renameSync(path.join(directory, "sessions", "session"), quarantine);
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.committed, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    assert.equal(fs.existsSync(backup), false);
    assert.equal(fs.existsSync(quarantine), false);
    await storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
    assert.equal(readMeta(directory).title, "old title");
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("recursive closure rejects a missing nested step blob before staging", async () => {
  const directory = temporaryDirectory();
  try {
    const fixture = nestedTurnFixture({ includeData: false });
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const resolver = fixture.store.resolver();
    const prepared = await storage.prepareSession(
      prepareInput("session", fixture.stateBytes, resolver),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-blob-missing");
    assert.ok(resolver.calls.includes(fixture.dataHash));
    assert.equal(fs.existsSync(path.join(directory, "sessions", "session")), false);
    assert.deepEqual(tempNames(directory), []);
    await assert.rejects(
      () => storage.consumePreparedSessionStore(prepared),
      (error) => error.code === "stale-request",
    );
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("recursive closure writes nested step and userMessage conversation state", async () => {
  const directory = temporaryDirectory();
  try {
    const fixture = nestedTurnFixture();
    await seedHostState(directory, fixture.stateBytes, fixture.store.resolver());
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.ok(snapshot.blobs.some((blob) => blob.hash === fixture.dataHash));
    for (const blob of snapshot.blobs) assert.equal(hashBytes(blob.bytes), blob.hash);
    const reopened = await storage.prepareSession(
      prepareInput("session", fixture.stateBytes, resolverFor([])),
    );
    assert.equal(reopened.status, "ready");
    await storage.consumePreparedSessionStore(reopened);
    await storage.closeSession("session");
    await storage.closeLifecycle();

    const promptDirectory = temporaryDirectory();
    try {
      const promptFixture = nestedTurnFixture({ prompt: true });
      await seedHostState(promptDirectory, promptFixture.stateBytes, promptFixture.store.resolver());
      const promptStorage = makeStorage(promptDirectory);
      await promptStorage.storage.recoverLifecycle();
      const promptSnapshot = await promptStorage.storage.exportLatestCheckpoint("session");
      assert.ok(promptSnapshot.blobs.some((blob) => blob.hash === promptFixture.promptHash));
      deleteHostBlob(promptDirectory, promptFixture.promptHash);
      await assert.rejects(
        () => promptStorage.storage.exportLatestCheckpoint("session"),
        (error) => error.code === "checkpoint-blob-missing",
      );
      await promptStorage.storage.closeLifecycle();
    } finally {
      fs.rmSync(promptDirectory, { recursive: true, force: true });
    }
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("proto3 default empty blob references are skipped for client history", async () => {
  const directory = temporaryDirectory();
  try {
    const fixture = bareUserMessageFixture();
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("session", fixture.stateBytes, fixture.store.resolver()),
    );
    assert.equal(prepared.status, "ready");
    await storage.consumePreparedSessionStore(prepared);
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.ok(snapshot.blobs.some((blob) => blob.hash === fixture.userHash));
    await storage.closeSession("session");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("a runtime-seeded bare UserMessage store exports and accepts a client checkpoint", async () => {
  const directory = temporaryDirectory();
  try {
    const fixture = bareUserMessageFixture();
    const hostStorage = new runtime.AgentHostStorage(directory);
    const registry = new runtime.HostSessionRegistry({
      storage: hostStorage,
      log: { info() {}, warn() {}, error() {} },
      clock: {
        now: () => Date.now(),
        schedule: (ms, fn) => {
          const timer = setTimeout(fn, ms);
          return { dispose: () => clearTimeout(timer) };
        },
      },
    });
    const seeded = await registry.prepareSession({
      sessionId: "session",
      initialHistory: fixture.stateBytes,
      allowCreate: true,
      legacyGetBlob: async (blobId) => fixture.store.blobs.get(Buffer.from(blobId).toString("hex")),
    });
    assert.equal(seeded.kind, "seeded");
    registry.consumePreparedSessionStore("session").dispose();
    registry.dispose();

    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.deepEqual(snapshot.history, fixture.stateBytes);
    assert.ok(snapshot.blobs.some((blob) => blob.hash === fixture.userHash));
    const adopted = await storage.prepareSession(
      prepareInput("session", fixture.stateBytes, resolverFor([])),
    );
    assert.equal(adopted.status, "ready");
    await storage.consumePreparedSessionStore(adopted);
    await storage.closeSession("session");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("export rejects a missing top-level turn blob instead of returning a partial snapshot", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1, 2]);
    deleteHostBlob(directory, hashBytes(turnBytes(2)));
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    await assert.rejects(
      () => storage.exportLatestCheckpoint("session"),
      (error) => error.code === "checkpoint-blob-missing",
    );
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("non-json references must be 32-byte hashes", async () => {
  for (const field of ["turns", "todos", "summary", "summaryArchives"]) {
    const directory = temporaryDirectory();
    try {
      const bad = Buffer.alloc(33, 1);
      const state = new runtime.ConversationStateStructure({
        [field]: field === "summary" ? bad : [bad],
      });
      const { storage } = makeStorage(directory);
      await storage.recoverLifecycle();
      const prepared = await storage.prepareSession(
        prepareInput("session", Buffer.from(state.toBinary()), resolverFor([])),
      );
      assert.equal(prepared.status, "error", field);
      assert.equal(prepared.error.code, "checkpoint-invalid", field);
      assert.equal(fs.existsSync(path.join(directory, "sessions", "session")), false, field);
      assert.deepEqual(tempNames(directory), [], field);
      await assert.rejects(
        () => storage.consumePreparedSessionStore(prepared),
        (error) => error.code === "stale-request",
        field,
      );
      await storage.closeLifecycle();
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }
});

test("client checkpoint copies the nested closure before deleting its backup", async () => {
  const directory = temporaryDirectory();
  try {
    const fixture = nestedTurnFixture();
    await seedHostState(directory, fixture.stateBytes, fixture.store.resolver());
    const turn2 = fixture.store.put(wrapAgentTurn(Buffer.alloc(0)));
    const clientState = new runtime.ConversationStateStructure({
      turns: [Buffer.from(fixture.turnHash, "hex"), Buffer.from(turn2, "hex")],
    });
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("session", Buffer.from(clientState.toBinary()), fixture.store.resolver()),
    );
    assert.equal(prepared.status, "ready");
    const store = await storage.consumePreparedSessionStore(prepared);
    assert.deepEqual(
      Buffer.from(store.getConversationState().toBinary()),
      Buffer.from(clientState.toBinary()),
    );
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.ok(snapshot.blobs.some((blob) => blob.hash === fixture.dataHash));
    assert.deepEqual(tempNames(directory), []);
    await storage.closeSession("session");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("invalid active beside a valid quarantine restores the quarantine", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    writeMeta(directory, { title: "old title", isArchived: true, workspacePaths: ["/old"] });
    const quarantine = copySessionDir(directory, "invalid");
    deleteHostBlob(directory, readManifest(directory).latestRootBlobIdHex);
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.committed, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    assert.equal(fs.existsSync(quarantine), false);
    await storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
    assert.equal(readMeta(directory).title, "old title");
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("active with an incomplete closure is replaced by a complete quarantine", async () => {
  const directory = temporaryDirectory();
  try {
    const fixture = nestedTurnFixture();
    const turn2 = fixture.store.put(wrapAgentTurn(Buffer.alloc(0)));
    const hostState = new runtime.ConversationStateStructure({
      turns: [Buffer.from(fixture.turnHash, "hex"), Buffer.from(turn2, "hex")],
    });
    await seedHostState(directory, Buffer.from(hostState.toBinary()), fixture.store.resolver());
    copySessionDir(directory, "invalid");
    deleteHostBlob(directory, fixture.dataHash);
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.committed, ["session"]);
    assert.deepEqual(tempNames(directory), []);
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.ok(snapshot.blobs.some((blob) => blob.hash === fixture.dataHash));
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("the real session lifecycle persists workspacePaths for sidecar recovery", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const initial = makeStorage(directory);
    await initial.storage.recoverLifecycle();
    const prepared = await initial.storage.prepareSession(
      prepareInput("session", history([1]), resolverFor([1])),
    );
    const store = await initial.storage.consumePreparedSessionStore(prepared);
    const host = createSessionHost({
      lifecycleId: "lifecycle",
      storageDir: directory,
      adapter: { async run() {} },
    });
    const record = await host.sessions.createHostedSession({
      context: { lifecycleId: "lifecycle", sessionId: "session" },
      store,
    });
    const workspacePaths = ["/lifecycle/workspace"];
    const context = { lifecycleId: "lifecycle", sessionId: "session" };
    const conversationState = new runtime.ConversationStateStructure();
    const action = new runtime.ConversationAction({
      action: {
        case: "userMessageAction",
        value: {
          requestContext: {
            env: { workspacePaths, projectFolder: workspacePaths[0] },
          },
        },
      },
    });
    const hostedTurn = await host.sessions.runTurn({
      session: record,
      context,
      requestId: "request-1",
      turnId: "turn-1",
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    });
    const runner = host.runnerFor("session", { requestId: "request-1", turnId: "turn-1" });
    await runner.run({
      ctx: runtime.createContext(),
      request: new runtime.AgentRunRequest({ conversationState, action }),
      initialHistory: conversationState.toBinary(),
      action,
      modelDetails: new runtime.ModelDetails({ modelId: "byok-model" }),
      conversationActionManager: new runtime.ControlledConversationActionManager(),
      runOptions: {},
      checkpointHandler: { async handleCheckpoint() {} },
      listener: { async sendUpdate() {}, async query() {}, close() {} },
      resources: { entries: () => [], get: () => undefined },
      blobStore: new runtime.InMemoryBlobStore(),
      mcpTools: [],
    });
    assert.equal((await hostedTurn.settled).status, "completed");
    await host.sessions.closeLifecycle();
    await initial.storage.closeSession("session");
    await initial.storage.closeLifecycle();

    const metadataStorage = new runtime.AgentHostStorage(directory);
    const globalStore = metadataStorage.openGlobalStore();
    try {
      const records = new runtime.DaemonSessionRecords(
        globalStore,
        { hasNativeSession: () => true },
        { warn() {} },
      );
      assert.deepEqual(records.readSessionExecConfig("session").workspacePaths, workspacePaths);
    } finally {
      globalStore.close();
    }

    fs.rmSync(path.join(directory, "sessions", "session", "meta.json"));
    const recovered = makeStorage(directory);
    await recovered.storage.recoverLifecycle();
    const replaced = await recovered.storage.prepareSession(
      prepareInput("session", history([3]), resolverFor([3])),
    );
    assert.equal(replaced.status, "ready");
    await recovered.storage.consumePreparedSessionStore(replaced);
    assert.deepEqual(readMeta(directory).workspacePaths, workspacePaths);
    await recovered.storage.closeSession("session");
    await recovered.storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("linear client checkpoints reject inline root prompts without a layout downgrade", async () => {
  const directory = temporaryDirectory();
  try {
    const clock = {
      now: () => Date.now(),
      schedule: (ms, fn) => {
        const timer = setTimeout(fn, ms);
        return { dispose: () => clearTimeout(timer) };
      },
    };
    const log = { info: () => {}, warn: () => {}, error: () => {} };
    const hostStorage = new runtime.AgentHostStorage(directory);
    const registry = new runtime.HostSessionRegistry({
      storage: hostStorage,
      log,
      clock,
      rootLayout: "linear",
    });
    const seeded = await registry.prepareSession({
      sessionId: "linear",
      initialHistory: history([1]),
      allowCreate: true,
      legacyGetBlob: async (blobId) => {
        const bytes = turnBytes(1);
        return Buffer.from(blobId).toString("hex") === hashBytes(bytes) ? bytes : undefined;
      },
    });
    assert.equal(seeded.kind, "seeded");
    registry.consumePreparedSessionStore("linear").dispose();
    registry.dispose();
    const inline = Buffer.from(JSON.stringify({ role: "user", content: "inline" }));
    const state = new runtime.ConversationStateStructure({
      rootPromptMessagesJson: [inline],
      turns: [turnId(3)],
    });
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("linear", Buffer.from(state.toBinary()), resolverFor([3])),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-invalid");
    await assert.rejects(
      () => storage.consumePreparedSessionStore(prepared),
      (error) => error.code === "stale-request",
    );
    assert.equal(readManifest(directory, "linear").manifestVersion, 2);
    assert.deepEqual(tempNames(directory), []);
    const snapshot = await storage.exportLatestCheckpoint("linear");
    assert.deepEqual(snapshot.history, history([1]));
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("durable storage fails closed without the createContext runtime anchor", () => {
  const directory = temporaryDirectory();
  try {
    assert.throws(
      () =>
        createDurableStorageBackend({
          storageDir: directory,
          runtime: { ...runtime, createContext: undefined },
        }),
      /createContext/,
    );
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("recursive closure rejects a missing nested step blob", async () => {
  const directory = temporaryDirectory();
  try {
    const fixture = nestedTurnFixture();
    fixture.store.blobs.delete(fixture.stepHash);
    const resolver = fixture.store.resolver();
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("session", fixture.stateBytes, resolver),
    );
    assert.equal(prepared.status, "error");
    assert.equal(prepared.error.code, "checkpoint-blob-missing");
    assert.ok(resolver.calls.includes(fixture.stepHash));
    assert.deepEqual(tempNames(directory), []);
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("linear client checkpoint writes a 32-byte root prompt blob and keeps manifestVersion 2", async () => {
  const directory = temporaryDirectory();
  try {
    const clock = {
      now: () => Date.now(),
      schedule: (ms, fn) => {
        const timer = setTimeout(fn, ms);
        return { dispose: () => clearTimeout(timer) };
      },
    };
    const log = { info: () => {}, warn: () => {}, error: () => {} };
    const hostStorage = new runtime.AgentHostStorage(directory);
    const registry = new runtime.HostSessionRegistry({
      storage: hostStorage,
      log,
      clock,
      rootLayout: "linear",
    });
    const seeded = await registry.prepareSession({
      sessionId: "linear",
      initialHistory: history([1]),
      allowCreate: true,
      legacyGetBlob: async (blobId) => {
        const bytes = turnBytes(1);
        return Buffer.from(blobId).toString("hex") === hashBytes(bytes) ? bytes : undefined;
      },
    });
    assert.equal(seeded.kind, "seeded");
    registry.consumePreparedSessionStore("linear").dispose();
    registry.dispose();

    const prompt = Buffer.from("linear-root-prompt");
    const promptHash = hashBytes(prompt);
    const state = new runtime.ConversationStateStructure({
      rootPromptMessagesJson: [Buffer.from(promptHash, "hex")],
      turns: [turnId(3)],
    });
    const resolver = {
      calls: [],
      async getBlob(input) {
        resolver.calls.push(input.hash);
        if (input.hash === promptHash) return { status: "found", bytes: prompt };
        const turn = turnBytes(3);
        if (input.hash === hashBytes(turn)) return { status: "found", bytes: turn };
        return { status: "not_found" };
      },
    };
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(
      prepareInput("linear", Buffer.from(state.toBinary()), resolver),
    );
    assert.equal(prepared.status, "ready");
    await storage.consumePreparedSessionStore(prepared);
    assert.equal(readManifest(directory, "linear").manifestVersion, 2);
    const snapshot = await storage.exportLatestCheckpoint("linear");
    assert.ok(snapshot.blobs.some((blob) => blob.hash === promptHash));
    await storage.closeSession("linear");
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("staged client checkpoint replaces an active store with an incomplete recursive closure", async () => {
  for (const missing of ["step", "data"]) {
    const directory = temporaryDirectory();
    try {
      const fixture = nestedTurnFixture();
      const stager = createDurableStorageBackend({ storageDir: directory, runtime, log: () => {} });
      await stager.recoverLifecycle();
      const prepared = await stager.prepareSession(
        prepareInput("session", fixture.stateBytes, fixture.store.resolver()),
      );
      assert.equal(prepared.status, "ready");
      const stagingRoot = prepared.staging.root;

      const hostStorage = new runtime.AgentHostStorage(directory);
      const registry = new runtime.HostSessionRegistry({
        storage: hostStorage,
        log: { info() {}, warn() {}, error() {} },
        clock: {
          now: () => Date.now(),
          schedule: (ms, fn) => {
            const timer = setTimeout(fn, ms);
            return { dispose: () => clearTimeout(timer) };
          },
        },
      });
      const seeded = await registry.prepareSession({
        sessionId: "session",
        initialHistory: fixture.stateBytes,
        allowCreate: true,
        legacyGetBlob: async (blobId) => fixture.store.blobs.get(Buffer.from(blobId).toString("hex")),
      });
      assert.equal(seeded.kind, "seeded");
      registry.consumePreparedSessionStore("session").dispose();
      registry.dispose();

      const backup = path.join(directory, "sessions", `.session.backup-${crypto.randomUUID()}`);
      fs.writeFileSync(path.join(stagingRoot, "replace.json"), JSON.stringify({
        schemaVersion: 1,
        sessionId: "session",
        staging: stagingRoot,
        backup,
        phase: "prepared",
        createdAtMs: Date.now(),
      }));
      stager.abandonForTest();
      deleteHostBlob(directory, missing === "step" ? fixture.stepHash : fixture.dataHash);

      const recovered = makeStorage(directory);
      const result = await recovered.storage.recoverLifecycle();
      assert.deepEqual(result.failures, [], missing);
      assert.deepEqual(result.committed, ["session"], missing);
      assert.deepEqual(tempNames(directory), [], missing);
      const snapshot = await recovered.storage.exportLatestCheckpoint("session");
      assert.deepEqual(snapshot.history, fixture.stateBytes, missing);
      assert.ok(snapshot.blobs.some((blob) => blob.hash === fixture.stepHash), missing);
      assert.ok(snapshot.blobs.some((blob) => blob.hash === fixture.dataHash), missing);
      await recovered.storage.closeLifecycle();
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }
});

test("a complete active store makes a stale quarantine disposable", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const quarantine = copySessionDir(directory, "invalid");
    const { storage } = makeStorage(directory);
    const result = await storage.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.deepEqual(result.rolledBack, ["session"]);
    assert.equal(fs.existsSync(quarantine), false);
    await storage.closeLifecycle();
    await assertActiveHistory(directory, [1]);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

function countBlob(directory, hash, sessionId = "session") {
  const db = new DatabaseSync(path.join(directory, "sessions", sessionId, "session.sqlite"), { readOnly: true });
  try {
    return db.prepare("SELECT COUNT(*) n FROM cursorDiskKV WHERE key = ?").get(`agentKv:blob:${hash}`).n;
  } finally {
    db.close();
  }
}

function insertBlob(directory, bytes, sessionId = "session") {
  const db = new DatabaseSync(path.join(directory, "sessions", sessionId, "session.sqlite"));
  try {
    db.prepare("INSERT INTO cursorDiskKV (key, value) VALUES (?, ?)").run(`agentKv:blob:${hashBytes(bytes)}`, bytes);
  } finally {
    db.close();
  }
}

function assertNoWalResidue(directory, sessionId = "session") {
  const wal = path.join(directory, "sessions", sessionId, "session.sqlite-wal");
  assert.equal(fs.existsSync(wal) && fs.statSync(wal).size > 0, false, "compaction truncates the session WAL");
}

test("recovery deletes blobs outside the committed closure and truncates the WAL", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const orphan = Buffer.from("superseded checkpoint version");
    insertBlob(directory, orphan);
    assert.equal(countBlob(directory, hashBytes(orphan)), 1);

    const { backend, storage } = makeStorage(directory);
    const result = await backend.recoverLifecycle();
    assert.deepEqual(result.failures, []);
    assert.equal(result.compacted.length, 1);
    assert.equal(result.compacted[0].deleted, 1);
    assert.equal(countBlob(directory, hashBytes(orphan)), 0);
    assertNoWalResidue(directory);
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.deepEqual(snapshot.history, history([1]));
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test("closing a session deletes blobs outside the committed closure", async () => {
  const directory = temporaryDirectory();
  try {
    await seedHost(directory, [1]);
    const { storage } = makeStorage(directory);
    await storage.recoverLifecycle();
    const prepared = await storage.prepareSession(prepareInput("session", history([2]), resolverFor([2])));
    assert.equal(prepared.status, "ready");
    await storage.consumePreparedSessionStore(prepared);
    const orphan = Buffer.from("orphan written during a checkpoint");
    insertBlob(directory, orphan);
    await storage.closeSession("session");
    assert.equal(countBlob(directory, hashBytes(orphan)), 0);
    assertNoWalResidue(directory);
    const snapshot = await storage.exportLatestCheckpoint("session");
    assert.deepEqual(snapshot.history, history([2]));
    await storage.closeLifecycle();
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});
