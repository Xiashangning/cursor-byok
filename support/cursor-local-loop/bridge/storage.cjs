// Host storage contract. The wrapper validates explicit inputs and owns the
// single-consume boundary; the durable backend stages client checkpoints.
"use strict";

const { protocolError, bridgeError } = require("./protocol.cjs");
const { createDurableStorageBackend } = require("../patches/storage.mjs");
const crypto = require("node:crypto");

const HASH = /^[0-9a-f]{64}$/;

const BACKEND_METHODS = [
  "prepareSession",
  "consumePreparedSessionStore",
  "exportLatestCheckpoint",
  "closeSession",
  "recoverLifecycle",
];
const SWITCH_RETRY_CODES = new Set([
  "checkpoint-invalid",
  "checkpoint-blob-missing",
  "checkpoint-blob-timeout",
  "checkpoint-blob-unavailable",
]);
const NEW_REQUEST_CODES = new Set(["storage-recovery-failed", "local-loop-unavailable"]);

function assertBackend(backend) {
  if (!backend || typeof backend !== "object") throw new TypeError("createHostStorage requires a storage backend");
  for (const method of BACKEND_METHODS) {
    if (typeof backend[method] !== "function") throw new TypeError(`storage.${method} must be a function`);
  }
}

function isBytes(value) {
  return Buffer.isBuffer(value) || value instanceof Uint8Array;
}

function retryFor(code, retryContext) {
  if (code === "checkpoint-create-forbidden" || code === "request-cancelled") return "never";
  if (NEW_REQUEST_CODES.has(code)) return "new-request";
  if (SWITCH_RETRY_CODES.has(code)) return retryContext === "switch" ? "explicit-model" : "new-request";
  return "never";
}

function errorPreparation(sessionId, code, message, retryContext) {
  return { sessionId, status: "error", error: bridgeError(code, message, retryFor(code, retryContext)) };
}

function validateBlobs(prefetchedBlobs) {
  if (!Array.isArray(prefetchedBlobs)) return "prefetchedBlobs must be an array";
  for (const blob of prefetchedBlobs) {
    if (!blob || typeof blob.hash !== "string" || !/^[0-9a-f]{64}$/.test(blob.hash)) {
      return "prefetched blob hash must be 64 lowercase hex characters";
    }
    if (!isBytes(blob.bytes)) return "prefetched blob bytes must be Uint8Array";
  }
  return null;
}

function normalizePrepared(sessionId, prepared, retryContext) {
  if (!prepared || typeof prepared.status !== "string") {
    throw protocolError("protocol-error", "storage.prepareSession returned an invalid preparation");
  }
  if (prepared.status === "error") {
    if (!prepared.error) throw protocolError("protocol-error", "error preparation has no bridge error");
    return {
      sessionId,
      status: "error",
      error: bridgeError(
        prepared.error.code,
        prepared.error.message,
        retryFor(prepared.error.code, retryContext),
      ),
    };
  }
  if (
    prepared.status !== "ready" ||
    prepared.error !== null
  ) {
    throw protocolError("protocol-error", "successful preparation has an invalid status");
  }
  return { ...prepared, sessionId, status: prepared.status, error: null };
}

