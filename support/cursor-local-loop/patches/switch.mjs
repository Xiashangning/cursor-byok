// Model-switch helpers over the extracted 3.27 runtime.
//
// These helpers decode the canonical checkpoint, validate a structurally
// visible cancellation turn, and encode replay messages. They never create
// history and never search raw bytes for keywords.
"use strict";

import crypto from "node:crypto";
import {
  TURN_WRAPPER_SCHEMA,
  protocolFieldValue,
  readRuntimeBlobMetadata,
  runtimeTypeRegistry,
} from "./storage.mjs";
import protocol from "../bridge/protocol.cjs";

const { protocolError } = protocol;

function parseWireFields(bytes) {
  const fields = new Map();
  let offset = 0;
  while (offset < bytes.length) {
    const tag = readVarint(bytes, offset);
    offset = tag.next;
    const field = Number(tag.value >> 3n);
    const wireType = Number(tag.value & 7n);
    if (wireType === 2) {
      const length = readVarint(bytes, offset);
      const start = length.next;
      const end = start + Number(length.value);
      if (end > bytes.length) throw protocolError("checkpoint-invalid", "truncated field");
      const list = fields.get(field) ?? [];
      list.push({ wireType, value: bytes.subarray(start, end) });
      fields.set(field, list);
      offset = end;
    } else {
      offset = skipField(bytes, offset, wireType);
    }
  }
  return fields;
}

function decodeState(runtime, history) {
  try {
    return runtime.ConversationStateStructure.fromBinary(Buffer.from(history));
  } catch (error) {
    throw protocolError("checkpoint-invalid", `cannot decode conversation state: ${error.message}`);
  }
}

function blobIndex(blobs) {
  const index = new Map();
  for (const blob of blobs || []) {
    if (!blob || typeof blob.hash !== "string" || !blob.bytes) {
      throw protocolError("checkpoint-invalid", "checkpoint blob closure is malformed");
    }
    if (index.has(blob.hash)) {
      throw protocolError("checkpoint-invalid", `checkpoint blob ${blob.hash} appears more than once`);
    }
    const bytes = Buffer.from(blob.bytes);
    if (crypto.createHash("sha256").update(bytes).digest("hex") !== blob.hash) {
      throw protocolError("checkpoint-blob-invalid", `checkpoint blob ${blob.hash} does not match its bytes`);
    }
    index.set(blob.hash, bytes);
  }
  return index;
}

/**
 * Walks the same recursive blob-reference graph as durable storage's
 * `collectBlobClosure`, using the pinned runtime's metadata and descriptors.
 * Every reference reachable from the canonical history must exist in the
 * provided closure; inline json leaves stay inline unless exactly 32 bytes.
 */
