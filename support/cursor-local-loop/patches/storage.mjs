// Durable session storage: explicit client checkpoints, complete blob closure,
// staged replacement, WAL/fsync/backup/reopen and startup recovery. Subsequent
// checkpoint writes go through the hosted session's applyCheckpoint.
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";

const DEFAULT_BLOB_DEADLINE_MS = 30_000;

const MODULE_DIR = path.dirname(fileURLToPath(import.meta.url));
const RUNTIME_BUNDLE = path.join(MODULE_DIR, "..", "generated", "runtime.cjs");
const SESSIONS_DIR = "sessions";
const SESSION_DB = "session.sqlite";
const META_FILE = "meta.json";
const MARKER_FILE = "replace.json";
const BLOB_PREFIX = "agentKv:blob:";
const MANIFEST_KEY = "agentHost:sessionManifest";
const LISTING_KEY = "agentHost:listingProjection";
const SAFE_SESSION_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const TEMP_NAME = /^\.(.+)\.(staging|backup|invalid)-([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/;
const HASH = /^[0-9a-f]{64}$/;
const RETRY_BY_CODE = new Map([
  ["checkpoint-invalid", "new-request"],
  ["checkpoint-blob-missing", "new-request"],
  ["checkpoint-blob-timeout", "new-request"],
  ["checkpoint-blob-unavailable", "new-request"],
  ["storage-recovery-failed", "new-request"],
  ["local-loop-unavailable", "new-request"],
  ["checkpoint-create-forbidden", "never"],
  ["request-cancelled", "never"],
]);
class StorageError extends Error {
  constructor(code, message, options = {}) {
    super(message, options);
    this.name = "StorageError";
    this.code = code;
    this.retry = options.retry ?? RETRY_BY_CODE.get(code) ?? "never";
  }
}

function hashHex(bytes) {
  return crypto.createHash("sha256").update(bytes).digest("hex");
}

function isBytes(value) {
  return Buffer.isBuffer(value) || value instanceof Uint8Array;
}

function bytesOf(value) {
  return isBytes(value) ? Buffer.from(value) : undefined;
}

function sameBytes(left, right) {
  if (left === right) return true;
  if (!left || !right) return false;
  return Buffer.compare(Buffer.from(left), Buffer.from(right)) === 0;
}

function decodeState(runtime, bytes) {
  try {
    return runtime.ConversationStateStructure.fromBinary(bytes);
  } catch {
    return undefined;
  }
}

// The turn wrapper is an internal 3.27 structure. Its two fields are embedded
// messages, not blob ids; keep this small schema next to the metadata walker
// instead of guessing an arbitrary JSON graph.
export const TURN_WRAPPER_SCHEMA = Object.freeze({
  "agent.v1.ConversationTurnStructure": Object.freeze([
    Object.freeze({ fieldNumber: 1, typeName: "agent.v1.AgentConversationTurnStructure", embedded: true }),
    Object.freeze({ fieldNumber: 2, typeName: "agent.v1.ShellConversationTurnStructure", embedded: true }),
  ]),
});

let cachedBlobMetadata;

export function readRuntimeBlobMetadata() {
  if (cachedBlobMetadata !== undefined) return cachedBlobMetadata;
  const source = fs.readFileSync(RUNTIME_BUNDLE, "utf8");
  const marker = "BLOB_REFERENCE_METADATA_BY_MESSAGE_ID=";
  const start = source.indexOf(marker);
  if (start < 0) {
    throw new TypeError("durable storage runtime blob-reference metadata anchor is missing");
  }
  let index = start + marker.length;
  if (source[index] !== "{") {
    throw new TypeError("durable storage runtime blob-reference metadata is not an object literal");
  }
  let depth = 0;
  let inString = false;
  let escaped = false;
  for (; index < source.length; index += 1) {
    const char = source[index];
    if (inString) {
      if (escaped) escaped = false;
      else if (char === "\\") escaped = true;
      else if (char === '"') inString = false;
      continue;
    }
    if (char === '"') inString = true;
    else if (char === "{") depth += 1;
    else if (char === "}") {
      depth -= 1;
      if (depth === 0) break;
    }
  }
  if (depth !== 0) throw new TypeError("durable storage runtime blob-reference metadata is truncated");
  const literal = source.slice(start + marker.length, index + 1);
  const table = new Function(`"use strict";return (${literal});`)();
  if (
    !table["agent.v1.ConversationStateStructure"] ||
    !table["agent.v1.AgentConversationTurnStructure"] ||
    !table["agent.v1.UserMessage"]
  ) {
    throw new TypeError("durable storage runtime blob-reference metadata is incomplete");
  }
  cachedBlobMetadata = table;
  return table;
}

const TYPE_REGISTRIES = new WeakMap();

export function runtimeTypeRegistry(runtime) {
  const cached = TYPE_REGISTRIES.get(runtime);
  if (cached !== undefined) return cached;
  const registry = new Map();
  const visit = (type) => {
    if (!type || typeof type !== "function" || typeof type.typeName !== "string") return;
    if (registry.has(type.typeName)) return;
    registry.set(type.typeName, type);
    for (const field of type.fields?.list?.() ?? []) {
      if (field.T) visit(field.T);
      if (field.V) visit(field.V);
    }
  };
  for (const value of Object.values(runtime)) visit(value);
  for (const name of [
    "agent.v1.ConversationStateStructure",
    "agent.v1.ConversationStep",
    "agent.v1.ToolCall",
    "agent.v1.UserMessage",
  ]) {
    if (!registry.has(name)) {
      throw new TypeError(`durable storage runtime type anchor ${name} is missing`);
    }
  }
  TYPE_REGISTRIES.set(runtime, registry);
  return registry;
}

function createClosureContext(runtime) {
  return {
    runtime,
    metadata: readRuntimeBlobMetadata(),
    types: runtimeTypeRegistry(runtime),
  };
}

function readVarint(bytes, start) {
  let value = 0n;
  let shift = 0n;
  let index = start;
  for (;;) {
    if (index >= bytes.length || shift > 63n) throw new StorageError("checkpoint-invalid", "blob protobuf varint is invalid");
    const byte = bytes[index];
    index += 1;
    value |= BigInt(byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) break;
    shift += 7n;
  }
  return { value: Number(value), next: index };
}

function parseWireFields(bytes) {
  const fields = new Map();
  let index = 0;
  while (index < bytes.length) {
    const tag = readVarint(bytes, index);
    index = tag.next;
    const fieldNumber = tag.value >>> 3;
    const wireType = tag.value & 7;
    if (fieldNumber === 0) throw new StorageError("checkpoint-invalid", "blob protobuf field number is zero");
    let entry;
    if (wireType === 0) {
      const value = readVarint(bytes, index);
      index = value.next;
      entry = { wireType, value: value.value };
    } else if (wireType === 1) {
      if (index + 8 > bytes.length) throw new StorageError("checkpoint-invalid", "blob protobuf fixed64 is truncated");
      index += 8;
      entry = { wireType };
    } else if (wireType === 2) {
      const length = readVarint(bytes, index);
      index = length.next;
      if (index + length.value > bytes.length) throw new StorageError("checkpoint-invalid", "blob protobuf bytes are truncated");
      entry = { wireType, value: bytes.subarray(index, index + length.value) };
      index += length.value;
    } else if (wireType === 5) {
      if (index + 4 > bytes.length) throw new StorageError("checkpoint-invalid", "blob protobuf fixed32 is truncated");
      index += 4;
      entry = { wireType };
    } else {
      throw new StorageError("checkpoint-invalid", `blob protobuf wire type ${wireType} is unsupported`);
    }
    const list = fields.get(fieldNumber);
    if (list === undefined) fields.set(fieldNumber, [entry]);
    else list.push(entry);
  }
  return fields;
}

export function protocolFieldValue(message, field) {
  const oneofName = typeof field.oneof === "string" ? field.oneof : field.oneof?.name;
  if (oneofName) {
    const group = message[oneofName];
    return group?.case === field.localName ? group.value : undefined;
  }
  return message[field.localName];
}

function blobReferenceMessage(typeName, context) {
  return context.types.get(typeName) ?? (context.metadata[typeName] ? context.metadata[typeName] : undefined);
}

/**
 * Walks the real 3.27 blob-reference metadata from the pinned runtime bundle.
 * Content-keyed `json` leaves are inline checkpoint bytes; every hash-addressed
 * reference must be a 32-byte SHA-256 id and is fetched from prefetched/host/
 * resolver before its own nested references are walked.
 */
async function collectBlobClosure(context, stateBytes, getBlob, label) {
  const { runtime, metadata, types } = context;
  let state;
  try {
    state = runtime.ConversationStateStructure.fromBinary(stateBytes);
  } catch (error) {
    throw new StorageError("checkpoint-invalid", `${label} history is not a conversation state`, { cause: error });
  }
  const blobs = [];
  const seen = new Map();

  async function addHash(hash, refType) {
    if (seen.has(hash)) return seen.get(hash);
    const bytes = await getBlob(hash);
    if (bytes === undefined) {
      throw new StorageError("checkpoint-blob-missing", `${label} blob ${hash} is missing`);
    }
    const value = Buffer.from(bytes);
    if (hashHex(value) !== hash) {
      throw new StorageError("checkpoint-invalid", `${label} blob ${hash} does not match its bytes`);
    }
    seen.set(hash, value);
    blobs.push({ hash, bytes: value });
    if (refType === "json" || refType === "string" || refType === "bytes") return value;
    const constructor = types.get(refType);
    if (constructor) {
      let message;
      try {
        message = constructor.fromBinary(value);
      } catch (error) {
        throw new StorageError("checkpoint-invalid", `${label} blob ${hash} is not a ${refType}`, { cause: error });
      }
      await walkMessage(message, refType);
    } else if (metadata[refType]) {
      await walkWire(value, refType);
    } else if (TURN_WRAPPER_SCHEMA[refType]) {
      await walkWire(value, refType, TURN_WRAPPER_SCHEMA[refType]);
    }
    return value;
  }

  async function handleRef(value, refType) {
    if (!isBytes(value)) {
      throw new StorageError("checkpoint-invalid", `${label} ${refType} reference is not bytes`);
    }
    const bytes = Buffer.from(value);
    // Match the pinned runtime's walkReachableBlobs: an unset proto3 bytes
    // field is not a blob reference. Check this before json/32-byte handling.
    if (bytes.length === 0) return;
    if (refType === "json") {
      if (bytes.length === 32) {
        await addHash(bytes.toString("hex"), "json");
        return;
      }
      try {
        JSON.parse(bytes.toString("utf8"));
      } catch {
        throw new StorageError("checkpoint-invalid", `${label} inline json leaf is not valid JSON`);
      }
      return;
    }
    if (bytes.length !== 32) {
      throw new StorageError(
        "checkpoint-invalid",
        `${label} ${refType} reference must be a 32-byte SHA-256 id, got ${bytes.length} bytes`,
      );
    }
    await addHash(bytes.toString("hex"), refType);
  }

  async function walkMessage(message, typeName) {
    const meta = metadata[typeName];
    const byNumber = meta ? new Map(meta.fields.map((field) => [field.fieldNumber, field])) : null;
    for (const field of message.getType().fields.list()) {
      const value = protocolFieldValue(message, field);
      if (value === undefined) continue;
      const reference = byNumber?.get(field.no);
      if (reference) {
        const isMap = field.kind === "map";
        if (isMap) {
          for (const entry of Object.values(value)) await handleRef(entry, reference.blobReferenceType);
        } else if (Array.isArray(value)) {
          for (const entry of value) await handleRef(entry, reference.blobReferenceType);
        } else {
          await handleRef(value, reference.blobReferenceType);
        }
        continue;
      }
      if (field.kind === "message" && field.T) {
        if (Array.isArray(value)) {
          for (const entry of value) await walkMessage(entry, field.T.typeName);
        } else {
          await walkMessage(value, field.T.typeName);
        }
      } else if (field.kind === "map" && field.V?.typeName) {
        for (const entry of Object.values(value)) await walkMessage(entry, field.V.typeName);
      }
    }
  }

  async function walkWire(bytes, typeName, schema) {
    const fields = schema ?? metadata[typeName]?.fields;
    if (!fields) return;
    const parsed = parseWireFields(bytes);
    const mapFields = new Set(
      typeName === "agent.v1.ConversationStateStructure" ? [12, 31] : [],
    );
    for (const reference of fields) {
      const values = parsed.get(reference.fieldNumber) ?? [];
      for (const entry of values) {
        if (entry.wireType !== 2) continue;
        if (reference.embedded) {
          const nextType = reference.typeName;
          const constructor = types.get(nextType);
          if (constructor) {
            let message;
            try {
              message = constructor.fromBinary(entry.value);
            } catch (error) {
              throw new StorageError("checkpoint-invalid", `${label} blob is not a ${nextType}`, { cause: error });
            }
            await walkMessage(message, nextType);
          } else {
            await walkWire(entry.value, nextType, TURN_WRAPPER_SCHEMA[nextType]);
          }
        } else if (mapFields.has(reference.fieldNumber)) {
          const mapEntry = parseWireFields(entry.value);
          for (const value of mapEntry.get(2) ?? []) {
            if (value.wireType === 2) await handleRef(value.value, reference.blobReferenceType);
          }
        } else {
          await handleRef(entry.value, reference.blobReferenceType);
        }
      }
    }
  }

  await walkMessage(state, "agent.v1.ConversationStateStructure");
  return blobs;
}

async function writeBlobClosure(runtime, store, blobs) {
  const blobStore = store.getBlobStore();
  const ctx = runtime.createContext();
  for (const { hash, bytes } of blobs) {
    await blobStore.setBlob(ctx, Buffer.from(hash, "hex"), bytes);
  }
  if (typeof blobStore.flush === "function") await blobStore.flush(ctx);
}

function hasInlineRootPrompts(state) {
  const values = state.rootPromptMessagesJson ?? [];
  return values.some((entry) => !isBytes(entry) || entry.length !== 32);
}

function validatePrefetched(prefetchedBlobs) {
  if (!Array.isArray(prefetchedBlobs)) {
    throw new StorageError("checkpoint-invalid", "prefetchedBlobs must be an array");
  }
  const byHash = new Map();
  const ordered = [];
  for (const blob of prefetchedBlobs) {
    if (!blob || typeof blob.hash !== "string" || !HASH.test(blob.hash)) {
      throw new StorageError("checkpoint-invalid", "prefetched blob hash must be 64 lowercase hex characters");
    }
    if (!isBytes(blob.bytes)) {
      throw new StorageError("checkpoint-invalid", "prefetched blob bytes must be Uint8Array");
    }
    const bytes = Buffer.from(blob.bytes);
    if (hashHex(bytes) !== blob.hash) {
      throw new StorageError("checkpoint-invalid", `prefetched blob ${blob.hash} does not match its bytes`);
    }
    const previous = byHash.get(blob.hash);
    if (previous !== undefined) {
      if (Buffer.compare(previous, bytes) !== 0) {
        throw new StorageError("checkpoint-invalid", `blob ${blob.hash} was supplied twice with different bytes`);
      }
      continue;
    }
    byHash.set(blob.hash, bytes);
    ordered.push({ hash: blob.hash, bytes });
  }
  return { byHash, ordered };
}

function errorPreparation(sessionId, error) {
  const code = error instanceof StorageError ? error.code : "storage-recovery-failed";
  const message = error instanceof Error ? error.message : String(error);
  return {
    sessionId,
    status: "error",
    error: { code, message, retry: RETRY_BY_CODE.get(code) ?? "never" },
  };
}

function loggerOf(log) {
  const write = (level) => (...args) => {
    try {
      log?.(`[storage:${level}] ${args.map((value) => (value instanceof Error ? value.message : String(value))).join(" ")}`);
    } catch {}
  };
  return { info: write("info"), warn: write("warn"), error: write("error") };
}

function clockOf() {
  return {
    now: () => Date.now(),
    schedule: (ms, fn) => {
      const timer = setTimeout(fn, ms);
      return { dispose: () => clearTimeout(timer) };
    },
  };
}

function fsyncFile(file) {
  let fd;
  try {
    fd = fs.openSync(file, "r");
    fs.fsyncSync(fd);
  } catch (error) {
    if (error?.code !== "ENOENT") throw error;
  } finally {
    if (fd !== undefined) {
      try {
        fs.closeSync(fd);
      } catch {}
    }
  }
}

function fsyncDir(dir) {
  let fd;
  try {
    fd = fs.openSync(dir, "r");
    fs.fsyncSync(fd);
  } catch (error) {
    if (!["EINVAL", "ENOTSUP", "EBADF", "ENOENT", "EISDIR"].includes(error?.code)) throw error;
  } finally {
    if (fd !== undefined) {
      try {
        fs.closeSync(fd);
      } catch {}
    }
  }
}

function writeJsonAtomic(file, value) {
  const temporary = `${file}.${process.pid}.${crypto.randomUUID()}.tmp`;
  try {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(temporary, JSON.stringify(value), { encoding: "utf8", mode: 0o600 });
    fsyncFile(temporary);
    fs.renameSync(temporary, file);
    fsyncDir(path.dirname(file));
  } catch (error) {
    try {
      fs.rmSync(temporary, { force: true });
    } catch {}
    throw error;
  }
}

function readJson(file) {
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch (error) {
    if (error?.code === "ENOENT") return undefined;
    return null;
  }
}

function checkpointAndFsync(sessionDir, faults, context) {
  const dbPath = path.join(sessionDir, SESSION_DB);
  if (!fs.existsSync(dbPath)) return;
  let db;
  try {
    db = new DatabaseSync(dbPath);
    db.exec("PRAGMA wal_checkpoint(TRUNCATE)");
    db.exec("PRAGMA synchronous=FULL");
  } catch (error) {
    throw new StorageError("storage-recovery-failed", `cannot checkpoint ${dbPath}: ${error.message}`, { cause: error });
  } finally {
    try {
      db?.close();
    } catch {}
  }
  faults?.beforeFsync?.({ ...context, file: dbPath });
  fsyncFile(dbPath);
  fsyncFile(`${dbPath}-wal`);
  fsyncFile(`${dbPath}-shm`);
  fsyncDir(sessionDir);
  faults?.afterFsync?.({ ...context, file: dbPath });
}

function createHostBlobReader(storage, sessionId) {
  let store = null;
  let opened = false;
  return {
    get(hash) {
      if (!storage.hasSessionStore(sessionId)) return undefined;
      if (!opened) {
        opened = true;
        try {
          store = storage.readSessionStore(sessionId);
        } catch {
          store = null;
        }
      }
      if (!store) return undefined;
      if (!store.blobs || typeof store.blobs.get !== "function") {
        throw new StorageError("storage-recovery-failed", "host session store has no blob table");
      }
      const bytes = store.blobs.get(BLOB_PREFIX + hash);
      if (!isBytes(bytes)) return undefined;
      if (hashHex(bytes) !== hash) {
        throw new StorageError("checkpoint-invalid", `host blob ${hash} does not match its bytes`);
      }
      return Buffer.from(bytes);
    },
    close() {
      if (store) {
        try {
          store.close();
        } catch {}
        store = null;
      }
    },
  };
}

function verifyHash(hash, bytes) {
  if (hashHex(bytes) !== hash) {
    throw new StorageError("checkpoint-invalid", `blob ${hash} does not match its bytes`);
  }
}

async function assertStoreClosure(runtime, closureContext, storage, sessionId, bytes, label) {
  const reader = createHostBlobReader(storage, sessionId);
  try {
    await collectBlobClosure(closureContext, bytes, (hash) => {
      const found = reader.get(hash);
      if (found === undefined) {
        throw new StorageError("checkpoint-blob-missing", `${label} blob ${hash} is missing from the active store`);
      }
      return found;
    }, label);
  } finally {
    reader.close();
  }
}

const STORE_METHODS = [
  "getConversationState",
  "getBlobStore",
  "getManifest",
  "readListingProjection",
  "writeListingProjection",
  "handleCheckpoint",
  "dispose",
];

function assertStoreSurface(store) {
  if (!store || typeof store !== "object") {
    throw new TypeError("durable storage received no session store");
  }
  for (const method of STORE_METHODS) {
    if (typeof store[method] !== "function") {
      throw new TypeError(`durable storage anchor SessionStore.${method} is missing`);
    }
  }
}

function assertRawStoreSurface(store) {
  if (!store || typeof store !== "object") {
    throw new TypeError("durable storage received no raw session store");
  }
  if (!store.items || typeof store.items.get !== "function") {
    throw new TypeError("durable storage anchor SessionStore.items.get is missing");
  }
  if (!store.blobs || typeof store.blobs.get !== "function") {
    throw new TypeError("durable storage anchor SessionStore.blobs.get is missing");
  }
}

function asCapability(store, sessionId) {
  assertStoreSurface(store);
  try {
    if (store.sessionId === undefined) store.sessionId = sessionId;
    const local = store.getBlobStore();
    if (local && typeof local.getBlob === "function") {
      const forwarding = {
        fallback: null,
        async getBlob(ctx, blobId) {
          const held = await local.getBlob(ctx, blobId);
          if (held !== undefined) return held;
          if (!this.fallback) return undefined;
          const fetched = await this.fallback.getBlob(ctx, blobId);
          if (fetched !== undefined) await local.setBlob(ctx, blobId, fetched);
          return fetched;
        },
        setBlob(ctx, blobId, bytes) {
          return local.setBlob(ctx, blobId, bytes);
        },
        setBlobLocallyOnly(ctx, blobId, bytes) {
          return local.setBlobLocallyOnly(ctx, blobId, bytes);
        },
        flush(ctx) {
          return local.flush(ctx);
        },
      };
      store.getBlobStore = () => forwarding;
    }
  } catch {}
  return store;
}

function createBlobView(args) {
  const { sessionId, requestId, prefetched, hostBlobReader, resolver, signal, deadlineMs } = args;
  const cache = new Map(prefetched);
  const inflight = new Map();
  const requested = new Set();
  let lastFailure = null;

  async function requestBlob(hash) {
    if (signal?.aborted) throw new StorageError("request-cancelled", "prepare was cancelled");
    if (!resolver || typeof resolver.getBlob !== "function") {
      if (signal?.aborted) throw new StorageError("request-cancelled", "prepare was cancelled");
      lastFailure = new StorageError("checkpoint-blob-unavailable", "blob resolver is not available");
      throw lastFailure;
    }
    const deadline = new AbortController();
    const timer = setTimeout(() => deadline.abort(), deadlineMs);
    const combined = signal ? AbortSignal.any([signal, deadline.signal]) : deadline.signal;
    try {
      const result = await new Promise((resolve, reject) => {
        const onAbort = () => {
          if (signal?.aborted) {
            reject(new StorageError("request-cancelled", "prepare was cancelled"));
          } else {
            reject(new StorageError("checkpoint-blob-timeout", `blob ${hash} did not arrive before the deadline`));
          }
        };
        combined.addEventListener("abort", onAbort, { once: true });
        Promise.resolve()
          .then(() => resolver.getBlob({ sessionId, requestId, hash, signal: combined }))
          .then(
            (value) => {
              combined.removeEventListener("abort", onAbort);
              resolve(value);
            },
            (error) => {
              combined.removeEventListener("abort", onAbort);
              reject(error);
            },
          );
      });
      if (signal?.aborted) throw new StorageError("request-cancelled", "prepare was cancelled");
      if (result?.status === "found") {
        const bytes = Buffer.from(result.bytes);
        verifyHash(hash, bytes);
        cache.set(hash, bytes);
        return bytes;
      }
      if (result?.status === "not_found") {
        lastFailure = new StorageError("checkpoint-blob-missing", `blob ${hash} is missing`);
        return undefined;
      }
      if (result?.status === "timeout") {
        lastFailure = new StorageError("checkpoint-blob-timeout", result.message || `blob ${hash} timed out`);
        throw lastFailure;
      }
      lastFailure = new StorageError("checkpoint-blob-unavailable", result?.message || `blob ${hash} is unavailable`);
      throw lastFailure;
    } catch (error) {
      if (error instanceof StorageError) {
        lastFailure = error;
        throw error;
      }
      if (signal?.aborted) {
        lastFailure = new StorageError("request-cancelled", "prepare was cancelled");
      } else if (deadline.signal.aborted) {
        lastFailure = new StorageError("checkpoint-blob-timeout", `blob ${hash} did not arrive before the deadline`);
      } else {
        lastFailure = new StorageError("checkpoint-blob-unavailable", error instanceof Error ? error.message : String(error));
      }
      throw lastFailure;
    } finally {
      clearTimeout(timer);
    }
  }

  return {
    async get(hash) {
      if (cache.has(hash)) return cache.get(hash);
      if (signal?.aborted) throw new StorageError("request-cancelled", "prepare was cancelled");
      const held = hostBlobReader.get(hash);
      if (held !== undefined) {
        cache.set(hash, held);
        return held;
      }
      if (inflight.has(hash)) return inflight.get(hash);
      if (requested.has(hash)) {
        // One GET per hash. A repeated miss cannot be retried in the same
        // preparation; the closure either fails or uses an already cached copy.
        lastFailure ??= new StorageError("checkpoint-blob-missing", `blob ${hash} is missing`);
        return undefined;
      }
      requested.add(hash);
      const promise = requestBlob(hash);
      inflight.set(hash, promise);
      try {
        return await promise;
      } finally {
        inflight.delete(hash);
      }
    },
    get lastFailure() {
      return lastFailure;
    },
  };
}

function readHostRootSync(storage, sessionId) {
  if (!storage.hasSessionStore(sessionId)) return { kind: "absent" };
  let store;
  try {
    store = storage.readSessionStore(sessionId);
  } catch (error) {
    return { kind: "error", error };
  }
  try {
    assertRawStoreSurface(store);
    const manifest = store.items.get(MANIFEST_KEY);
    if (!manifest) return { kind: "unmanifested" };
    if (manifest.sessionId !== sessionId) {
      return { kind: "invalid", reason: `manifest names session ${manifest.sessionId}` };
    }
    if (manifest.manifestVersion === 2) return { kind: "linear", manifest };
    if (manifest.manifestVersion !== 1) {
      return { kind: "invalid", reason: `unsupported manifest version ${manifest.manifestVersion}` };
    }
    const rootHex = manifest.latestRootBlobIdHex;
    if (typeof rootHex !== "string" || !HASH.test(rootHex)) {
      return { kind: "invalid", reason: "manifest has no valid root" };
    }
    const bytes = store.blobs.get(BLOB_PREFIX + rootHex);
    if (!isBytes(bytes)) {
      return { kind: "invalid", reason: `root blob ${rootHex} is missing` };
    }
    if (hashHex(bytes) !== rootHex) {
      return { kind: "invalid", reason: `root blob ${rootHex} does not match its bytes` };
    }
    return { kind: "ok", manifest, rootHex, bytes: Buffer.from(bytes) };
  } catch (error) {
    return { kind: "error", error };
  } finally {
    try {
      store.close();
    } catch {}
  }
}

async function readHostRoot(storage, sessionId, probeContext) {
  const base = readHostRootSync(storage, sessionId);
  if (base.kind !== "linear") return base;
  // Linear manifests keep the structure in list rows. Materialize them from a
  // private temp copy so prepare/export never write the active sidecar,
  // listing or reader-floor.
  const { runtime, log, clock } = probeContext;
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-linear-probe-"));
  try {
    const target = path.join(tempRoot, SESSIONS_DIR, sessionId);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.cpSync(storage.sessionDir(sessionId), target, { recursive: true, force: true });
    const tempStorage = new runtime.AgentHostStorage(tempRoot);
    const tempRegistry = new runtime.HostSessionRegistry({
      storage: tempStorage,
      log,
      clock,
      rootLayout: "linear",
    });
    try {
      const prepared = await tempRegistry.prepareSession({ sessionId, allowCreate: false });
      if (!prepared) return { kind: "invalid", reason: "linear host store cannot be opened" };
      const store = prepared.store;
      if (!store || typeof store.getConversationState !== "function") {
        return { kind: "invalid", reason: "linear host store has no conversation state" };
      }
      const manifest = store.getManifest();
      const bytes = Buffer.from(store.getConversationState().toBinary());
      return { kind: "ok", manifest, rootHex: hashHex(bytes), bytes };
    } finally {
      try {
        tempRegistry.dispose();
      } catch {}
    }
  } catch (error) {
    return { kind: "error", error };
  } finally {
    fs.rmSync(tempRoot, { recursive: true, force: true });
  }
}

async function validateStaging(runtime, closureContext, root, sessionId, log, clock) {
  const storage = new runtime.AgentHostStorage(root);
  const registry = new runtime.HostSessionRegistry({ storage, log, clock });
  let raw;
  try {
    const prepared = await registry.prepareSession({ sessionId, allowCreate: false });
    if (!prepared || prepared.kind !== "opened") {
      return { ok: false, reason: "staging has no committed manifest" };
    }
    const store = prepared.store;
    if (!store || typeof store.getConversationState !== "function") {
      return { ok: false, reason: "staging store has no conversation state" };
    }
    const manifest = store.getManifest();
    if (manifest.sessionId !== sessionId) return { ok: false, reason: "staging manifest names another session" };
    const state = store.getConversationState();
    const bytes = Buffer.from(state.toBinary());
    raw = storage.readSessionStore(sessionId);
    assertRawStoreSurface(raw);
    const getBlob = async (hash) => {
      const held = raw.blobs.get(BLOB_PREFIX + hash);
      if (!isBytes(held)) return undefined;
      return Buffer.from(held);
    };
    await collectBlobClosure(closureContext, bytes, getBlob, "staging");
    return { ok: true, history: bytes, manifest };
  } catch (error) {
    return { ok: false, reason: error instanceof Error ? error.message : String(error) };
  } finally {
    try {
      raw?.close();
    } catch {}
    try {
      registry.dispose();
    } catch {}
  }
}

function stagingSessionDir(root, sessionId) {
  return path.join(root, SESSIONS_DIR, sessionId);
}

function newTempRoot(sessionsDir, sessionId, kind) {
  return path.join(sessionsDir, `.${sessionId}.${kind}-${crypto.randomUUID()}`);
}

async function seedStaging(args) {
  const { runtime, closureContext, storageDir, sessionId, history, state, blobView, log, clock, faults, stack, linear = false } = args;
  if (linear && hasInlineRootPrompts(state)) {
    throw new StorageError("checkpoint-invalid", "linear host stores cannot represent inline root prompt messages");
  }
  const closure = await collectBlobClosure(closureContext, history, (hash) => blobView.get(hash), "client");
  const root = newTempRoot(path.join(storageDir, SESSIONS_DIR), sessionId, "staging");
  const storage = new runtime.AgentHostStorage(root);
  const registry = new runtime.HostSessionRegistry({
    storage,
    log,
    clock,
    ...(linear ? { rootLayout: "linear" } : {}),
  });
  let store;
  try {
    faults?.beforeSeed?.({ sessionId, root, stack });
    // Seed an empty committed store, then write the complete recursive closure
    // and the full checkpoint through the store's only checkpoint writer.
    const prepared = await registry.prepareSession({
      sessionId,
      initialHistory: Buffer.alloc(0),
      allowCreate: true,
    });
    if (!prepared) {
      throw new StorageError("checkpoint-invalid", `cannot create the staging store for session ${sessionId}`);
    }
    store = registry.consumePreparedSessionStore(sessionId);
    if (!store) throw new StorageError("storage-recovery-failed", `staging store for session ${sessionId} was not consumable`);
    const ctx = runtime.createContext();
    await writeBlobClosure(runtime, store, closure);
    await store.handleCheckpoint(ctx, state);
    const stored = Buffer.from(store.getConversationState().toBinary());
    if (!sameBytes(stored, history)) {
      throw new StorageError("checkpoint-invalid", "staging store does not hold the supplied history");
    }
    store.dispose();
    store = undefined;
    faults?.afterSeed?.({ sessionId, root, stack });
    return { root, sessionDir: stagingSessionDir(root, sessionId), history };
  } catch (error) {
    try {
      store?.dispose();
    } catch {}
    try {
      fs.rmSync(root, { recursive: true, force: true });
    } catch {}
    if (error instanceof StorageError) throw error;
    throw new StorageError("storage-recovery-failed", `cannot seed a host store for session ${sessionId}: ${error.message}`, { cause: error });
  } finally {
    try {
      registry.dispose();
    } catch {}
  }
}

function readMeta(sessionDir) {
  const value = readJson(path.join(sessionDir, META_FILE));
  if (!value || typeof value !== "object") return undefined;
  if (value.sessionId === undefined || value.schemaVersion !== 1) return undefined;
  return value;
}

function readItemValue(sessionDir, key) {
  const dbPath = path.join(sessionDir, SESSION_DB);
  if (!fs.existsSync(dbPath)) return undefined;
  let db;
  try {
    db = new DatabaseSync(dbPath, { readOnly: true });
    for (const table of ["ItemTable", "cursorDiskKV"]) {
      const row = db.prepare(`SELECT value FROM ${table} WHERE key = ?`).get(key);
      if (row === undefined) continue;
      const text = typeof row.value === "string" ? row.value : Buffer.from(row.value).toString("utf8");
      return JSON.parse(text);
    }
    return undefined;
  } catch {
    return undefined;
  } finally {
    try {
      db?.close();
    } catch {}
  }
}

function readListingProjectionValue(sessionDir) {
  const value = readItemValue(sessionDir, LISTING_KEY);
  if (!value || typeof value !== "object") return undefined;
  return value;
}

/**
 * The sidecar is the primary source. Legacy stores and stores whose sidecar
 * was lost still carry the listing projection in the session DB; the old
 * manifest supplies createdAtMs. The session lifecycle writes workspace paths
 * through the runtime's durable exec metadata API for sidecar-loss recovery.
 */
function readGlobalWorkspacePaths(storageDir, sessionId) {
  if (typeof storageDir !== "string" || storageDir.length === 0) return undefined;
  const dbPath = path.join(storageDir, "data.sqlite");
  if (!fs.existsSync(dbPath)) return undefined;
  let db;
  try {
    db = new DatabaseSync(dbPath, { readOnly: true });
    const row = db.prepare("SELECT value FROM ItemTable WHERE key = ?").get(`agentHostDaemon:execConfig:${sessionId}`);
    if (row === undefined) return undefined;
    const text = typeof row.value === "string" ? row.value : Buffer.from(row.value).toString("utf8");
    const record = JSON.parse(text);
    if (!Array.isArray(record?.workspacePaths)) return undefined;
    const paths = record.workspacePaths.filter((entry) => typeof entry === "string");
    return paths.length === 0 ? undefined : paths;
  } catch {
    return undefined;
  } finally {
    try {
      db?.close();
    } catch {}
  }
}

function readStoreMeta(sessionDir, sessionId, storageDir) {
  const sidecar = readMeta(sessionDir);
  const projection = readListingProjectionValue(sessionDir);
  const manifest = readItemValue(sessionDir, MANIFEST_KEY);
  if (!sidecar && !projection && !manifest) return undefined;
  const title = sidecar?.title ?? projection?.title;
  const isArchived = sidecar?.isArchived ?? projection?.isArchived;
  const updatedAtMs = sidecar?.updatedAtMs ?? projection?.updatedAtMs;
  const createdAtMs = sidecar?.createdAtMs ?? manifest?.createdAtMs;
  const sidecarWorkspaces = Array.isArray(sidecar?.workspacePaths)
    ? sidecar.workspacePaths.filter((entry) => typeof entry === "string")
    : undefined;
  const workspacePaths = sidecarWorkspaces ?? readGlobalWorkspacePaths(storageDir, sessionId);
  return {
    schemaVersion: 1,
    sessionId,
    ...(typeof manifest?.origin === "string" ? { origin: manifest.origin } : {}),
    ...(createdAtMs === undefined ? {} : { createdAtMs }),
    ...(updatedAtMs === undefined ? {} : { updatedAtMs }),
    ...(typeof title === "string" && title.length > 0 ? { title } : {}),
    ...(isArchived === undefined ? {} : { isArchived: isArchived === true }),
    ...(workspacePaths === undefined || workspacePaths.length === 0 ? {} : { workspacePaths }),
  };
}

function writeMeta(sessionDir, manifest, oldMeta) {
  const title = oldMeta?.title;
  const isArchived = oldMeta?.isArchived === true;
  const workspacePaths = Array.isArray(oldMeta?.workspacePaths) ? oldMeta.workspacePaths.filter((entry) => typeof entry === "string") : [];
  const meta = {
    schemaVersion: 1,
    sessionId: manifest.sessionId,
    origin: manifest.origin,
    createdAtMs: oldMeta?.createdAtMs ?? manifest.createdAtMs,
    ...(oldMeta?.updatedAtMs === undefined ? {} : { updatedAtMs: oldMeta.updatedAtMs }),
    ...(typeof title === "string" && title.length > 0 ? { title } : {}),
    isArchived,
    ...(workspacePaths.length === 0 ? {} : { workspacePaths }),
    latestRootBlobIdHex: manifest.latestRootBlobIdHex,
  };
  writeJsonAtomic(path.join(sessionDir, META_FILE), meta);
  return { title, isArchived, hasTitle: typeof title === "string" && title.length > 0, hasArchived: oldMeta?.isArchived !== undefined };
}

async function commitStagedReplace(args) {
  const { runtime, registry, storage, closureContext, storageDir, sessionsDir, prepared, log, faults } = args;
  const { sessionId, initialHistory, staging } = prepared;
  const activeDir = path.join(sessionsDir, sessionId);
  const backup = newTempRoot(sessionsDir, sessionId, "backup");
  const markerFile = path.join(staging.root, MARKER_FILE);
  const context = { sessionId, staging: staging.root, backup };
  const oldMeta = readStoreMeta(activeDir, sessionId, storageDir);
  writeJsonAtomic(markerFile, {
    schemaVersion: 1,
    sessionId,
    staging: staging.root,
    backup,
    phase: "prepared",
    createdAtMs: Date.now(),
  });
  faults?.beforeCloseHandles?.({ ...context });
  registry.releaseSession(sessionId);
  faults?.beforeCheckpoint?.({ ...context });
  checkpointAndFsync(staging.sessionDir, faults, context);
  let oldMoved = false;
  let newMoved = false;
  let committed = false;
  try {
    faults?.beforeRenameOld?.({ ...context });
    if (fs.existsSync(activeDir)) {
      fs.renameSync(activeDir, backup);
      oldMoved = true;
      fsyncDir(sessionsDir);
    }
    faults?.afterRenameOld?.({ ...context });
    writeJsonAtomic(markerFile, {
      schemaVersion: 1,
      sessionId,
      staging: staging.root,
      backup,
      phase: "renaming",
      createdAtMs: Date.now(),
    });
    faults?.beforeRenameStaging?.({ ...context });
    fs.renameSync(staging.sessionDir, activeDir);
    newMoved = true;
    fsyncDir(sessionsDir);
    faults?.afterRenameStaging?.({ ...context });
    try {
      fs.rmSync(staging.root, { recursive: true, force: true });
    } catch {}
    writeJsonAtomic(path.join(activeDir, MARKER_FILE), {
      schemaVersion: 1,
      sessionId,
      backup,
      phase: "renamed",
      createdAtMs: Date.now(),
    });
    faults?.beforeReopen?.({ ...context });
    const preparedActive = await registry.prepareSession({ sessionId, initialHistory, allowCreate: true });
    if (!preparedActive) {
      throw new StorageError("storage-recovery-failed", `reopened store for session ${sessionId} is not readable`);
    }
    if (preparedActive.kind === "seeded") {
      throw new StorageError("storage-recovery-failed", `reopened store for session ${sessionId} was reseeded`);
    }
    const store = registry.consumePreparedSessionStore(sessionId);
    if (!store) throw new StorageError("storage-recovery-failed", `reopened store for session ${sessionId} was not consumable`);
    const stored = Buffer.from(store.getConversationState().toBinary());
    if (!sameBytes(stored, initialHistory)) {
      store.dispose();
      throw new StorageError("checkpoint-invalid", "reopened store does not hold the supplied history");
    }
    try {
      await assertStoreClosure(runtime, closureContext, storage, sessionId, initialHistory, "committed");
    } catch (error) {
      try {
        store.dispose();
      } catch {}
      throw error;
    }
    faults?.afterReopen?.({ ...context });
    const manifest = store.getManifest();
    const meta = writeMeta(activeDir, manifest, oldMeta);
    if (meta.hasTitle || meta.hasArchived) {
      store.writeListingProjection({
        ...(meta.hasTitle ? { title: meta.title } : {}),
        ...(meta.hasArchived ? { isArchived: meta.isArchived } : {}),
      });
    }
    // Every fallible content/metadata step is complete before this boundary.
    // Backup deletion and marker cleanup are post-commit cleanup only: their
    // failure must never delete the verified new active store.
    committed = true;
    try {
      faults?.beforeMarkerCleanup?.({ ...context });
      fs.rmSync(path.join(activeDir, MARKER_FILE), { force: true });
    } catch (error) {
      log.warn(`[storage] active marker cleanup for session ${sessionId} will be retried by recovery: ${error.message}`);
    }
    try {
      faults?.beforeDeleteBackup?.({ ...context });
      if (oldMoved) fs.rmSync(backup, { recursive: true, force: true });
      faults?.afterDeleteBackup?.({ ...context });
    } catch (error) {
      log.warn(`[storage] backup cleanup for session ${sessionId} will be retried by recovery: ${error.message}`);
    }
    prepared.initialHistory = Buffer.alloc(0);
    return store;
  } catch (error) {
    if (!committed) {
      try {
        registry.releaseSession(sessionId);
      } catch {}
      if (newMoved) {
        if (oldMoved) {
          if (fs.existsSync(backup)) {
            try {
              if (fs.existsSync(activeDir)) fs.rmSync(activeDir, { recursive: true, force: true });
            } catch (removeError) {
              log.error(`[storage] failed to remove the new active store for session ${sessionId}: ${removeError.message}`);
            }
            try {
              if (!fs.existsSync(activeDir)) fs.renameSync(backup, activeDir);
            } catch (restoreError) {
              log.error(`[storage] failed to restore the backup for session ${sessionId}: ${restoreError.message}`);
            }
          } else {
            // The old history has no recoverable backup. Keep the verified new
            // store rather than deleting the only remaining copy.
            log.error(`[storage] backup for session ${sessionId} disappeared before commit; keeping the new active store`);
          }
        } else {
          try {
            if (fs.existsSync(activeDir)) fs.rmSync(activeDir, { recursive: true, force: true });
          } catch (removeError) {
            log.error(`[storage] failed to remove the failed new active store for session ${sessionId}: ${removeError.message}`);
          }
        }
      } else if (oldMoved && fs.existsSync(backup) && !fs.existsSync(activeDir)) {
        try {
          fs.renameSync(backup, activeDir);
        } catch (restoreError) {
          log.error(`[storage] failed to restore the backup for session ${sessionId}: ${restoreError.message}`);
        }
      }
      fsyncDir(sessionsDir);
    }
    if (error instanceof StorageError) throw error;
    throw new StorageError("storage-recovery-failed", `staged replace for session ${sessionId} failed: ${error.message}`, { cause: error });
  }
}

function scanTempEntries(sessionsDir) {
  const entries = [];
  let names;
  try {
    names = fs.readdirSync(sessionsDir, { withFileTypes: true });
  } catch (error) {
    if (error?.code === "ENOENT") return entries;
    throw error;
  }
  for (const entry of names) {
    if (!entry.isDirectory()) continue;
    const match = TEMP_NAME.exec(entry.name);
    if (!match) continue;
    entries.push({ name: entry.name, sessionId: match[1], kind: match[2], directory: path.join(sessionsDir, entry.name) });
  }
  const rank = { staging: 1, backup: 2, invalid: 3 };
  entries.sort((left, right) => rank[left.kind] - rank[right.kind] || left.name.localeCompare(right.name));
  return entries;
}

async function activeRoot(storage, sessionId, probeContext) {
  return readHostRoot(storage, sessionId, probeContext);
}

function assertRuntimeSurface(runtime) {
  for (const name of ["AgentHostStorage", "HostSessionRegistry", "ConversationStateStructure"]) {
    if (typeof runtime?.[name] !== "function") {
      throw new TypeError(`durable storage requires the extracted runtime symbol ${name}`);
    }
  }
  if (typeof runtime?.createContext !== "function") {
    throw new TypeError("durable storage anchor createContext is missing");
  }
  // Cursor 3.27 exposes storage and registry primitives, not a committed
  // client-history replacement operation. Client-wins replacement is the
  // explicit commitStagedReplace path in this module; there is no fallback.
  if (typeof runtime.ConversationStateStructure.fromBinary !== "function") {
    throw new TypeError("durable storage anchor ConversationStateStructure.fromBinary is missing");
  }
  for (const method of ["toBinary"]) {
    if (typeof runtime.ConversationStateStructure.prototype?.[method] !== "function") {
      throw new TypeError(`durable storage anchor ConversationStateStructure.${method} is missing`);
    }
  }
  const registryMethods = ["prepareSession", "consumePreparedSessionStore", "releaseSession", "dispose"];
  for (const method of registryMethods) {
    if (typeof runtime.HostSessionRegistry.prototype?.[method] !== "function") {
      throw new TypeError(`durable storage anchor HostSessionRegistry.${method} is missing`);
    }
  }
  const storageMethods = ["hasSessionStore", "readSessionStore", "sessionDir", "listSessionIds"];
  for (const method of storageMethods) {
    if (typeof runtime.AgentHostStorage.prototype?.[method] !== "function") {
      throw new TypeError(`durable storage anchor AgentHostStorage.${method} is missing`);
    }
  }
}

export function createDurableStorageBackend(options) {
  const runtime = options?.runtime;
  assertRuntimeSurface(runtime);
  if (!runtime || !runtime.AgentHostStorage || !runtime.HostSessionRegistry || !runtime.ConversationStateStructure) {
    throw new TypeError("createDurableStorageBackend requires the extracted runtime with AgentHostStorage, HostSessionRegistry and ConversationStateStructure");
  }
  if (typeof options?.storageDir !== "string" || options.storageDir.length === 0) {
    throw new TypeError("createDurableStorageBackend requires storageDir");
  }
  const closureContext = createClosureContext(runtime);
  const storageDir = path.resolve(options.storageDir);
  const sessionsDir = path.join(storageDir, SESSIONS_DIR);
  const log = loggerOf(options.log);
  const clock = options.clock ?? clockOf();
  const faults = options.faults;
  const deadlineMs = options.blobDeadlineMs ?? DEFAULT_BLOB_DEADLINE_MS;
  const storage = new runtime.AgentHostStorage(storageDir);
  const registry = new runtime.HostSessionRegistry({ storage, log, clock });
  const probeContext = { runtime, log, clock };
  const pending = new Set();
  const stores = new Map();
  const closedSessions = new Set();
  const sessionLocks = new Map();
  let recoveryFailure = null;
  let recoveryResult = null;
  let recovered = false;
  let closing = false;

  fs.mkdirSync(sessionsDir, { recursive: true, mode: 0o700 });

  function withSessionLock(sessionId, operation) {
    const previous = sessionLocks.get(sessionId) ?? Promise.resolve();
    const current = previous.then(operation, operation);
    const tracked = current.catch(() => {});
    sessionLocks.set(sessionId, tracked);
    tracked.finally(() => {
      if (sessionLocks.get(sessionId) === tracked) sessionLocks.delete(sessionId);
    });
    return current;
  }

  function assertOpen(sessionId) {
    if (closing) throw new StorageError("shutdown-in-progress", "storage lifecycle is closing");
    if (typeof sessionId !== "string" || !SAFE_SESSION_ID.test(sessionId)) {
      throw new StorageError("checkpoint-invalid", "session id is not a safe path segment");
    }
  }

  async function assertCompleteActive(sessionId, bytes, label) {
    return assertStoreClosure(runtime, closureContext, storage, sessionId, bytes, label);
  }

  async function validateSessionDir(sessionDir, sessionId, label) {
    const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-session-check-"));
    const target = path.join(tempRoot, SESSIONS_DIR, sessionId);
    try {
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.cpSync(sessionDir, target, { recursive: true, force: true });
      const tempStorage = new runtime.AgentHostStorage(tempRoot);
      const root = await readHostRoot(tempStorage, sessionId, probeContext);
      if (root.kind !== "ok") return { ok: false, reason: root.reason ?? "session directory has no readable root" };
      const reader = createHostBlobReader(tempStorage, sessionId);
      try {
        await collectBlobClosure(closureContext, root.bytes, (hash) => {
          const found = reader.get(hash);
          if (found === undefined) {
            throw new StorageError("checkpoint-blob-missing", `${label} blob ${hash} is missing`);
          }
          return found;
        }, label);
      } finally {
        reader.close();
      }
      return { ok: true, bytes: root.bytes, manifest: root.manifest };
    } catch (error) {
      return { ok: false, reason: error instanceof Error ? error.message : String(error) };
    } finally {
      fs.rmSync(tempRoot, { recursive: true, force: true });
    }
  }

  async function prepareTyped(input) {
    const sessionId = input?.sessionId;
    assertOpen(sessionId);
    const history = bytesOf(input.initialHistory);
    if (!history) {
      throw new StorageError("checkpoint-invalid", "initialHistory must be Uint8Array");
    }
    const state = decodeState(runtime, history);
    if (!state) throw new StorageError("checkpoint-invalid", "initialHistory is not a conversation state");
    const prefetched = validatePrefetched(input.prefetchedBlobs ?? []);
    const hostBlobReader = createHostBlobReader(storage, sessionId);
    const blobView = createBlobView({
      sessionId,
      requestId: input.requestId,
      prefetched: prefetched.byHash,
      hostBlobReader,
      resolver: input.blobResolver,
      signal: input.signal,
      deadlineMs,
    });
    const stack = { sessionId };
    try {
      if (input.signal?.aborted) throw new StorageError("request-cancelled", "prepare was cancelled");
      const host = await activeRoot(storage, sessionId, probeContext);
      if (host.kind === "error") {
        throw new StorageError("storage-recovery-failed", `cannot read the committed host store for session ${sessionId}`);
      }
      if (host.kind === "unmanifested" || host.kind === "invalid") {
        throw new StorageError("storage-recovery-failed", host.reason ?? `the committed host store for session ${sessionId} is invalid`);
      }
      if (host.kind === "absent" && history.length === 0 && input.allowCreate !== true) {
        throw new StorageError("checkpoint-create-forbidden", "an empty session cannot be created");
      }
      const linear = host.kind !== "absent" && host.manifest?.manifestVersion === 2;
      if (linear && hasInlineRootPrompts(state)) {
        throw new StorageError("checkpoint-invalid", "linear host stores cannot represent inline root prompt messages");
      }
      const staging = await seedStaging({
        runtime,
        closureContext,
        storageDir,
        sessionId,
        history,
        state,
        blobView,
        log,
        clock,
        faults,
        stack,
        linear,
      });
      if (input.signal?.aborted) {
        fs.rmSync(staging.root, { recursive: true, force: true });
        throw new StorageError("request-cancelled", "prepare was cancelled");
      }
      return { sessionId, status: "ready", error: null, requestId: input.requestId, signal: input.signal, initialHistory: history, staging };
    } catch (error) {
      if (input.signal?.aborted && !(error instanceof StorageError && error.code === "request-cancelled")) {
        throw new StorageError("request-cancelled", "prepare was cancelled");
      }
      throw error;
    } finally {
      hostBlobReader.close();
    }
  }

  async function prepareSession(input) {
    const sessionId = input?.sessionId;
    try {
      if (typeof sessionId !== "string" || !SAFE_SESSION_ID.test(sessionId)) {
        return errorPreparation(sessionId, new StorageError("checkpoint-invalid", "session id is not a safe path segment"));
      }
      if (recoveryFailure) throw recoveryFailure;
      closedSessions.delete(sessionId);
      const prepared = await withSessionLock(sessionId, () => prepareTyped(input));
      pending.add(prepared);
      return prepared;
    } catch (error) {
      return errorPreparation(sessionId, error);
    }
  }

  async function discardPreparation(prepared) {
    if (!prepared || typeof prepared !== "object") return;
    pending.delete(prepared);
    if (prepared.staging?.root) {
      try {
        fs.rmSync(prepared.staging.root, { recursive: true, force: true });
      } catch {}
      prepared.staging = null;
    }
    prepared.initialHistory = Buffer.alloc(0);
  }

  async function consumePreparedSessionStore(prepared) {
    if (!prepared || typeof prepared !== "object") {
      throw new StorageError("stale-request", "consume requires a preparation");
    }
    if (prepared.consumed) throw new StorageError("stale-request", "preparation was already consumed");
    if (prepared.status === "error") throw new StorageError("stale-request", "error preparation cannot be consumed");
    if (prepared.discarded) throw new StorageError("stale-request", "preparation was discarded");
    const sessionId = prepared.sessionId;
    assertOpen(sessionId);
    prepared.consumed = true;
    closedSessions.delete(sessionId);
    if (prepared.signal?.aborted) {
      await discardPreparation(prepared);
      throw new StorageError("request-cancelled", "prepare was cancelled before consume");
    }
    let store;
    try {
      store = await commitStagedReplace({
        runtime,
        registry,
        storage,
        closureContext,
        storageDir,
        sessionsDir,
        prepared,
        log,
        faults,
      });
      stores.set(sessionId, asCapability(store, sessionId));
      pending.delete(prepared);
      prepared.initialHistory = Buffer.alloc(0);
      prepared.staging = null;
      return stores.get(sessionId);
    } catch (error) {
      try {
        store?.dispose();
      } catch {}
      await discardPreparation(prepared);
      if (error instanceof StorageError) throw error;
      throw new StorageError("storage-recovery-failed", `consume for session ${sessionId} failed: ${error.message}`, { cause: error });
    }
  }

  async function exportLatestCheckpoint(sessionId, options = {}) {
    assertOpen(sessionId);
    const lastEventId = options?.lastEventId;
    if (lastEventId !== undefined && lastEventId !== null && typeof lastEventId !== "string") {
      throw new StorageError("protocol-error", "exportLatestCheckpoint.lastEventId must be a string or null");
    }
    const host = await activeRoot(storage, sessionId, probeContext);
    if (host.kind === "absent") throw new StorageError("stale-request", "session has no committed checkpoint");
    if (host.kind !== "ok") throw new StorageError("storage-recovery-failed", host.reason ?? `session ${sessionId} has no readable checkpoint`);
    let store;
    try {
      store = storage.readSessionStore(sessionId);
    } catch (error) {
      throw new StorageError("storage-recovery-failed", `cannot open session ${sessionId}: ${error.message}`, { cause: error });
    }
    try {
      assertRawStoreSurface(store);
      const blobs = await collectBlobClosure(
        closureContext,
        host.bytes,
        (hash) => {
          const bytes = store.blobs.get(BLOB_PREFIX + hash);
          return isBytes(bytes) ? Buffer.from(bytes) : undefined;
        },
        "export",
      );
      return {
        sessionId,
        history: Buffer.from(host.bytes),
        blobs,
        lastEventId: lastEventId ?? null,
      };
    } finally {
      try {
        store.close();
      } catch {}
    }
  }

  async function closeSession(sessionId) {
    if (closedSessions.has(sessionId)) return;
    assertOpen(sessionId);
    for (const prepared of [...pending]) {
      if (prepared.sessionId === sessionId) await discardPreparation(prepared);
    }
    const store = stores.get(sessionId);
    stores.delete(sessionId);
    try {
      store?.dispose?.();
    } catch {}
    registry.releaseSession(sessionId);
    closedSessions.add(sessionId);
    try {
      const swept = await compactSession(sessionId);
      if (swept.deleted > 0) {
        log.info(
          `[storage] compacted session ${sessionId}: removed ${swept.deleted} unreachable blob(s), ` +
            `${swept.before} -> ${swept.after} bytes`,
        );
      }
    } catch (error) {
      log.warn(`[storage] compaction for session ${sessionId} skipped: ${error.message}`);
    }
  }

  async function restoreListing(sessionId, oldMeta) {
    if (!oldMeta) return;
    if (oldMeta.title === undefined && oldMeta.isArchived === undefined) return;
    const restoreRegistry = new runtime.HostSessionRegistry({ storage, log, clock });
    try {
      const prepared = await restoreRegistry.prepareSession({ sessionId, allowCreate: false });
      if (!prepared) throw new StorageError("storage-recovery-failed", `cannot open session ${sessionId} to restore its listing`);
      prepared.store.writeListingProjection({
        ...(typeof oldMeta.title === "string" && oldMeta.title.length > 0 ? { title: oldMeta.title } : {}),
        ...(oldMeta.isArchived !== undefined ? { isArchived: oldMeta.isArchived === true } : {}),
      });
    } finally {
      try {
        restoreRegistry.dispose();
      } catch {}
    }
  }

  async function restoreBackup(backup, target, sessionId) {
    let quarantined = null;
    if (fs.existsSync(target)) {
      quarantined = newTempRoot(sessionsDir, sessionId, "invalid");
      fs.renameSync(target, quarantined);
    }
    try {
      fs.renameSync(backup, target);
      fsyncDir(sessionsDir);
      const restored = await activeRoot(storage, sessionId, probeContext);
      if (restored.kind !== "ok") {
        throw new StorageError("storage-recovery-failed", restored.reason ?? "restored backup is not readable");
      }
      await assertCompleteActive(sessionId, restored.bytes, "restored-backup");
      if (!readMeta(target)) {
        const oldMeta = readStoreMeta(target, sessionId, storageDir);
        if (oldMeta) {
          await restoreListing(sessionId, oldMeta);
          writeMeta(target, restored.manifest, oldMeta);
        }
      }
      if (quarantined) fs.rmSync(quarantined, { recursive: true, force: true });
      try {
        fs.rmSync(path.join(target, MARKER_FILE), { force: true });
      } catch {}
      return restored;
    } catch (error) {
      try {
        if (quarantined && !fs.existsSync(target) && fs.existsSync(quarantined)) {
          fs.renameSync(quarantined, target);
        }
      } catch {}
      throw error;
    }
  }

  async function commitStagingOnRecovery(entry, marker, active) {
    const sessionId = entry.sessionId;
    const staged = stagingSessionDir(entry.directory, sessionId);
    const target = path.join(sessionsDir, sessionId);
    const markerBackup = marker?.backup && typeof marker.backup === "string" ? marker.backup : undefined;
    const valid = await validateStaging(runtime, closureContext, entry.directory, sessionId, log, clock);
    if (!valid.ok) {
      if (!marker) {
        fs.rmSync(entry.directory, { recursive: true, force: true });
        return { rolledBack: true };
      }
      if (active.kind === "ok") {
        fs.rmSync(entry.directory, { recursive: true, force: true });
        return { rolledBack: true };
      }
      if (markerBackup && fs.existsSync(markerBackup)) {
        try {
          await restoreBackup(markerBackup, target, sessionId);
          fs.rmSync(entry.directory, { recursive: true, force: true });
          return { rolledBack: true };
        } catch (error) {
          return { failure: { path: entry.directory, code: "storage-recovery-failed", message: `cannot restore the backup beside an invalid staging: ${error.message}` } };
        }
      }
      return { failure: { path: entry.directory, code: "storage-recovery-failed", message: `staging is invalid and no committed store exists: ${valid.reason}` } };
    }
    if (!marker) {
      fs.rmSync(entry.directory, { recursive: true, force: true });
      return { rolledBack: true };
    }
    const backup = markerBackup ?? newTempRoot(sessionsDir, sessionId, "backup");
    const backupExists = fs.existsSync(backup);
    if (active.kind === "ok" && sameBytes(active.bytes, valid.history)) {
      try {
        await assertCompleteActive(sessionId, active.bytes, "active-beside-staging");
        fs.rmSync(entry.directory, { recursive: true, force: true });
        try {
          fs.rmSync(path.join(target, MARKER_FILE), { force: true });
        } catch {}
        return { rolledBack: true };
      } catch {
        // The staged copy has already passed its full closure check. Keep it
        // and commit it below instead of discarding the only complete history.
      }
    }
    if (backupExists && active.kind !== "absent") {
      // A valid backup is the only complete old history. Do not overwrite it
      // with an ambiguous staged replacement; restore it and drop the staging.
      try {
        await restoreBackup(backup, target, sessionId);
        fs.rmSync(entry.directory, { recursive: true, force: true });
        return { rolledBack: true };
      } catch (error) {
        return { failure: { path: entry.directory, code: "storage-recovery-failed", message: `cannot restore the backup: ${error.message}` } };
      }
    }
    let oldMoved = false;
    let committed = false;
    try {
      if (active.kind === "ok") {
        fs.renameSync(target, backup);
        oldMoved = true;
      } else if (fs.existsSync(target) && !backupExists) {
        fs.renameSync(target, backup);
        oldMoved = true;
      }
      fs.renameSync(staged, target);
      fsyncDir(sessionsDir);
      const check = await activeRoot(storage, sessionId, probeContext);
      if (check.kind !== "ok") {
        throw new StorageError("storage-recovery-failed", check.reason ?? "recovered store is not readable");
      }
      if (!sameBytes(check.bytes, valid.history)) {
        throw new StorageError("storage-recovery-failed", "recovered store does not hold the staged history");
      }
      await assertCompleteActive(sessionId, check.bytes, "recovered-active");
      const oldMeta = oldMoved || fs.existsSync(backup) ? readStoreMeta(backup, sessionId, storageDir) : undefined;
      if (oldMeta) {
        await restoreListing(sessionId, oldMeta);
        writeMeta(target, check.manifest, oldMeta);
      }
      committed = true;
    } catch (error) {
      try {
        if (fs.existsSync(target)) fs.rmSync(target, { recursive: true, force: true });
      } catch {}
      try {
        if (fs.existsSync(backup)) fs.renameSync(backup, target);
      } catch {}
      return { failure: { path: entry.directory, code: "storage-recovery-failed", message: error.message } };
    }
    // Backup deletion and staging cleanup are post-commit only. A failure here
    // must never remove the verified new active store.
    try {
      if (fs.existsSync(backup)) fs.rmSync(backup, { recursive: true, force: true });
    } catch (error) {
      log.warn(`[storage] recovered active store for ${sessionId} is committed; backup cleanup will be retried: ${error.message}`);
    }
    try {
      fs.rmSync(entry.directory, { recursive: true, force: true });
    } catch (error) {
      log.warn(`[storage] recovered active store for ${sessionId} is committed; staging cleanup will be retried: ${error.message}`);
    }
    try {
      fs.rmSync(path.join(target, MARKER_FILE), { force: true });
    } catch {}
    return { committed: true };
  }

  // Only the latest root makes a blob reachable. Superseded message/step blobs
  // stay behind after live checkpoints, so a quiescent session is swept back to
  // its committed closure. The sweep is skipped unless that closure itself can
  // be verified, and the root blob is always kept.
  async function compactSession(sessionId) {
    const host = readHostRootSync(storage, sessionId);
    if (host.kind !== "ok") return { sessionId, skipped: host.kind };
    const reader = createHostBlobReader(storage, sessionId);
    let blobs;
    try {
      blobs = await collectBlobClosure(closureContext, host.bytes, (hash) => {
        const found = reader.get(hash);
        if (found === undefined) {
          throw new StorageError("checkpoint-blob-missing", `compact blob ${hash} is missing`);
        }
        return found;
      }, "compact");
    } finally {
      reader.close();
    }
    const keep = new Set(blobs.map((blob) => blob.hash));
    keep.add(hashHex(host.bytes));
    if (host.manifest?.latestRootBlobIdHex) keep.add(host.manifest.latestRootBlobIdHex);
    return { sessionId, ...sweepUnreachableBlobs(sessionId, keep) };
  }

  function sweepUnreachableBlobs(sessionId, keep) {
    const dbPath = path.join(sessionsDir, sessionId, SESSION_DB);
    if (!fs.existsSync(dbPath)) return { deleted: 0, before: 0, after: 0 };
    const before = fs.statSync(dbPath).size;
    let db;
    try {
      db = new DatabaseSync(dbPath);
      db.exec("PRAGMA busy_timeout = 5000;");
      db.exec("CREATE TEMP TABLE keep_blob (key TEXT PRIMARY KEY);");
      const insert = db.prepare("INSERT OR IGNORE INTO keep_blob (key) VALUES (?)");
      db.exec("BEGIN IMMEDIATE;");
      for (const hash of keep) insert.run(BLOB_PREFIX + hash);
      const deleted = db
        .prepare("DELETE FROM cursorDiskKV WHERE key LIKE 'agentKv:blob:%' AND key NOT IN (SELECT key FROM keep_blob)")
        .run().changes;
      db.exec("COMMIT;");
      if (deleted > 0) db.exec("VACUUM;");
      db.exec("PRAGMA wal_checkpoint(TRUNCATE);");
      return { deleted, before, after: fs.statSync(dbPath).size };
    } finally {
      try {
        db?.close();
      } catch {}
    }
  }

  async function recoverNow() {
    fs.mkdirSync(sessionsDir, { recursive: true, mode: 0o700 });
    const committed = [];
    const rolledBack = [];
    const failures = [];
    const reported = new Set();
    const reportFailure = (failure) => {
      if (reported.has(failure.path)) return;
      reported.add(failure.path);
      failures.push(failure);
    };
    const entries = scanTempEntries(sessionsDir);
    for (const entry of entries) {
      try {
        if (!SAFE_SESSION_ID.test(entry.sessionId)) {
          reportFailure({ path: entry.directory, code: "storage-recovery-failed", message: "temporary directory names an unsafe session id" });
          continue;
        }
        if (entry.kind === "staging") {
          const marker = readJson(path.join(entry.directory, MARKER_FILE));
          if (marker === null) {
            reportFailure({ path: entry.directory, code: "storage-recovery-failed", message: "staging marker is unreadable" });
            continue;
          }
          const active = await activeRoot(storage, entry.sessionId, probeContext);
          const result = await commitStagingOnRecovery(entry, marker, active);
          if (result.failure) reportFailure(result.failure);
          else if (result.committed) committed.push(entry.sessionId);
          else if (result.rolledBack) rolledBack.push(entry.sessionId);
          continue;
        }
        if (entry.kind === "backup") {
          const target = path.join(sessionsDir, entry.sessionId);
          const active = await activeRoot(storage, entry.sessionId, probeContext);
          if (active.kind === "ok") {
            try {
              await assertCompleteActive(entry.sessionId, active.bytes, "active");
            } catch (error) {
              reportFailure({
                path: entry.directory,
                code: "storage-recovery-failed",
                message: `backup retained because the active store closure is incomplete: ${error.message}`,
              });
              continue;
            }
            const oldMeta = readStoreMeta(entry.directory, entry.sessionId, storageDir);
            if (oldMeta) {
              try {
                await restoreListing(entry.sessionId, oldMeta);
                writeMeta(target, active.manifest, oldMeta);
              } catch (error) {
                reportFailure({ path: entry.directory, code: "storage-recovery-failed", message: `cannot restore metadata from backup: ${error.message}` });
                continue;
              }
            }
            fs.rmSync(entry.directory, { recursive: true, force: true });
            try {
              fs.rmSync(path.join(target, MARKER_FILE), { force: true });
            } catch {}
            rolledBack.push(entry.sessionId);
            continue;
          }
          if (active.kind !== "absent" && active.kind !== "invalid" && active.kind !== "unmanifested" && active.kind !== "error") {
            reportFailure({ path: entry.directory, code: "storage-recovery-failed", message: active.reason ?? "active store is unreadable" });
            continue;
          }
          try {
            await restoreBackup(entry.directory, target, entry.sessionId);
            try {
              fs.rmSync(path.join(target, MARKER_FILE), { force: true });
            } catch {}
            committed.push(entry.sessionId);
          } catch (error) {
            reportFailure({ path: entry.directory, code: "storage-recovery-failed", message: error.message });
          }
          continue;
        }
        // Quarantine is processed after staging and backup: either an active
        // verified complete store exists, or the quarantine itself is the only
        // candidate old history and must be restored or kept with a failure.
        const target = path.join(sessionsDir, entry.sessionId);
        const active = await activeRoot(storage, entry.sessionId, probeContext);
        if (active.kind === "ok") {
          try {
            await assertCompleteActive(entry.sessionId, active.bytes, "active");
            fs.rmSync(entry.directory, { recursive: true, force: true });
            rolledBack.push(entry.sessionId);
            continue;
          } catch {
            // The active directory exists but is not a complete history; the
            // quarantine may still be the last complete copy.
          }
        }
        const candidate = await validateSessionDir(entry.directory, entry.sessionId, "quarantine");
        if (!candidate.ok) {
          reportFailure({
            path: entry.directory,
            code: "storage-recovery-failed",
            message: `quarantined store is not a complete history: ${candidate.reason}`,
          });
          continue;
        }
        try {
          await restoreBackup(entry.directory, target, entry.sessionId);
          try {
            fs.rmSync(path.join(target, MARKER_FILE), { force: true });
          } catch {}
          committed.push(entry.sessionId);
        } catch (error) {
          reportFailure({ path: entry.directory, code: "storage-recovery-failed", message: `cannot restore the quarantined store: ${error.message}` });
        }
      } catch (error) {
        reportFailure({ path: entry.directory, code: error.code ?? "storage-recovery-failed", message: error.message });
      }
    }
    const sessions = storage.listSessionIds();
    const compacted = [];
    for (const sessionId of sessions) {
      const stillPending = entries.some((entry) => entry.sessionId === sessionId && fs.existsSync(entry.directory));
      if (stillPending) continue;
      try {
        const swept = await compactSession(sessionId);
        if (swept.deleted > 0) {
          compacted.push(swept);
          log.info(
            `[storage] compacted session ${sessionId}: removed ${swept.deleted} unreachable blob(s), ` +
              `${swept.before} -> ${swept.after} bytes`,
          );
        }
      } catch (error) {
        log.warn(`[storage] compaction for session ${sessionId} skipped: ${error.message}`);
      }
      try {
        fs.rmSync(path.join(sessionsDir, sessionId, MARKER_FILE), { force: true });
      } catch {}
    }
    return {
      sessions,
      committed: [...new Set(committed)].sort(),
      rolledBack: [...new Set(rolledBack)].sort(),
      failures,
      compacted,
    };
  }

  async function recoverLifecycle() {
    if (recovered) {
      return recoveryResult ?? { sessions: storage.listSessionIds(), committed: [], rolledBack: [], failures: [] };
    }
    try {
      const result = await recoverNow();
      recovered = true;
      recoveryResult = result;
      if (result.failures.length > 0) {
        recoveryFailure = new StorageError("storage-recovery-failed", `storage recovery found ${result.failures.length} unresolved session(s)`);
      }
      return result;
    } catch (error) {
      recoveryFailure = error instanceof StorageError ? error : new StorageError("storage-recovery-failed", error.message, { cause: error });
      throw recoveryFailure;
    }
  }

  async function closeLifecycle() {
    closing = true;
    for (const prepared of [...pending]) await discardPreparation(prepared);
    pending.clear();
    for (const store of stores.values()) {
      try {
        store.dispose?.();
      } catch {}
    }
    stores.clear();
    try {
      registry.dispose();
    } catch (error) {
      log.error(`[storage] registry dispose failed: ${error.message}`);
    }
  }

  function abandonForTest() {
    closing = true;
    pending.clear();
    for (const store of stores.values()) {
      try {
        store.dispose?.();
      } catch {}
    }
    stores.clear();
    try {
      registry.dispose();
    } catch {}
  }

  return Object.freeze({
    prepareSession,
    consumePreparedSessionStore,
    exportLatestCheckpoint,
    closeSession,
    recoverLifecycle,
    discardPreparation,
    closeLifecycle,
    abandonForTest,
  });
}