function createHostStorage(options) {
  assertBackend(options?.backend);
  const { backend } = options;
  const preparations = new WeakMap();
  const pending = new Set();

  function remember(prepared, state) {
    preparations.set(prepared, state);
    pending.add(prepared);
  }

  function forget(prepared) {
    pending.delete(prepared);
  }

  async function discard(prepared) {
    forget(prepared);
    if (typeof backend.discardPreparation === "function") {
      await backend.discardPreparation(prepared);
    }
  }

  async function prepareSession(input) {
    if (!input || typeof input !== "object") throw protocolError("protocol-error", "prepareSession requires input");
    const { sessionId, requestId, initialHistory, prefetchedBlobs, blobResolver, allowCreate, retryContext, signal } =
      input;
    if (typeof sessionId !== "string" || sessionId.length === 0) {
      throw protocolError("protocol-error", "prepare.sessionId is required");
    }
    if (typeof requestId !== "string" || requestId.length === 0) {
      throw protocolError("protocol-error", "prepare.requestId is required");
    }
    if (retryContext !== "run" && retryContext !== "switch") {
      throw protocolError("protocol-error", "prepare.retryContext must be run or switch");
    }
    if (!signal || typeof signal.aborted !== "boolean") {
      throw protocolError("protocol-error", "prepare.signal is required");
    }
    if (!isBytes(initialHistory)) {
      const prepared = errorPreparation(sessionId, "checkpoint-invalid", "initialHistory must be Uint8Array", retryContext);
      remember(prepared, { sessionId, signal, consumed: false });
      return prepared;
    }
    const blobError = validateBlobs(prefetchedBlobs);
    if (blobError) {
      const prepared = errorPreparation(sessionId, "checkpoint-invalid", blobError, retryContext);
      remember(prepared, { sessionId, signal, consumed: false });
      return prepared;
    }
    if (!blobResolver || typeof blobResolver.getBlob !== "function") {
      throw protocolError("protocol-error", "prepare.blobResolver.getBlob is required");
    }
    if (typeof allowCreate !== "boolean") {
      throw protocolError("protocol-error", "prepare.allowCreate must be boolean");
    }
    if (signal.aborted) {
      const prepared = errorPreparation(sessionId, "request-cancelled", "prepare was cancelled", retryContext);
      remember(prepared, { sessionId, signal, consumed: false });
      return prepared;
    }
    const raw = await backend.prepareSession(input);
    if (signal.aborted) {
      if (raw && typeof raw === "object" && raw.status !== "error") await discard(raw);
      const prepared = errorPreparation(sessionId, "request-cancelled", "prepare was cancelled", retryContext);
      remember(prepared, { sessionId, signal, consumed: false });
      return prepared;
    }
    const prepared = normalizePrepared(sessionId, raw, retryContext);
    remember(prepared, { sessionId, signal, consumed: false });
    return prepared;
  }

  async function consumePreparedSessionStore(prepared) {
    if (!prepared || typeof prepared !== "object") {
      throw protocolError("protocol-error", "consumePreparedSessionStore requires a preparation");
    }
    const state = preparations.get(prepared);
    if (!state) throw protocolError("stale-request", "unknown preparation");
    if (state.consumed) throw protocolError("stale-request", "preparation was already consumed");
    state.consumed = true;
    if (prepared.status === "error") {
      await discard(prepared);
      throw protocolError("stale-request", "error preparation cannot be consumed");
    }
    if (state.signal.aborted) {
      await discard(prepared);
      throw protocolError("request-cancelled", "prepare was cancelled before consume");
    }
    try {
      const store = await backend.consumePreparedSessionStore(prepared);
      forget(prepared);
      return store;
    } catch (error) {
      await discard(prepared);
      throw error;
    }
  }

  async function exportLatestCheckpoint(sessionId, options = {}) {
    if (typeof sessionId !== "string" || sessionId.length === 0) {
      throw protocolError("protocol-error", "exportLatestCheckpoint requires a session id");
    }
    const snapshot = await backend.exportLatestCheckpoint(sessionId, options);
    if (!snapshot || snapshot.sessionId !== sessionId || !isBytes(snapshot.history)) {
      throw protocolError("protocol-error", "storage returned an invalid checkpoint snapshot");
    }
    if (!Array.isArray(snapshot.blobs)) {
      throw protocolError("protocol-error", "storage returned a snapshot without blobs");
    }
    const seen = new Set();
    for (const blob of snapshot.blobs) {
      if (!blob || typeof blob.hash !== "string" || !HASH.test(blob.hash) || !isBytes(blob.bytes)) {
        throw protocolError("protocol-error", "storage returned an invalid snapshot blob");
      }
      if (seen.has(blob.hash)) {
        throw protocolError("protocol-error", `storage returned blob ${blob.hash} more than once`);
      }
      seen.add(blob.hash);
      if (crypto.createHash("sha256").update(blob.bytes).digest("hex") !== blob.hash) {
        throw protocolError("storage-recovery-failed", `snapshot blob ${blob.hash} does not match its bytes`);
      }
    }
    if (snapshot.lastEventId !== null && typeof snapshot.lastEventId !== "string") {
      throw protocolError("protocol-error", "storage returned an invalid event cursor");
    }
    return snapshot;
  }

  async function closeSession(sessionId) {
    if (typeof sessionId !== "string" || sessionId.length === 0) {
      throw protocolError("protocol-error", "closeSession requires a session id");
    }
    for (const prepared of [...pending]) {
      if (prepared.sessionId === sessionId) await discard(prepared);
    }
    return backend.closeSession(sessionId);
  }

  async function recoverLifecycle() {
    const result = await backend.recoverLifecycle();
    if (!result || !Array.isArray(result.failures)) {
      throw protocolError("storage-recovery-failed", "storage recovery returned an invalid result", {
        retry: "new-request",
      });
    }
    if (result.failures.length > 0) {
      throw protocolError("storage-recovery-failed", "storage recovery found unresolved sessions", {
        retry: "new-request",
      });
    }
    return result;
  }

  async function closeLifecycle() {
    for (const prepared of [...pending]) await discard(prepared);
    pending.clear();
    if (typeof backend.closeLifecycle === "function") await backend.closeLifecycle();
  }

  return Object.freeze({
    prepareSession,
    consumePreparedSessionStore,
    exportLatestCheckpoint,
    closeSession,
    recoverLifecycle,
    closeLifecycle,
  });
}

module.exports = Object.freeze({ createHostStorage, createDurableStorageBackend });