function verifyBlobClosure({ runtime, history, index }) {
  const metadata = readRuntimeBlobMetadata();
  const types = runtimeTypeRegistry(runtime);
  const state = decodeState(runtime, history);
  const seen = new Set();

  const addHash = (hash, refType) => {
    if (seen.has(hash)) return;
    const bytes = index.get(hash);
    if (!bytes) {
      throw protocolError("checkpoint-blob-missing", `checkpoint blob ${hash} is missing`);
    }
    seen.add(hash);
    if (refType === "json" || refType === "string" || refType === "bytes") return;
    const constructor = types.get(refType);
    if (constructor) {
      let message;
      try {
        message = constructor.fromBinary(bytes);
      } catch {
        throw protocolError("checkpoint-invalid", `checkpoint blob ${hash} is not a ${refType}`);
      }
      walkMessage(message, refType);
    } else if (metadata[refType]) {
      walkWire(bytes, refType);
    } else if (TURN_WRAPPER_SCHEMA[refType]) {
      walkWire(bytes, refType, TURN_WRAPPER_SCHEMA[refType]);
    }
  };

  const handleRef = (value, refType) => {
    if (!(value instanceof Uint8Array)) {
      throw protocolError("checkpoint-invalid", `${refType} reference is not bytes`);
    }
    const bytes = Buffer.from(value);
    if (bytes.length === 0) return;
    if (refType === "json") {
      if (bytes.length === 32) {
        addHash(bytes.toString("hex"), "json");
        return;
      }
      try {
        JSON.parse(bytes.toString("utf8"));
      } catch {
        throw protocolError("checkpoint-invalid", "inline json checkpoint leaf is not valid JSON");
      }
      return;
    }
    if (bytes.length !== 32) {
      throw protocolError(
        "checkpoint-invalid",
        `${refType} reference must be a 32-byte SHA-256 id`,
      );
    }
    addHash(bytes.toString("hex"), refType);
  };

  const walkMessage = (message, typeName) => {
    const references = metadata[typeName]?.fields ?? [];
    const byNumber = new Map(references.map((field) => [field.fieldNumber, field]));
    for (const field of message.getType().fields.list()) {
      const value = protocolFieldValue(message, field);
      if (value === undefined) continue;
      const reference = byNumber.get(field.no);
      if (reference) {
        if (field.kind === "map") {
          for (const entry of Object.values(value)) handleRef(entry, reference.blobReferenceType);
        } else if (Array.isArray(value)) {
          for (const entry of value) handleRef(entry, reference.blobReferenceType);
        } else {
          handleRef(value, reference.blobReferenceType);
        }
        continue;
      }
      if (field.kind === "message" && field.T) {
        if (Array.isArray(value)) {
          for (const entry of value) walkMessage(entry, field.T.typeName);
        } else {
          walkMessage(value, field.T.typeName);
        }
      } else if (field.kind === "map" && field.V?.typeName) {
        for (const entry of Object.values(value)) walkMessage(entry, field.V.typeName);
      }
    }
  };

  const walkWire = (bytes, typeName, schema) => {
    const references = schema ?? metadata[typeName]?.fields;
    if (!references) return;
    const parsed = parseWireFields(bytes);
    const stateMapFields = typeName === "agent.v1.ConversationStateStructure" ? [12, 31] : [];
    for (const reference of references) {
      for (const entry of parsed.get(reference.fieldNumber) ?? []) {
        if (entry.wireType !== 2) continue;
        if (reference.embedded) {
          const constructor = types.get(reference.typeName);
          if (constructor) {
            walkMessage(constructor.fromBinary(entry.value), reference.typeName);
          } else {
            walkWire(entry.value, reference.typeName, TURN_WRAPPER_SCHEMA[reference.typeName]);
          }
        } else if (stateMapFields.includes(reference.fieldNumber)) {
          const mapEntry = parseWireFields(entry.value);
          for (const value of mapEntry.get(2) ?? []) {
            if (value.wireType === 2) handleRef(value.value, reference.blobReferenceType);
          }
        } else {
          handleRef(entry.value, reference.blobReferenceType);
        }
      }
    }
  };

  walkMessage(state, "agent.v1.ConversationStateStructure");
}

function readVarint(bytes, offset) {
  let value = 0n;
  for (let index = 0; index < 10; index += 1) {
    const position = offset + index;
    if (position >= bytes.length) {
      throw protocolError("checkpoint-invalid", "truncated protobuf varint");
    }
    const byte = bytes[position];
    value |= BigInt(byte & 0x7f) << BigInt(index * 7);
    if ((byte & 0x80) === 0) {
      return { value, next: position + 1 };
    }
  }
  throw protocolError("checkpoint-invalid", "malformed protobuf varint");
}

function skipField(bytes, offset, wire) {
  switch (wire) {
    case 0:
      return readVarint(bytes, offset).next;
    case 1:
      if (offset + 8 > bytes.length) throw protocolError("checkpoint-invalid", "truncated fixed64");
      return offset + 8;
    case 2: {
      const length = readVarint(bytes, offset);
      const end = length.next + Number(length.value);
      if (end > bytes.length) throw protocolError("checkpoint-invalid", "truncated field");
      return end;
    }
    case 5:
      if (offset + 4 > bytes.length) throw protocolError("checkpoint-invalid", "truncated fixed32");
      return offset + 4;
    default:
      throw protocolError("checkpoint-invalid", "unsupported protobuf wire type");
  }
}

/**
 * Structural walk of ConversationTurnStructure (field 1 agent turn) and
 * AgentConversationTurnStructure (field 3 request id, fields 1/2 content).
 * The extracted runtime does not export these internal message types.
 */
function turnRequestId(bytes) {
  let offset = 0;
  while (offset < bytes.length) {
    const tag = readVarint(bytes, offset);
    offset = tag.next;
    const field = Number(tag.value >> 3n);
    const wire = Number(tag.value & 7n);
    if (field === 1 && wire === 2) {
      const length = readVarint(bytes, offset);
      const start = length.next;
      const end = start + Number(length.value);
      if (end > bytes.length) throw protocolError("checkpoint-invalid", "truncated turn");
      return agentTurnRequestId(bytes.subarray(start, end));
    }
    offset = skipField(bytes, offset, wire);
  }
  return null;
}

function agentTurnRequestId(bytes) {
  let offset = 0;
  let requestId = null;
  let hasContent = false;
  while (offset < bytes.length) {
    const tag = readVarint(bytes, offset);
    offset = tag.next;
    const field = Number(tag.value >> 3n);
    const wire = Number(tag.value & 7n);
    if (wire === 2) {
      const length = readVarint(bytes, offset);
      const start = length.next;
      const end = start + Number(length.value);
      if (end > bytes.length) throw protocolError("checkpoint-invalid", "truncated agent turn");
      if (field === 1) hasContent = hasContent || Number(length.value) > 0;
      if (field === 2) hasContent = true;
      if (field === 3) {
        requestId = bytes.subarray(start, end).toString("utf8");
      }
      offset = end;
      continue;
    }
    offset = skipField(bytes, offset, wire);
  }
  if (requestId === null) {
    throw protocolError("checkpoint-invalid", "agent turn has no request id");
  }
  return { requestId, hasContent };
}

/**
 * Verifies that the canonical checkpoint ends with the cancelled source turn.
 * The switch id is associated by the caller (the bridge frame), not by adding
 * a private field to the official schema.
 */
function validateExpectedCancellation({ runtime, history, blobs, expected }) {
  if (!expected) {
    throw protocolError("checkpoint-invalid", "checkpoint barrier requires expected cancellation");
  }
  if (expected.reason !== "model-switch") {
    throw protocolError("checkpoint-invalid", "expected cancellation reason must be model-switch");
  }
  const state = decodeState(runtime, history);
  const index = blobIndex(blobs);
  verifyBlobClosure({ runtime, history, index });
  const turns = state.turns || [];
  if (turns.length === 0) {
    throw protocolError("checkpoint-invalid", "cancelled checkpoint has no turns");
  }
  let last = null;
  for (let indexTurn = turns.length - 1; indexTurn >= 0; indexTurn -= 1) {
    const hash = Buffer.from(turns[indexTurn]).toString("hex");
    const bytes = index.get(hash);
    if (!bytes) {
      throw protocolError("checkpoint-blob-missing", `checkpoint turn blob ${hash} is missing`);
    }
    const value = turnRequestId(bytes);
    if (value !== null) {
      last = value;
      break;
    }
  }
  if (last?.requestId !== expected.request_id) {
    throw protocolError(
      "checkpoint-invalid",
      "canonical checkpoint does not end with the cancelled source request",
    );
  }
  if (!last.hasContent) {
    throw protocolError("checkpoint-invalid", "cancelled checkpoint turn has no committed content");
  }
  return { status: "equal", turnCount: turns.length, requestId: last.requestId };
}

export {
  validateExpectedCancellation,
};